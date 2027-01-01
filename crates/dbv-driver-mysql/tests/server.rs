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
        Connector, Credentials, Demand, ExecutionId, KeyKind, ObjectKind, Request, ResultStream,
        Secret, Session, SessionState, Stage, StreamEvent, Target, Transaction,
    },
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
    let preview = MySqlConnector.preview(&object);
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
