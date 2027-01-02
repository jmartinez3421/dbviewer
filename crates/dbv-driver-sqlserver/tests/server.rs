//! Pruebas contra un SQL Server real.
//!
//! Necesitan un servidor en `127.0.0.1:1433`, o en el puerto de `SQLSERVER_PORT`, con el
//! usuario `sa` y la contraseña `Clave_2027`. Se ejecutan con
//! `cargo test -p dbv-driver-sqlserver -- --ignored`.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use dbv_core::{
    connector::{
        Connector, Credentials, Demand, ExecutionId, KeyKind, ObjectKind, ProgramKind, Request,
        ResultStream, Secret, Session, SessionState, Stage, StreamEvent, Target, Transaction,
    },
    edit::{Change, Insert, NewValue, statement},
    error::{DbError, ErrorKind},
    page::ValueRef,
    value::{Column, LogicalType, TemporalKind, Value},
};
use dbv_driver_mock::{
    conformance::{self, Harness, Queries},
    sshd::Sshd,
};
use dbv_driver_sqlserver::SqlServerConnector;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::sleep,
};

fn port() -> u16 {
    let port = std::env::var("SQLSERVER_PORT").ok();
    port.map_or(1433, |port| port.parse().unwrap())
}

fn target(tls: &str) -> Target {
    Target {
        host: "127.0.0.1".into(),
        port: port(),
        user: "sa".into(),
        database: "tempdb".into(),
        tunnel: None,
        options: [("tls".to_owned(), tls.to_owned())].into(),
    }
}

fn secret() -> Credentials {
    password("Clave_2027")
}

fn password(password: &str) -> Credentials {
    Credentials {
        password: Secret::new(password),
        ..Credentials::default()
    }
}

async fn open() -> Box<dyn Session> {
    let opened = SqlServerConnector.open(&target("require"), &secret()).await;
    opened.unwrap_or_else(|error| panic!("no se pudo abrir el servidor de pruebas: {error}"))
}

fn request(text: &str) -> Request {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    Request {
        execution: ExecutionId(NEXT.fetch_add(1, Ordering::Relaxed)),
        text: text.into(),
    }
}

#[derive(Debug, Default)]
struct Output {
    columns: Vec<Column>,
    rows: Vec<Vec<Value>>,
    notices: Vec<String>,
    affected: Option<u64>,
}

async fn run(session: &mut dyn Session, text: &str) -> Result<Output, DbError> {
    let mut stream = session.execute(request(text)).await?;
    let mut output = Output::default();
    loop {
        match stream.next(Demand::default()).await? {
            StreamEvent::SetStart { columns } => output.columns = columns.to_vec(),
            StreamEvent::Page(page) => {
                for row in 0..page.rows() {
                    let cells = (0..page.columns()).map(|c| owned(page.get(row, c).unwrap()));
                    output.rows.push(cells.collect());
                }
            }
            StreamEvent::Notice(text) => output.notices.push(text),
            StreamEvent::Done { affected, .. } => output.affected = affected,
            StreamEvent::SetEnd { .. } => {}
            StreamEvent::Finished(_) => return Ok(output),
        }
    }
}

fn owned(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Missing => Value::Missing,
        ValueRef::Bool(v) => Value::Bool(v),
        ValueRef::Int(v) => Value::Int(v),
        ValueRef::UInt(v) => Value::UInt(v),
        ValueRef::Float(v) => Value::Float(v),
        ValueRef::Decimal(v) => Value::Decimal(v.into()),
        ValueRef::Text(v) => Value::Text(v.into()),
        ValueRef::Other(v) => v.clone(),
    }
}

async fn first_page(stream: &mut dyn ResultStream) {
    while !matches!(
        stream.next(Demand::default()).await.unwrap(),
        StreamEvent::Page(_)
    ) {}
}

