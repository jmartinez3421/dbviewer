//! Pruebas contra un MySQL 8 real.
//!
//! Necesitan un servidor en `127.0.0.1:3306`, con TLS y el usuario `root` con
//! contraseña `root`. Se ejecutan con `cargo test -p dbv-driver-mysql -- --ignored`.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use dbv_core::{
    connector::{
        Connector, Credentials, Demand, ExecutionId, KeyKind, ObjectKind, ProgramKind, Request,
        ResultStream, Secret, Session, SessionState, Stage, StreamEvent, Target, Transaction,
    },
    edit::{Change, NewValue, statement},
    error::{DbError, ErrorKind},
    page::ValueRef,
    value::{Column, LogicalType, TemporalKind, Value},
};
use dbv_driver_mock::{
    conformance::{self, Harness, Queries},
    sshd::Sshd,
};
use dbv_driver_mysql::MySqlConnector;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::sleep,
};

fn target(tls: &str) -> Target {
    Target {
        host: "127.0.0.1".into(),
        port: 3306,
        user: "root".into(),
        database: "mysql".into(),
        tunnel: None,
        options: [("tls".to_owned(), tls.to_owned())].into(),
    }
}

fn secret() -> Credentials {
    password("root")
}

fn password(password: &str) -> Credentials {
    Credentials {
        password: Secret::new(password),
        ..Credentials::default()
    }
}