fn harness(target: Target) -> Harness {
    Harness {
        connector: Box::new(SqlServerConnector),
        target,
        credentials: secret(),
        queries: Queries {
            rows: |n| {
                format!(
                    "with s (n) as (select 1 union all select n + 1 from s where n < {n}) \
                     select n, concat('fila ', n) as nombre from s where n <= {n} \
                     option (maxrecursion 0)"
                )
            },
            slow: "waitfor delay '00:01:00'; select 1".into(),
            invalid: "selec 1 from".into(),
            lose_connection: "raiserror('fuera', 20, 1) with log".into(),
        },
    }
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn conformance_suite() {
    for tls in ["disable", "require"] {
        conformance::run(&harness(target(tls))).await;
    }
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn it_works_through_an_ssh_tunnel() {
    let server = Sshd::start();
    let target = Target {
        tunnel: Some(server.tunnel()),
        ..target("require")
    };
    let report = SqlServerConnector.test(&target, &secret()).await;
    let stages: Vec<_> = report.stages.iter().map(|(stage, _)| *stage).collect();
    assert!(report.is_ok(), "{report:?}");
    assert_eq!(stages[..2], [Stage::Tunnel, Stage::Network]);
    conformance::run(&harness(target)).await;
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn connection_failures_name_their_stage() {
    async fn failed_stage(target: Target, secret: Credentials) -> Stage {
        let report = SqlServerConnector.test(&target, &secret).await;
        let (stage, result) = report.stages.last().cloned().unwrap();
        assert_eq!(result.unwrap_err().kind, ErrorKind::Connect(stage));
        let opened = SqlServerConnector.open(&target, &secret).await;
        assert_eq!(opened.err().unwrap().kind, ErrorKind::Connect(stage));
        stage
    }
    let closed_port = Target {
        port: 1,
        ..target("disable")
    };
    let missing = Target {
        database: "no_existe".into(),
        ..target("disable")
    };
    // Sin opciones se comprueba el certificado, y el de pruebas es autofirmado.
    let by_default = Target {
        options: [].into(),
        ..target("")
    };
    let server = Sshd::start();
    let unreachable = Target {
        tunnel: Some(server.tunnel()),
        ..closed_port.clone()
    };
    assert_eq!(failed_stage(closed_port, secret()).await, Stage::Network);
    assert_eq!(failed_stage(by_default, secret()).await, Stage::Tls);
    assert_eq!(
        failed_stage(target("disable"), password("mala")).await,
        Stage::Authentication
    );
    assert_eq!(failed_stage(missing, secret()).await, Stage::Database);
    assert_eq!(
        failed_stage(unreachable.clone(), secret()).await,
        Stage::Network
    );
    drop(server);
    assert_eq!(failed_stage(unreachable, secret()).await, Stage::Tunnel);
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn a_pinned_certificate_must_be_the_one_of_the_server() {
    let other = std::env::temp_dir().join("dbv_otro_certificado.pem");
    std::fs::write(&other, "no es un certificado").unwrap();
    let mut target = target("verify-full");
    target
        .options
        .insert("tls_ca".into(), other.to_str().unwrap().into());
    let report = SqlServerConnector.test(&target, &secret()).await;
    let (stage, result) = report.stages.last().unwrap();
    assert!(*stage == Stage::Tls && result.is_err(), "{report:?}");
}

async fn one(session: &mut dyn Session, text: &str) -> Output {
    let output = run(session, text).await;
    output.unwrap_or_else(|error| panic!("{text}: {error}"))
}

/// Abre una sesión en una base de datos recién creada.
async fn fresh(name: &str) -> Box<dyn Session> {
    let mut session = open().await;
    let quoted = name.replace(']', "]]");
    one(
        &mut *session,
        &format!(
            "if db_id('{name}') is not null begin alter database [{quoted}] set single_user with \
             rollback immediate; drop database [{quoted}] end"
        ),
    )
    .await;
    one(&mut *session, &format!("create database [{quoted}]")).await;
    session.close().await;
    let target = target("require").with_database(name);
    SqlServerConnector.open(&target, &secret()).await.unwrap()
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn every_type_arrives_exactly() {
    use LogicalType as L;
    let text = |v: &str| Value::Text(v.into());
    let decimal = |v: &str| Value::Decimal(v.into());
    let at = |kind, v: &str| Value::Temporal {
        kind,
        text: v.into(),
    };
    let (date, clock) = (TemporalKind::Date, TemporalKind::Time);
    let (moment, zoned) = (TemporalKind::DateTime, TemporalKind::DateTimeZoned);
    let cases = [
        ("int", "null", "int", L::Integer, Value::Null),
        ("bit", "1", "bit", L::Bool, Value::Bool(true)),
        ("tinyint", "255", "tinyint", L::Integer, Value::Int(255)),
        ("smallint", "-5", "smallint", L::Integer, Value::Int(-5)),
        (
            "bigint",
            "-9223372036854775808",
            "bigint",
            L::Integer,
            Value::Int(i64::MIN),
        ),
        ("real", "0.1", "real", L::Float, Value::Float(0.1)),
        ("float", "1e300", "float", L::Float, Value::Float(1e300)),
        (
            "decimal(38, 20)",
            "-123456789012345678.00000000000000000001",
            "decimal",
            L::Decimal,
            decimal("-123456789012345678.00000000000000000001"),
        ),
        (
            "numeric(3, 2)",
            "0.5",
            "numeric",
            L::Decimal,
            decimal("0.50"),
        ),
        (
            "money",
            "-922337203685477.5808",
            "money",
            L::Decimal,
            decimal("-922337203685477.5808"),
        ),
        (
            "smallmoney",
            "1.5",
            "smallmoney",
            L::Decimal,
            decimal("1.5000"),
        ),
        (
            "nvarchar(20)",
            "N'ñandú 🦤'",
            "nvarchar",
            L::Text,
            text("ñandú 🦤"),
        ),
        ("varchar(max)", "'añ€'", "varchar", L::Text, text("añ€")),
        ("char(3)", "'a'", "char", L::Text, text("a  ")),
        ("text", "'largo'", "text", L::Text, text("largo")),
        ("ntext", "N'лист'", "ntext", L::Text, text("лист")),
        (
            "varbinary(5)",
            "0x00ff",
            "varbinary",
            L::Bytes,
            Value::Bytes(vec![0, 255]),
        ),
        (
            "date",
            "'20260102'",
            "date",
            L::Temporal(date),
            at(date, "2026-01-02"),
        ),
        (
            "time(3)",
            "'03:04:05.678'",
            "time",
            L::Temporal(clock),
            at(clock, "03:04:05.678"),
        ),
        (
            "datetime",
            "'17530101 03:04:05.677'",
            "datetime",
            L::Temporal(moment),
            at(moment, "1753-01-01 03:04:05.677"),
        ),
        (
            "smalldatetime",
            "'20260102 03:04'",
            "smalldatetime",
            L::Temporal(moment),
            at(moment, "2026-01-02 03:04:00"),
        ),
        (
            "datetime2",
            "'2026-01-02 03:04:05.1234567'",
            "datetime2",
            L::Temporal(moment),
            at(moment, "2026-01-02 03:04:05.1234567"),
        ),
        (
            "datetimeoffset(0)",
            "'2026-01-02 03:04:05 -05:30'",
            "datetimeoffset",
            L::Temporal(zoned),
            at(zoned, "2026-01-02 03:04:05 -05:30"),
        ),
        (
            "uniqueidentifier",
            "'6f9619ff-8b86-d011-b42d-00c04fc964ff'",
            "uniqueidentifier",
            L::Text,
            text("6F9619FF-8B86-D011-B42D-00C04FC964FF"),
        ),
        ("xml", "'<a>ñ</a>'", "xml", L::Text, text("<a>ñ</a>")),
        (
            "sql_variant",
            "cast(7 as smallint)",
            "sql_variant",
            L::Unknown,
            Value::Int(7),
        ),
        (
            "hierarchyid",
            "'/1/'",
            "hierarchyid",
            L::Bytes,
            Value::Bytes(vec![0x58]),
        ),
    ];
    let mut session = fresh("dbv_tipos").await;
    let columns = cases.iter().enumerate();
    let columns: Vec<_> = columns
        .map(|(i, case)| format!("c{i} {} null", case.0))
        .collect();
    let create = format!("create table tipos ({}, rv rowversion)", columns.join(", "));
    let values: Vec<_> = cases.iter().map(|case| case.1).collect();
    let insert = format!("insert into tipos values ({}, default)", values.join(", "));
    for text in [&create, &insert] {
        one(&mut *session, text).await;
    }
    let output = one(&mut *session, "select * from tipos as t").await;
    for (index, (_, sql, native_type, logical_type, value)) in cases.into_iter().enumerate() {
        let column = &output.columns[index];
        assert_eq!(column.native_type, native_type, "{sql}");
        assert_eq!(column.logical_type, logical_type, "{sql}");
        assert_eq!(output.rows[0][index], value, "{sql}");
    }
    assert_eq!(output.columns.last().unwrap().native_type, "rowversion");
    let origin = output.columns[0].origin.as_ref().unwrap();
    assert_eq!(origin.table, ["dbv_tipos", "dbo", "tipos"]);
    assert_eq!(origin.column, "c0");
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn a_batch_gives_every_result_and_message() {
    let mut session = open().await;
    let s = &mut *session;
    one(s, "create table #t (a int not null)").await;
    let insert = "insert into #t values (1), (2), (3)";
    assert_eq!(one(s, insert).await.affected, Some(3));
    let text = "print 'uno'; select 1; print 'dos'; select 2, N'ñ'";
    let output = one(s, text).await;
    assert_eq!(
        output.rows,
        [
            vec![Value::Int(1)],
            vec![Value::Int(2), Value::Text("ñ".into())]
        ]
    );
    assert_eq!(output.notices, ["uno", "dos"]);

    // Lo que va detrás de un error también se ejecuta, y el error se cuenta.
    let text = "insert into #t values (4); insert into #t values (null); insert into #t values (5)";
    let error = run(s, text).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Constraint);
    let count = one(s, "select count(*) from #t").await;
    assert_eq!(count.rows, [[Value::Int(5)]]);
    // Un error a mitad de las filas no se lleva las anteriores ni la sesión.
    let error = run(s, "select 10 / (3 - a) from #t order by a").await;
    assert_eq!(error.unwrap_err().kind, ErrorKind::Server);
    one(s, "select 1").await;
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn transactions_typed_by_hand_are_tracked() {
    let mut session = open().await;
    one(&mut *session, "begin tran").await;
    assert_eq!(session.state(), SessionState::InTransaction);
    session.transaction(Transaction::Begin).await.unwrap_err();
    let error = run(&mut *session, "select nada").await.unwrap_err();
    assert_eq!(error.session, SessionState::InTransaction);
    // Un error con `xact_abort` la revierte entera.
    let text = "set xact_abort on; select 1 / 0";
    let error = run(&mut *session, text).await.unwrap_err();
    assert_eq!(error.session, SessionState::Ready);
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn savepoints_undo_part_of_a_transaction() {
    let mut session = open().await;
    one(&mut *session, "create table #t (a int)").await;
    let name = "con ] corchete y un nombre demasiado largo".to_owned();
    let insert = "insert into #t values (1)";
    session.transaction(Transaction::Begin).await.unwrap();
    one(&mut *session, insert).await;
    // Con el mismo nombre vale el último, también la segunda vez que se vuelve a él.
    for _ in 0..2 {
        let save = Transaction::Savepoint(name.clone());
        session.transaction(save).await.unwrap();
        one(&mut *session, insert).await;
    }
    for command in [
        Transaction::RollbackTo(name.clone()),
        Transaction::RollbackTo(name.clone()),
        Transaction::Release(name),
    ] {
        let state = session.transaction(command).await;
        assert_eq!(state, Ok(SessionState::InTransaction));
    }
    session.transaction(Transaction::Commit).await.unwrap();
    let output = one(&mut *session, "select * from #t").await;
    assert_eq!(output.rows, [[Value::Int(1)], [Value::Int(1)]]);
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn errors_are_classified_and_located() {
    let mut session = open().await;
    let s = &mut *session;
    for (text, kind, place) in [
        ("select 'ñ'\nfrom a b c", ErrorKind::Syntax, "c"),
        (
            "select 'ñ', nada\nfrom sys.tables",
            ErrorKind::Server,
            "nada",
        ),
        (
            "select 1;\n\n  select * from no_existe",
            ErrorKind::Server,
            "no_existe",
        ),
    ] {
        let error = run(s, text).await.unwrap_err();
        assert_eq!((error.kind, error.position), (kind, text.rfind(place)));
    }
    let error = run(s, "select * from no_existe").await.unwrap_err();
    assert_eq!(error.native_code.as_deref(), Some("208"));
    one(s, "create table #u (a int primary key)").await;
    let error = run(s, "insert into #u values (1), (1)").await;
    assert_eq!(error.unwrap_err().kind, ErrorKind::Constraint);
    assert_eq!(s.state(), SessionState::Ready);
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn plans_are_shown_without_running_anything() {
    let mut session = open().await;
    let s = &mut *session;
    one(s, "create table #t (a int)").await;
    let output = one(s, "explain select * from sys.objects where name = 'a'").await;
    assert_eq!(output.columns.len(), 1);
    let plan = format!("{:?}", output.rows);
    assert!(plan.contains("|--") && plan.contains("coste"), "{plan}");
    one(s, "explain insert into #t values (1)").await;
    run(s, "explain selec from").await.unwrap_err();
    let output = one(s, "select count(*) from #t").await;
    assert_eq!(output.rows, [[Value::Int(0)]]);
}

/// Mucho más de lo que se podría leer en el plazo de las pruebas.
const HUGE: &str = "select replicate(cast('x' as varchar(max)), 20000) \
                    from sys.all_columns a cross join sys.all_columns b";

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn dropping_a_huge_result_cancels_it() {
    let mut session = open().await;
    session.transaction(Transaction::Begin).await.unwrap();
    {
        let mut stream = session.execute(request(HUGE)).await.unwrap();
        first_page(&mut *stream).await;
    }
    let start = Instant::now();
    for _ in 0..20 {
        one(&mut *session, "select 1").await;
    }
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(session.state(), SessionState::InTransaction);
}

/// Una sentencia puede acabar justo antes de que llegue su cancelación.
#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn a_cancellation_that_arrives_late_hits_nothing_else() {
    let mut session = open().await;
    for round in 0..60 {
        let canceller = session.canceller();
        let request = request("waitfor delay '00:00:00.010'");
        let id = request.execution;
        let cancel = async {
            sleep(Duration::from_micros(round * 250)).await;
            canceller.cancel(id).await.unwrap();
        };
        let running = async {
            let mut stream = session.execute(request).await.unwrap();
            loop {
                match stream.next(Demand::default()).await {
                    Ok(StreamEvent::Finished(_)) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        };
        tokio::join!(cancel, running);
        let next = run(&mut *session, "select 7").await;
        assert_eq!(next.unwrap().rows, [[Value::Int(7)]], "ronda {round}");
    }
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn databases_schemas_tables_and_fields_are_listed() {
    let mut session = fresh("dbv_listado").await;
    for text in [
        "create schema [mis ventas]",
        "create table [mis ventas].B (id bigint, nombre nvarchar(20), otro varchar(max), \
         d decimal(10, 2), z datetime2(3), rv rowversion)",
        "create table [mis ventas].a (id int)",
        "create view [mis ventas].v as select 1 as uno",
        // El árbol no sigue a quien cambia de base de datos.
        "use master",
    ] {
        one(&mut *session, text).await;
    }
    let databases = session.databases().await.unwrap();
    let place = |name| databases.iter().position(|found| found == name).unwrap();
    assert!(place("dbv_listado") < place("master"));

    let listed = session.list(&[], None).await.unwrap().objects;
    let listed: Vec<_> = listed.iter().map(|o| (o.name.as_str(), o.kind)).collect();
    assert_eq!(
        listed,
        [
            ("dbo", ObjectKind::Schema),
            ("mis ventas", ObjectKind::Schema)
        ]
    );
    let path = ["mis ventas".to_owned()];
    let listed = session.list(&path, None).await.unwrap().objects;
    let listed: Vec<_> = listed.iter().map(|o| (o.name.as_str(), o.kind)).collect();
    assert_eq!(
        listed,
        [
            ("B", ObjectKind::Table),
            ("a", ObjectKind::Table),
            ("v", ObjectKind::View)
        ]
    );
    let path = ["mis ventas".to_owned(), "B".to_owned()];
    let fields = session.fields(&path).await.unwrap();
    let fields: Vec<_> = fields
        .iter()
        .map(|f| (f.name.as_str(), f.native_type.as_str(), f.logical_type))
        .collect();
    assert_eq!(
        fields,
        [
            ("id", "bigint", LogicalType::Integer),
            ("nombre", "nvarchar(20)", LogicalType::Text),
            ("otro", "varchar(max)", LogicalType::Text),
            ("d", "decimal(10, 2)", LogicalType::Decimal),
            (
                "z",
                "datetime2(3)",
                LogicalType::Temporal(TemporalKind::DateTime)
            ),
            ("rv", "rowversion", LogicalType::Bytes),
        ]
    );
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn long_listings_are_paged() {
    let mut session = fresh("dbv_paginas").await;
    let create = "declare @n int = 0, @s nvarchar(200); while @n < 600 begin \
                  set @s = concat('create table t', @n, ' (a int)'); exec (@s); set @n += 1 end";
    one(&mut *session, create).await;
    let path = ["dbo".to_owned()];
    let first = session.list(&path, None).await.unwrap();
    assert_eq!(first.objects.len(), 500);
    let second = session.list(&path, first.next).await.unwrap();
    assert_eq!((second.objects.len(), second.next), (100, None));
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn the_preview_reads_objects_with_awkward_names() {
    let mut session = fresh("dbv raro]").await;
    for text in [
        "create schema [mis ]]datos]",
        "select 7 as id into [mis ]]datos].[select.a'b]",
    ] {
        one(&mut *session, text).await;
    }
    let object = ["mis ]datos".to_owned(), "select.a'b".to_owned()];
    let preview = SqlServerConnector.preview(&object, ObjectKind::Table);
    let output = one(&mut *session, &preview).await;
    assert_eq!(output.rows, [[Value::Int(7)]]);
    assert_eq!(session.fields(&object).await.unwrap().len(), 1);
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn keys_and_definitions_are_read() {
    let mut session = fresh("dbv_ddl").await;
    for text in [
        "create type telefono from varchar(20) not null",
        "create table clientes (id int primary key)",
        "create table pedidos (
            id int identity(10, 5) constraint pk primary key,
            cliente int,
            nombre nvarchar(20) collate Latin1_General_BIN2 constraint d default N'ñ',
            tel telefono,
            total as (id * 2) persisted not null,
            constraint u unique nonclustered (cliente desc, nombre),
            constraint f foreign key (cliente) references clientes (id) on delete cascade,
            constraint c check (id > 0))",
        "create index n on pedidos (nombre) include (tel) where nombre is not null",
        "create view v as select id from pedidos",
    ] {
        one(&mut *session, text).await;
    }
    let object = |name: &str| ["dbo".to_owned(), name.to_owned()];
    let keys = session.keys(&object("pedidos")).await.unwrap();
    let keys: Vec<_> = keys
        .iter()
        .map(|key| (key.name.as_str(), key.kind, key.definition.as_str()))
        .collect();
    assert_eq!(
        keys,
        [
            ("pk", KeyKind::Primary, "clustered (id)"),
            ("u", KeyKind::Unique, "nonclustered (cliente desc, nombre)"),
            ("f", KeyKind::Foreign, "(cliente) references clientes (id)"),
            (
                "n",
                KeyKind::Index,
                "nonclustered (nombre) include (tel) where ([nombre] IS NOT NULL)"
            ),
        ]
    );
    let table = session.definition(&object("pedidos")).await.unwrap();
    for part in [
        "create table [dbo].[pedidos] (",
        "[id] int identity(10, 5) not null",
        "collate Latin1_General_BIN2 constraint [d] default (N'ñ')",
        "[tel] [dbo].[telefono] not null",
        "[total] as ([id]*(2)) persisted not null",
        "foreign key ([cliente]) references [dbo].[clientes] ([id]) on delete cascade",
        "include ([tel]) where ([nombre] IS NOT NULL);",
    ] {
        assert!(table.contains(part), "{part}\n{table}");
    }
    // Sirve para crearla otra vez igual.
    one(&mut *session, "drop view v; drop table pedidos").await;
    one(&mut *session, &table).await;
    let again = session.definition(&object("pedidos")).await.unwrap();
    assert_eq!(table, again);
    one(&mut *session, "create view v as select id from pedidos").await;
    let view = session.definition(&object("v")).await.unwrap();
    assert_eq!(view, "create view v as select id from pedidos\n");
    assert!(session.definition(&object("nada")).await.is_err());
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn tables_with_history_are_recreated() {
    let mut session = fresh("dbv_historia").await;
    let create = "create table t (id int primary key, n int,
        desde datetime2 generated always as row start hidden not null,
        hasta datetime2 generated always as row end hidden not null,
        period for system_time (desde, hasta))
        with (system_versioning = on (history_table = dbo.t_antes))";
    one(&mut *session, create).await;
    let object = ["dbo".to_owned(), "t".to_owned()];
    let text = session.definition(&object).await.unwrap();
    let drop = "alter table t set (system_versioning = off); drop table t; drop table t_antes";
    one(&mut *session, drop).await;
    one(&mut *session, &text).await;
    let table = session.table(&object).await.unwrap();
    let writable: Vec<_> = table.columns.iter().map(|column| column.writable).collect();
    assert_eq!(writable, [true, true, false, false]);
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn a_network_cut_ends_the_query() {
    let (target, proxy) = network().await;
    let mut session = SqlServerConnector.open(&target, &secret()).await.unwrap();
    let cut = async {
        sleep(Duration::from_millis(200)).await;
        proxy.abort();
    };
    let (result, ()) = tokio::join!(run(&mut *session, "waitfor delay '00:01:00'"), cut);
    assert_eq!(result.unwrap_err().kind, ErrorKind::ConnectionLost);
    assert_eq!(session.state(), SessionState::Lost);
    let commit = session.transaction(Transaction::Commit).await;
    assert_eq!(commit.unwrap_err().kind, ErrorKind::ConnectionLost);
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn a_network_cut_while_committing_leaves_the_outcome_unknown() {
    let (target, proxy) = network().await;
    let mut session = SqlServerConnector.open(&target, &secret()).await.unwrap();
    session.transaction(Transaction::Begin).await.unwrap();
    proxy.abort();
    sleep(Duration::from_millis(50)).await;
    let result = session.transaction(Transaction::Commit).await;
    assert_eq!(result.unwrap_err().kind, ErrorKind::OutcomeUnknown);
}

/// Red intermedia que se puede cortar.
async fn network() -> (Target, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target {
        port: listener.local_addr().unwrap().port(),
        ..target("disable")
    };
    let proxy = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut server = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
    });
    (target, proxy)
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn rows_are_changed_from_a_result() {
    let mut session = fresh("dbv_editar").await;
    let s = &mut *session;
    let sql = SqlServerConnector.change_sql().unwrap();
    for text in [
        // En español, el día va antes que el mes también en las fechas con guiones.
        "set language spanish",
        "create table [Mi ]]tabla] (
            id binary(2) primary key, n bigint, d decimal(10, 2), f real, g float,
            t nvarchar(max), l varchar(20), c char(5), y varbinary(max), b bit,
            dt datetime, d2 datetime2, z datetimeoffset, h time, da date, sd smalldatetime,
            u uniqueidentifier, m money, tx text, im image, x xml, j as (len(l)), rv rowversion)",
        r#"insert into [Mi ]]tabla] (id, n, d, f, g, t, l, c, y, b, dt, d2, z, h, da, sd, u, m,
            tx, im, x) values (0x00ff, 9223372036854775807, 1.50, 3.14159265, 1e-300,
            N'it''s \ ñ 🦤', 'añB', 'ab', 0x00ff, 1, '20260102 03:04:05.677',
            '20260102 03:04:05.1234567', '20260102 03:04:05 +05:00', '10:00', '20260102',
            '20260102 03:04', newid(), 1.5, 'añ', 0x01, '<a/>')"#,
    ] {
        one(s, text).await;
    }
    let select = "select * from [Mi ]]tabla]";
    let output = one(s, select).await;
    let origin = output.columns[0].origin.clone().unwrap();
    let table = s.table(&origin.table).await.unwrap();
    assert_eq!(table.path, ["dbv_editar", "dbo", "Mi ]tabla"]);
    assert_eq!(table.keys, [[0]]);
    assert!(!table.columns[21].writable && !table.columns[22].writable);
    assert!(table.columns[1].writable);
    let ids = output
        .columns
        .iter()
        .map(|c| &c.origin.as_ref().unwrap().column);
    assert!(ids.eq(table.columns.iter().map(|column| &column.id)));

    // Cada valor leído se vuelve a encontrar. El XML no se compara.
    let before: Vec<_> = output.rows[0].iter().cloned().enumerate().collect();
    for (column, value) in before.iter().filter(|(column, _)| *column != 20) {
        let column = &table.columns[*column];
        let condition = sql.keeps(column, value, false).unwrap();
        let found = one(s, &format!("{select} where {condition}")).await;
        assert_eq!(found.rows.len(), 1, "{condition}");
    }
    let key = vec![before[0].clone()];
    let after = [
        (1, NewValue::Text("7".into())),
        (5, NewValue::Text("a\\\n'ñ".into())),
        (8, NewValue::Text("0x01".into())),
        (9, NewValue::Text("false".into())),
        (10, NewValue::Text("2026-02-03 04:05".into())),
        (12, NewValue::Null),
        (14, NewValue::Text("2026-02-03".into())),
    ];
    let update = Change::Update {
        key: key.clone(),
        before: before.clone(),
        after: after.into(),
    };
    let update = statement(sql, &table, &update).unwrap();
    // Aunque se trabaje en otra base de datos, cambia la misma tabla.
    one(s, "use master").await;
    assert_eq!(one(s, &update).await.affected, Some(1), "{update}");
    assert_eq!(one(s, &update).await.affected, Some(0), "ya cambió");
    one(s, "use dbv_editar").await;
    // Las mayúsculas cuentan.
    let same = |before: &str| Change::Update {
        key: key.clone(),
        before: vec![(6, Value::Text(before.into()))],
        after: vec![(6, NewValue::Text("añB".into()))],
    };
    for (before, rows) in [("añB", 1), ("añb", 0)] {
        let text = statement(sql, &table, &same(before)).unwrap();
        assert_eq!(one(s, &text).await.affected, Some(rows), "{text}");
    }
    let row = &one(s, select).await.rows[0];
    assert_eq!(row[1], Value::Int(7));
    assert_eq!(row[5], Value::Text("a\\\n'ñ".into()));
    assert_eq!(row[8], Value::Bytes(vec![1]));
    assert_eq!((&row[9], &row[12]), (&Value::Bool(false), &Value::Null));
    let moment = |kind, text: &str| Value::Temporal {
        kind,
        text: text.into(),
    };
    assert_eq!(
        row[10],
        moment(TemporalKind::DateTime, "2026-02-03 04:05:00.000")
    );
    assert_eq!(row[14], moment(TemporalKind::Date, "2026-02-03"));

    let before = row.iter().cloned().enumerate().collect();
    let delete = statement(sql, &table, &Change::Delete { key, before }).unwrap();
    assert_eq!(one(s, &delete).await.affected, Some(1), "{delete}");
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn numbered_rows_can_be_copied() {
    let mut session = fresh("dbv_copiar").await;
    let s = &mut *session;
    let sql = SqlServerConnector.change_sql().unwrap();
    one(
        s,
        "create table t (id int identity primary key, a int default 3)",
    )
    .await;
    let path = ["dbo".to_owned(), "t".to_owned()];
    let table = s.table(&path).await.unwrap();
    assert!(!table.columns[0].writable && table.columns[0].numbered);
    let insert = Insert::new(sql, &table.path, ["id", "a"], true);
    let rows = ["(7, 1)".to_owned(), "(9, 2)".to_owned()];
    assert_eq!(one(s, &insert.statement(&rows)).await.affected, Some(2));
    let empty = statement(sql, &table, &Change::Insert { values: vec![] }).unwrap();
    assert_eq!(one(s, &empty).await.affected, Some(1));
    let output = one(s, "select * from t").await;
    assert_eq!(output.rows[2], [Value::Int(10), Value::Int(3)]);
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn only_tables_with_a_safe_key_can_be_edited() {
    let mut session = fresh("dbv_claves").await;
    let s = &mut *session;
    for text in [
        "create table t (a int unique, b int not null, c int not null, unique (c, b))",
        "create unique index parcial on t (b) where b > 0",
        "create unique index parado on t (c)",
        "alter index parado on t disable",
        "create view v as select x.c, y.b from t x cross join t y",
    ] {
        one(s, text).await;
    }
    let path = |name: &str| ["dbo".to_owned(), name.to_owned()];
    assert_eq!(s.table(&path("t")).await.unwrap().keys, [[2, 1]]);
    for name in ["v", "nada"] {
        let error = s.table(&path(name)).await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
    }
    let text = "select a + 1, (select max(b) from t), (select top 1 b from t) from t";
    let output = one(s, text).await;
    assert!(output.columns.iter().all(|column| column.origin.is_none()));
    // Las columnas que el servidor añade para sí no se cuentan.
    let output = one(s, "select a from t union all select b from t").await;
    assert!(output.columns[0].origin.is_none());
    let output = one(s, "-- hola\nselect b as c from t").await;
    assert_eq!(output.columns[0].origin.as_ref().unwrap().column, "b");
}

#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn routines_and_triggers_are_read_and_recreated() {
    let mut session = fresh("dbv_programas").await;
    let s = &mut *session;
    for text in [
        "create table pedidos (id int, n int)",
        "create function [to]]tal](@a int, @b varchar(20)) returns decimal(10,2) as \
         begin return @a end",
        "create function filas(@a int) returns table as return select @a as a",
        "create procedure cerrar @a int, @b int output as set @b = @a",
        "create trigger despues on pedidos after insert, update as print 'hola'",
        "create trigger parado on pedidos instead of delete as print 'nada'",
        "disable trigger parado on pedidos",
    ] {
        one(s, text).await;
    }
    let schema = ["dbo".to_owned()];
    let routines = s.routines(&schema).await.unwrap();
    let listed: Vec<_> = routines
        .iter()
        .map(|p| (p.name.as_str(), p.kind, p.detail.as_str()))
        .collect();
    let (function, procedure) = (ProgramKind::Function, ProgramKind::Procedure);
    assert_eq!(
        listed,
        [
            ("cerrar", procedure, "(@a int, @b int output)"),
            ("filas", function, "(@a int) returns table"),
            (
                "to]tal",
                function,
                "(@a int, @b varchar(20)) returns decimal(10, 2)"
            ),
        ]
    );
    let table = ["dbo".to_owned(), "pedidos".to_owned()];
    let triggers = s.triggers(&table).await.unwrap();
    let listed: Vec<_> = triggers
        .iter()
        .map(|p| (p.name.as_str(), p.detail.as_str(), p.enabled))
        .collect();
    assert_eq!(
        listed,
        [
            ("despues", "after insert, update", true),
            ("parado", "instead of delete", false)
        ]
    );
    for program in routines.iter().chain(&triggers) {
        let parent = match program.kind {
            ProgramKind::Trigger => table.as_slice(),
            _ => schema.as_slice(),
        };
        let path = [parent, std::slice::from_ref(&program.name)].concat();
        let source = s.source(program.kind, &path).await.unwrap();
        let kind = format!("{:?}", program.kind).to_lowercase();
        let name = program.name.replace(']', "]]");
        one(s, &format!("drop {kind} [{name}]")).await;
        for batch in source.split("\ngo\n") {
            one(s, batch).await;
        }
        assert_eq!(s.source(program.kind, &path).await.unwrap(), source);
    }
    let missing = ["dbo".to_owned(), "nada".to_owned()];
    assert!(s.source(function, &missing).await.is_err());
    one(s, "create procedure oculto with encryption as select 1").await;
    let hidden = ["dbo".to_owned(), "oculto".to_owned()];
    let error = s.source(procedure, &hidden).await.unwrap_err();
    assert!(error.message.contains("cifrado"), "{error}");
}

/// Los tipos que llegaron con SQL Server 2025. En los anteriores no comprueba nada.
#[tokio::test]
#[ignore = "necesita SQL Server"]
async fn json_and_vectors_are_read() {
    let mut session = fresh("dbv_json").await;
    let s = &mut *session;
    let version = one(
        s,
        "select cast(serverproperty('ProductMajorVersion') as int)",
    )
    .await;
    if !matches!(version.rows[0][0], Value::Int(17..)) {
        return;
    }
    let create = "create table t (id int primary key, j json, v vector(3))";
    one(s, create).await;
    one(
        s,
        r#"insert into t values (1, '{"a": "ñ"}', '[1, 2.5, -3]')"#,
    )
    .await;
    let output = one(s, "select j, v from t").await;
    assert_eq!(output.rows[0][0], Value::Json(r#"{"a":"ñ"}"#.into()));
    let text = format!("{:?}", output.rows[0][1]);
    assert!(text.contains("[1,2.5,-3]"), "{text}");
    let fields = s.fields(&["dbo".to_owned(), "t".to_owned()]).await.unwrap();
    assert_eq!(fields[2].native_type, "vector(3)");
    let table = s.table(&["dbo".to_owned(), "t".to_owned()]).await.unwrap();
    let sql = SqlServerConnector.change_sql().unwrap();
    let condition = sql.keeps(&table.columns[1], &output.rows[0][0], false);
    let text = format!("select * from t where {}", condition.unwrap());
    assert_eq!(one(s, &text).await.rows.len(), 1);
}