async fn open() -> Box<dyn Session> {
    let opened = MySqlConnector.open(&target("require"), &secret()).await;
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
        connector: Box::new(MySqlConnector),
        target,
        credentials: secret(),
        queries: Queries {
            rows: |n| {
                format!(
                    "select /*+ set_var(cte_max_recursion_depth = 1000000) */ n, \
                     concat('fila ', n) as nombre from (with recursive s (n) as \
                     (select 1 union all select n + 1 from s where n < {n}) \
                     select n from s) t where n <= {n}"
                )
            },
            slow: "select sleep(60), table_name from information_schema.tables".into(),
            invalid: "selec 1".into(),
            lose_connection: "kill connection_id()".into(),
        },
    }
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn conformance_suite() {
    for tls in ["disable", "require"] {
        conformance::run(&harness(target(tls))).await;
    }
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn it_works_through_an_ssh_tunnel() {
    let server = Sshd::start();
    let target = Target {
        tunnel: Some(server.tunnel()),
        ..target("require")
    };
    let report = MySqlConnector.test(&target, &secret()).await;
    let stages: Vec<_> = report.stages.iter().map(|(stage, _)| *stage).collect();
    assert!(report.is_ok(), "{report:?}");
    assert_eq!(stages[..2], [Stage::Tunnel, Stage::Network]);
    conformance::run(&harness(target)).await;
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn connection_failures_name_their_stage() {
    async fn failed_stage(target: Target, secret: Credentials) -> Stage {
        let report = MySqlConnector.test(&target, &secret).await;
        let (stage, result) = report.stages.last().cloned().unwrap();
        assert_eq!(result.unwrap_err().kind, ErrorKind::Connect(stage));
        let opened = MySqlConnector.open(&target, &secret).await;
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
#[ignore = "necesita MySQL"]
async fn every_type_arrives_exactly() {
    use LogicalType as L;
    let text = |v: &str| Value::Text(v.into());
    let time = |kind, v: &str| Value::Temporal {
        kind,
        text: v.into(),
    };
    let cases = [
        ("int", "null", "int", L::Integer, Value::Null),
        ("tinyint", "-5", "tinyint", L::Integer, Value::Int(-5)),
        (
            "bigint unsigned",
            "18446744073709551615",
            "bigint unsigned",
            L::Integer,
            Value::UInt(u64::MAX),
        ),
        ("float", "0.1", "float", L::Float, Value::Float(0.1)),
        (
            "decimal(40, 20)",
            "'12345678901234567890.12345678901234567890'",
            "decimal",
            L::Decimal,
            Value::Decimal("12345678901234567890.12345678901234567890".into()),
        ),
        (
            "varchar(20)",
            "'ñandú 🦤'",
            "varchar",
            L::Text,
            text("ñandú 🦤"),
        ),
        ("text", "'largo'", "text", L::Text, text("largo")),
        ("enum('a', 'b')", "'b'", "enum", L::Text, text("b")),
        ("set('a', 'b')", "'a,b'", "set", L::Text, text("a,b")),
        (
            "blob",
            "x'00ff'",
            "blob",
            L::Bytes,
            Value::Bytes(vec![0, 255]),
        ),
        (
            "bit(10)",
            "b'1000000001'",
            "bit",
            L::Integer,
            Value::UInt(513),
        ),
        ("year", "2026", "year", L::Integer, Value::Int(2026)),
        (
            "date",
            "'2026-01-02'",
            "date",
            L::Temporal(TemporalKind::Date),
            time(TemporalKind::Date, "2026-01-02"),
        ),
        (
            "time(3)",
            "'-123:04:05.678'",
            "time",
            L::Temporal(TemporalKind::Time),
            time(TemporalKind::Time, "-123:04:05.678"),
        ),
        (
            "datetime(6)",
            "'2026-01-02 03:04:05.678901'",
            "datetime",
            L::Temporal(TemporalKind::DateTime),
            time(TemporalKind::DateTime, "2026-01-02 03:04:05.678901"),
        ),
        (
            "json",
            r#"'{"b": 1.0, "a": 2}'"#,
            "json",
            L::Json,
            Value::Json(r#"{"a": 2, "b": 1.0}"#.into()),
        ),
    ];
    let mut session = open().await;
    run(&mut *session, "create database if not exists dbv_pruebas")
        .await
        .unwrap();
    let columns = cases.iter().enumerate();
    let columns: Vec<_> = columns
        .map(|(i, case)| format!("c{i} {}", case.0))
        .collect();
    let create = format!("create table dbv_pruebas.tipos ({})", columns.join(", "));
    let values: Vec<_> = cases.iter().map(|case| case.1).collect();
    let insert = format!(
        "insert into dbv_pruebas.tipos values ({})",
        values.join(", ")
    );
    for text in ["drop table if exists dbv_pruebas.tipos", &create, &insert] {
        run(&mut *session, text).await.unwrap();
    }
    let select = "select * from dbv_pruebas.tipos as t";
    let output = run(&mut *session, select).await.unwrap();
    for (index, (_, sql, native_type, logical_type, value)) in cases.into_iter().enumerate() {
        let column = &output.columns[index];
        assert_eq!(column.native_type, native_type, "{sql}");
        assert_eq!(column.logical_type, logical_type, "{sql}");
        assert_eq!(output.rows[0][index], value, "{sql}");
    }
    let origin = output.columns[0].origin.as_ref().unwrap();
    assert_eq!(origin.table, ["dbv_pruebas", "tipos"]);
    assert_eq!(origin.column, "c0");
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn writes_report_affected_rows_and_warnings() {
    let mut session = open().await;
    run(&mut *session, "create temporary table t (a int)")
        .await
        .unwrap();
    let insert = "insert into t values (1), (2), (3)";
    assert_eq!(run(&mut *session, insert).await.unwrap().affected, Some(3));
    let output = run(&mut *session, "select 1 / 0").await.unwrap();
    assert_eq!(output.rows, [[Value::Null]]);
    assert!(output.notices[0].contains("Division by 0"), "{output:?}");
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn procedures_return_every_result() {
    let mut session = open().await;
    for text in [
        "create database if not exists dbv_pruebas",
        "drop procedure if exists dbv_pruebas.dos",
        "create procedure dbv_pruebas.dos() begin select 1; select 2, 3; end",
    ] {
        run(&mut *session, text).await.unwrap();
    }
    let output = run(&mut *session, "call dbv_pruebas.dos()").await.unwrap();
    assert_eq!(
        output.rows,
        [vec![Value::Int(1)], vec![Value::Int(2), Value::Int(3)]]
    );
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn transactions_typed_by_hand_are_tracked() {
    let mut session = open().await;
    run(&mut *session, "begin").await.unwrap();
    assert_eq!(session.state(), SessionState::InTransaction);
    // Empezar otra confirmaría la primera sin avisar.
    session.transaction(Transaction::Begin).await.unwrap_err();
    let error = run(&mut *session, "select nada").await.unwrap_err();
    assert_eq!(error.session, SessionState::InTransaction);
    // El DDL confirma la transacción.
    run(&mut *session, "create database if not exists dbv_pruebas")
        .await
        .unwrap();
    assert_eq!(session.state(), SessionState::Ready);
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn savepoints_undo_part_of_a_transaction() {
    let mut session = open().await;
    let name = "con `comillas`".to_owned();
    for command in [
        Transaction::Begin,
        Transaction::Savepoint(name.clone()),
        Transaction::RollbackTo(name),
    ] {
        let state = session.transaction(command).await;
        assert_eq!(state, Ok(SessionState::InTransaction));
    }
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn errors_are_classified_and_located() {
    let mut session = open().await;
    let text = "select 'ñ' form dual";
    let error = run(&mut *session, text).await.unwrap_err();
    assert_eq!(
        (error.kind, error.position),
        (ErrorKind::Syntax, text.find("dual"))
    );
    assert_eq!(error.native_code.as_deref(), Some("1064"));

    run(
        &mut *session,
        "create temporary table u (a int primary key)",
    )
    .await
    .unwrap();
    let insert = "insert into u values (1), (1)";
    let error = run(&mut *session, insert).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Constraint);

    let load = "load data local infile '/etc/hostname' into table u";
    run(&mut *session, load).await.unwrap_err();
    assert_eq!(session.state(), SessionState::Ready);
    run(&mut *session, "select 1").await.unwrap();
}

/// Mucho más de lo que se podría leer en el plazo de las pruebas.
const HUGE: &str = "with recursive s (n) as (select 1 union all select n + 1 from s where n < 1000) \
                    select a.n, repeat('x', 20000) from s a, s b";

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn dropping_a_huge_result_cancels_it() {
    let mut session = open().await;
    session.transaction(Transaction::Begin).await.unwrap();
    {
        let mut stream = session.execute(request(HUGE)).await.unwrap();
        first_page(&mut *stream).await;
    }
    let start = Instant::now();
    for _ in 0..20 {
        run(&mut *session, "select 1").await.unwrap();
    }
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(session.state(), SessionState::InTransaction);
}

/// Una sentencia puede acabar justo antes de que llegue su cancelación.
#[tokio::test]
#[ignore = "necesita MySQL"]
async fn a_cancellation_that_arrives_late_hits_nothing_else() {
    let mut session = open().await;
    for round in 0..60 {
        let canceller = session.canceller();
        let request = request("select sleep(0.01)");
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
#[ignore = "necesita MySQL"]
async fn tables_and_fields_are_listed() {
    let mut session = open().await;
    for text in [
        "create database if not exists dbv_listado",
        "create table if not exists dbv_listado.B (id bigint unsigned, nombre varchar(20))",
        "create table if not exists dbv_listado.b (id int)",
        "create or replace view dbv_listado.v as select 1",
    ] {
        run(&mut *session, text).await.unwrap();
    }
    let path = ["dbv_listado".to_owned()];
    let listed = session.list(&path, None).await.unwrap().objects;
    let listed: Vec<_> = listed.iter().map(|o| (o.name.as_str(), o.kind)).collect();
    assert_eq!(
        listed,
        [
            ("B", ObjectKind::Table),
            ("b", ObjectKind::Table),
            ("v", ObjectKind::View)
        ]
    );

    let path = ["dbv_listado".to_owned(), "B".to_owned()];
    let fields = session.fields(&path).await.unwrap();
    let fields: Vec<_> = fields
        .iter()
        .map(|f| (f.name.as_str(), f.native_type.as_str(), f.logical_type))
        .collect();
    assert_eq!(
        fields,
        [
            ("id", "bigint unsigned", LogicalType::Integer),
            ("nombre", "varchar(20)", LogicalType::Text),
        ]
    );
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn the_preview_reads_objects_with_awkward_names() {
    let mut session = open().await;
    for text in [
        "create database if not exists `Mis ``Datos```",
        "drop table if exists `Mis ``Datos```.`select.a``b`",
        "create table `Mis ``Datos```.`select.a``b` as select 7 as id",
    ] {
        run(&mut *session, text).await.unwrap();
    }
    let object = ["Mis `Datos`".to_owned(), "select.a`b".to_owned()];
    let preview = MySqlConnector.preview(&object, ObjectKind::Table);
    let output = run(&mut *session, &preview).await.unwrap();
    assert_eq!(output.rows, [[Value::Int(7)]]);
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn keys_and_definitions_are_read() {
    let mut session = open().await;
    for text in [
        "drop database if exists dbv_ddl",
        "create database dbv_ddl",
        "create table dbv_ddl.clientes (id int primary key)",
        "create table dbv_ddl.pedidos (id int primary key, cliente int, nombre varchar(20), \
         unique u (cliente, nombre), key n (nombre), \
         constraint f foreign key (cliente) references dbv_ddl.clientes (id))",
        "create view dbv_ddl.v as select id from dbv_ddl.pedidos",
    ] {
        run(&mut *session, text).await.unwrap();
    }
    let object = |name: &str| ["dbv_ddl".to_owned(), name.to_owned()];
    let keys = session.keys(&object("pedidos")).await.unwrap();
    let keys: Vec<_> = keys
        .iter()
        .map(|key| (key.name.as_str(), key.kind, key.definition.as_str()))
        .collect();
    assert_eq!(
        keys,
        [
            ("PRIMARY", KeyKind::Primary, "btree (id)"),
            ("u", KeyKind::Unique, "btree (cliente, nombre)"),
            ("f", KeyKind::Foreign, "(cliente) REFERENCES clientes(id)"),
            ("n", KeyKind::Index, "btree (nombre)"),
        ]
    );
    let table = session.definition(&object("pedidos")).await.unwrap();
    assert!(table.starts_with("CREATE TABLE `pedidos`"), "{table}");
    let view = session.definition(&object("v")).await.unwrap();
    assert!(view.contains("VIEW `dbv_ddl`.`v`"), "{view}");
    assert!(session.definition(&object("nada")).await.is_err());
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn a_network_cut_ends_the_query() {
    let (target, proxy) = network().await;
    let mut session = MySqlConnector.open(&target, &secret()).await.unwrap();
    let cut = async {
        sleep(Duration::from_millis(200)).await;
        proxy.abort();
    };
    let (result, ()) = tokio::join!(run(&mut *session, "select sleep(60)"), cut);
    assert_eq!(result.unwrap_err().kind, ErrorKind::ConnectionLost);
    assert_eq!(session.state(), SessionState::Lost);
    let commit = session.transaction(Transaction::Commit).await;
    assert_eq!(commit.unwrap_err().kind, ErrorKind::ConnectionLost);
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn a_network_cut_while_committing_leaves_the_outcome_unknown() {
    let (target, proxy) = network().await;
    let mut session = MySqlConnector.open(&target, &secret()).await.unwrap();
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
        let mut server = TcpStream::connect("127.0.0.1:3306").await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
    });
    (target, proxy)
}

async fn one(session: &mut dyn Session, text: &str) -> Output {
    let output = run(session, text).await;
    output.unwrap_or_else(|error| panic!("{text}: {error}"))
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn rows_are_changed_from_a_result() {
    let mut session = open().await;
    let s = &mut *session;
    let sql = MySqlConnector.change_sql().unwrap();
    for text in [
        "drop database if exists dbv_editar",
        "create database dbv_editar",
        "create table dbv_editar.`Mi ``tabla``` (
            id binary(2) primary key, n bigint unsigned, d decimal(10, 2), f float, g double,
            t text, l varchar(20) character set latin1, c char(5), y blob, j json,
            ts timestamp(3) null, h time, e enum('uno', 'dos'), b bit(4), yr year, dt date,
            s set('x', 'y'), p point, calc int as (1))",
        r#"insert into dbv_editar.`Mi ``tabla``` (id, n, d, f, g, t, l, c, y, j, ts, h, e, b, yr,
            dt, s, p) values (x'00ff', 18446744073709551615, 1.50, 3.14159265, 1e300,
            'it''s \\ \n ñ', 'añB', 'ab', x'00ff', '{"a":  "\\n"}', '2026-01-02 03:04:05.678',
            '-10:00:00', 'dos', 5, 2026, '2026-01-02', 'x,y', point(1, 2))"#,
    ] {
        one(s, text).await;
    }
    let select = "select * from dbv_editar.`Mi ``tabla```";
    let output = one(s, select).await;
    let origin = output.columns[0].origin.clone().unwrap();
    let table = s.table(&origin.table).await.unwrap();
    assert_eq!(table.path, ["dbv_editar", "Mi `tabla`"]);
    assert_eq!(table.keys, [[0]]);
    assert!(!table.columns[18].writable && !table.columns[17].writable);
    assert!(table.columns[1].writable);
    let ids = output
        .columns
        .iter()
        .map(|c| &c.origin.as_ref().unwrap().column);
    assert!(ids.eq(table.columns.iter().map(|column| &column.id)));

    // Cada valor leído se vuelve a encontrar.
    let before: Vec<_> = output.rows[0].iter().cloned().enumerate().collect();
    for (column, value) in before.iter().skip(1).filter(|(column, _)| *column != 17) {
        let column = &table.columns[*column];
        let condition = sql.keeps(column, value, false).unwrap();
        let found = one(s, &format!("{select} where {condition}")).await;
        assert_eq!(found.rows.len(), 1, "{condition}");
    }
    let key = vec![before[0].clone()];
    let after = [
        (1, NewValue::Text("7".into())),
        (5, NewValue::Text(r"a\'b".into())),
        (8, NewValue::Text("0x01".into())),
        (10, NewValue::Null),
        (13, NewValue::Text("6".into())),
    ];
    let update = Change::Update {
        key: key.clone(),
        before: before.clone(),
        after: after.into(),
    };
    let update = statement(sql, &table, &update).unwrap();
    assert_eq!(one(s, &update).await.affected, Some(1), "{update}");
    assert_eq!(one(s, &update).await.affected, Some(0), "ya cambió");
    // Escribir lo mismo también encuentra la fila, y las mayúsculas cuentan.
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
    assert_eq!(row[1], Value::UInt(7));
    assert_eq!(row[5], Value::Text(r"a\'b".into()));
    assert_eq!(row[8], Value::Bytes(vec![1]));
    assert_eq!((&row[10], &row[13]), (&Value::Null, &Value::UInt(6)));

    let before = row.iter().cloned().enumerate().collect();
    let delete = statement(sql, &table, &Change::Delete { key, before }).unwrap();
    assert_eq!(one(s, &delete).await.affected, Some(1), "{delete}");
    one(s, "drop database dbv_editar").await;
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn only_tables_with_a_safe_key_can_be_edited() {
    let mut session = open().await;
    let s = &mut *session;
    for text in [
        "drop database if exists dbv_claves",
        "create database dbv_claves",
        "create table dbv_claves.t (a int unique, b int not null, c int not null,
            unique z (c, b), unique y ((b + 1)))",
        "create table dbv_claves.isam (id int primary key) engine = myisam",
        "create view dbv_claves.v as select x.c, y.b from dbv_claves.t x, dbv_claves.t y",
    ] {
        one(s, text).await;
    }
    let path = |name: &str| ["dbv_claves".to_owned(), name.to_owned()];
    assert_eq!(s.table(&path("t")).await.unwrap().keys, [[2, 1]]);
    for name in ["isam", "v", "nada"] {
        let error = s.table(&path(name)).await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
    }
    let output = one(
        s,
        "select a + 1, (select max(b) from dbv_claves.t) from dbv_claves.t",
    )
    .await;
    assert!(output.columns.iter().all(|column| column.origin.is_none()));
    // Así se sabe que una vista no es la tabla que hay debajo.
    let output = one(s, "select * from dbv_claves.v").await;
    let origin = output.columns[0].origin.as_ref().unwrap();
    assert_eq!(origin.table, path("v"));
    let output = one(
        s,
        "select a, (select b from dbv_claves.t x limit 1) from dbv_claves.t",
    )
    .await;
    assert!(output.columns[1].origin.is_none());
    one(s, "drop database dbv_claves").await;
}

#[tokio::test]
#[ignore = "necesita MySQL"]
async fn routines_and_triggers_are_read_and_recreated() {
    let mut session = open().await;
    let s = &mut *session;
    for text in [
        "drop database if exists dbv_programas",
        "create database dbv_programas",
        "create table dbv_programas.pedidos (id int, n int)",
        // Una función y un procedimiento pueden llamarse igual.
        "create function dbv_programas.`to``tal`(a int, b varchar(20)) returns decimal(10,2) \
         deterministic return a",
        "create procedure dbv_programas.`to``tal`(in a int, out b int) begin set b = a; end",
        "create procedure dbv_programas.cerrar() select 1",
        "create trigger dbv_programas.antes before update on dbv_programas.pedidos \
         for each row begin set new.n = 1; end",
    ] {
        one(s, text).await;
    }
    let schema = ["dbv_programas".to_owned()];
    let routines = s.routines(&schema).await.unwrap();
    let mut listed: Vec<_> = routines
        .iter()
        .map(|p| (p.name.as_str(), p.kind, p.detail.as_str()))
        .collect();
    listed.sort_by_key(|(name, kind, _)| (*name, format!("{kind:?}")));
    let (function, procedure) = (ProgramKind::Function, ProgramKind::Procedure);
    assert_eq!(
        listed,
        [
            ("cerrar", procedure, "()"),
            (
                "to`tal",
                function,
                "(a int, b varchar(20)) returns decimal(10,2)"
            ),
            ("to`tal", procedure, "(a int, out b int)"),
        ]
    );
    let table = ["dbv_programas".to_owned(), "pedidos".to_owned()];
    let triggers = s.triggers(&table).await.unwrap();
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0].name, "antes");
    assert_eq!(triggers[0].detail, "before update");

    one(s, "use dbv_programas").await;
    for program in routines.iter().chain(&triggers) {
        let parent = match program.kind {
            ProgramKind::Trigger => table.as_slice(),
            _ => schema.as_slice(),
        };
        let path = [parent, std::slice::from_ref(&program.name)].concat();
        let source = s.source(program.kind, &path).await.unwrap();
        let kind = format!("{:?}", program.kind).to_lowercase();
        let name = program.name.replace('`', "``");
        one(s, &format!("drop {kind} dbv_programas.`{name}`")).await;
        one(s, source.strip_suffix(";\n").unwrap()).await;
        assert_eq!(s.source(program.kind, &path).await.unwrap(), source);
    }
    let missing = ["dbv_programas".to_owned(), "nada".to_owned()];
    assert!(s.source(function, &missing).await.is_err());
}

#[test]
fn only_the_engine_schemas_are_internal() {
    let internal = |name: &str| MySqlConnector.is_internal(&[name.to_owned()]);
    assert!(internal("sys") && internal("information_schema"));
    assert!(!internal("ventas"));
}
