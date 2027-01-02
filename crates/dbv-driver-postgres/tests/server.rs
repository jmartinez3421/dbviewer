//! Pruebas contra un PostgreSQL real, con TLS y un certificado autofirmado.
//!
//! Necesitan un servidor en `localhost:5432` con las extensiones de contrib y el
//! usuario `postgres` con contraseña `postgres`. Se ejecutan con
//! `cargo test -p dbv-driver-postgres -- --ignored`.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use dbv_core::{
    connector::{
        Connector, Credentials, Demand, ExecutionId, KeyKind, ObjectKind, Program, ProgramKind,
        Request, ResultStream, Secret, Session, SessionState, Stage, StreamEvent, Target,
        Transaction,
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
use dbv_driver_postgres::PostgresConnector;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::{sleep, timeout},
};

fn target(tls: &str) -> Target {
    Target {
        host: "localhost".into(),
        port: 5432,
        user: "postgres".into(),
        database: "postgres".into(),
        tunnel: None,
        options: [("tls".to_owned(), tls.to_owned())].into(),
    }
}

fn secret() -> Credentials {
    password("postgres")
}

fn password(password: &str) -> Credentials {
    Credentials {
        password: Secret::new(password),
        ..Credentials::default()
    }
}

async fn open() -> Box<dyn Session> {
    let opened = PostgresConnector.open(&target("disable"), &secret()).await;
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

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn conformance_suite() {
    for tls in ["disable", "prefer", "require"] {
        conformance::run(&harness(target(tls))).await;
    }
}

fn harness(target: Target) -> Harness {
    Harness {
        connector: Box::new(PostgresConnector),
        target,
        credentials: secret(),
        queries: Queries {
            rows: |n| format!("select n, 'fila ' || n as nombre from generate_series(1, {n}) n"),
            slow: "select pg_sleep(60)".into(),
            invalid: "selec 1".into(),
            lose_connection: "select pg_terminate_backend(pg_backend_pid())".into(),
        },
    }
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn it_works_through_an_ssh_tunnel() {
    let server = Sshd::start();
    let target = Target {
        tunnel: Some(server.tunnel()),
        ..target("require")
    };
    let report = PostgresConnector.test(&target, &secret()).await;
    let stages: Vec<_> = report.stages.iter().map(|(stage, _)| *stage).collect();
    assert!(report.is_ok(), "{report:?}");
    assert_eq!(stages[..2], [Stage::Tunnel, Stage::Network]);
    conformance::run(&harness(target)).await;
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn tunnel_failures_name_their_stage() {
    let server = Sshd::start();
    let mut target = Target {
        tunnel: Some(server.tunnel()),
        ..target("disable")
    };
    target.port = 1;
    let report = PostgresConnector.test(&target, &secret()).await;
    assert_eq!(report.stages.last().unwrap().0, Stage::Network);
    drop(server);
    let report = PostgresConnector.test(&target, &secret()).await;
    assert_eq!(report.stages.last().unwrap().0, Stage::Tunnel);
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn connection_failures_name_their_stage() {
    async fn failed_stage(target: Target, secret: Credentials) -> (Stage, DbError) {
        let report = PostgresConnector.test(&target, &secret).await;
        let (stage, result) = report.stages.last().cloned().unwrap();
        let error = result.unwrap_err();
        let opened = PostgresConnector.open(&target, &secret).await;
        assert_eq!(opened.err().unwrap().kind, error.kind);
        assert_eq!(error.kind, ErrorKind::Connect(stage));
        (stage, error)
    }
    let closed_port = Target {
        port: 1,
        ..target("disable")
    };
    let missing = Target {
        database: "no_existe".into(),
        ..target("disable")
    };
    assert_eq!(failed_stage(closed_port, secret()).await.0, Stage::Network);
    // El certificado de pruebas es para `localhost`.
    let other_name = Target {
        host: "127.0.0.1".into(),
        ..target("verify-full")
    };
    assert_eq!(failed_stage(other_name, secret()).await.0, Stage::Tls);
    let wrong = password("mala");
    assert_eq!(
        failed_stage(target("disable"), wrong).await.0,
        Stage::Authentication
    );
    let (stage, error) = failed_stage(missing, secret()).await;
    assert_eq!(
        (stage, error.native_code.as_deref()),
        (Stage::Database, Some("3D000"))
    );
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn the_certificate_is_checked_by_default() {
    let target = Target {
        host: "127.0.0.1".into(),
        options: [].into(),
        ..target("")
    };
    let report = PostgresConnector.test(&target, &secret()).await;
    assert_eq!(report.stages.last().unwrap().0, Stage::Tls);
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn every_type_arrives_exactly() {
    use LogicalType as L;
    let text = |v: &str| Value::Text(v.into());
    let time = |kind, v: &str| Value::Temporal {
        kind,
        text: v.into(),
    };
    let native = |type_name: &str, v: &str| Value::Native {
        type_name: type_name.into(),
        text: v.into(),
    };
    let cases = [
        ("null::int", L::Integer, Value::Null),
        ("true", L::Bool, Value::Bool(true)),
        (
            "(-9223372036854775808)::int8",
            L::Integer,
            Value::Int(i64::MIN),
        ),
        ("0.1::float4", L::Float, Value::Float(0.1)),
        (
            "'-infinity'::float8",
            L::Float,
            Value::Float(f64::NEG_INFINITY),
        ),
        (
            "12345678901234567890.1234567890::numeric",
            L::Decimal,
            Value::Decimal("12345678901234567890.1234567890".into()),
        ),
        ("'NaN'::numeric", L::Decimal, Value::Decimal("NaN".into())),
        ("'ñandú'::varchar", L::Text, text("ñandú")),
        (r"'\x00ff'::bytea", L::Bytes, Value::Bytes(vec![0, 255])),
        (
            "'infinity'::date",
            L::Temporal(TemporalKind::Date),
            time(TemporalKind::Date, "infinity"),
        ),
        (
            "'2026-01-02 03:04:05.678901'::timestamp",
            L::Temporal(TemporalKind::DateTime),
            time(TemporalKind::DateTime, "2026-01-02 03:04:05.678901"),
        ),
        (
            r#"'{"b": 1.0, "a":  2}'::json"#,
            L::Json,
            Value::Json(r#"{"b": 1.0, "a":  2}"#.into()),
        ),
        (
            "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'::uuid",
            L::Unknown,
            native("uuid", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
        ),
        ("array[1, null, 3]", L::List, native("_int4", "{1,NULL,3}")),
        ("int4range(1, 5)", L::Unknown, native("int4range", "[1,5)")),
        ("point(1, 2)", L::Unknown, native("point", "(1,2)")),
        ("row(1, 'x')", L::Unknown, native("record", "(1,x)")),
        // Tipos de extensiones.
        ("'Hola'::citext", L::Text, text("Hola")),
        (
            "'a=>1'::hstore",
            L::Unknown,
            native("hstore", r#""a"=>"1""#),
        ),
    ];
    let mut session = open().await;
    for schema in ["citext", "hstore"] {
        let create = format!("create extension if not exists {schema}");
        run(&mut *session, &create).await.unwrap();
    }
    let list: Vec<_> = cases.iter().map(|(sql, ..)| *sql).collect();
    let output = run(&mut *session, &format!("select {}", list.join(", "))).await;
    let output = output.unwrap();
    for (index, (sql, logical_type, value)) in cases.into_iter().enumerate() {
        assert_eq!(output.columns[index].logical_type, logical_type, "{sql}");
        assert_eq!(output.rows[0][index], value, "{sql}");
    }
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn writes_report_affected_rows_and_notices() {
    let mut session = open().await;
    run(&mut *session, "create temp table t (a int)")
        .await
        .unwrap();
    let insert = "insert into t select generate_series(1, 5)";
    assert_eq!(run(&mut *session, insert).await.unwrap().affected, Some(5));
    let notice = "do $$ begin raise notice 'hola'; end $$";
    assert_eq!(run(&mut *session, notice).await.unwrap().notices, ["hola"]);
    assert!(run(&mut *session, "").await.unwrap().columns.is_empty());
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn transactions_typed_by_hand_are_tracked() {
    let mut session = open().await;
    run(&mut *session, "begin").await.unwrap();
    assert_eq!(session.state(), SessionState::InTransaction);
    let error = run(&mut *session, "select 1/0").await.unwrap_err();
    assert_eq!(error.session, SessionState::FailedTransaction);
    run(&mut *session, "rollback").await.unwrap();
    assert_eq!(session.state(), SessionState::Ready);
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn savepoints_recover_a_failed_transaction() {
    let mut session = open().await;
    let name = r#"con "comillas""#.to_owned();
    session.transaction(Transaction::Begin).await.unwrap();
    session
        .transaction(Transaction::Savepoint(name.clone()))
        .await
        .unwrap();
    run(&mut *session, "select 1/0").await.unwrap_err();
    let state = session.transaction(Transaction::RollbackTo(name)).await;
    assert_eq!(state, Ok(SessionState::InTransaction));
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn errors_are_classified_and_located() {
    let mut session = open().await;
    let text = "select 'ñ', colunma from pg_class";
    let error = run(&mut *session, text).await.unwrap_err();
    assert_eq!(error.position, text.find("colunma"));
    assert_eq!(error.native_code.as_deref(), Some("42703"));

    run(&mut *session, "create temp table u (a int primary key)")
        .await
        .unwrap();
    let insert = "insert into u values (1), (1)";
    let error = run(&mut *session, insert).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Constraint);
    let error = run(&mut *session, "select 1; select 2").await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Syntax);
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn copying_from_or_to_the_client_is_rejected() {
    let mut session = open().await;
    for text in ["copy pg_class to stdout", "/* x */ copy pg_class to stdout"] {
        let error = run(&mut *session, text).await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");
        assert_eq!(error.session, session.state());
        if session.state() == SessionState::Lost {
            session = open().await;
        }
    }
}

/// Mucho más de lo que se podría leer en el plazo de las pruebas.
const HUGE: &str = "select generate_series(1, 2000000000), repeat('x', 100)";

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn dropping_a_huge_result_cancels_it() {
    let mut session = open().await;
    {
        let mut stream = session.execute(request(HUGE)).await.unwrap();
        first_page(&mut *stream).await;
    }
    let start = Instant::now();
    for _ in 0..20 {
        run(&mut *session, "select 1").await.unwrap();
    }
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn dropping_a_result_keeps_the_transaction() {
    let mut session = open().await;
    session.transaction(Transaction::Begin).await.unwrap();
    {
        let rows = "select generate_series(1, 200000)";
        let mut stream = session.execute(request(rows)).await.unwrap();
        first_page(&mut *stream).await;
    }
    run(&mut *session, "select 1").await.unwrap();
    assert_eq!(session.state(), SessionState::InTransaction);
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn unread_rows_stay_on_the_server() {
    let mut session = open().await;
    let pid = run(&mut *session, "select pg_backend_pid()").await.unwrap();
    let Value::Int(pid) = pid.rows[0][0] else {
        panic!("{pid:?}")
    };
    let mut stream = session.execute(request(HUGE)).await.unwrap();
    first_page(&mut *stream).await;
    sleep(Duration::from_secs(1)).await;
    let wait = format!("select wait_event from pg_stat_activity where pid = {pid}");
    let wait = run(&mut *open().await, &wait).await.unwrap();
    assert_eq!(wait.rows[0][0], Value::Text("ClientWrite".into()));
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn slow_rows_are_shown_before_the_page_is_full() {
    let mut session = open().await;
    let rows = "select repeat('x', 20000), pg_sleep(1) from generate_series(1, 20)";
    let mut stream = session.execute(request(rows)).await.unwrap();
    let limit = Duration::from_secs(10);
    timeout(limit, first_page(&mut *stream)).await.unwrap();
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn tables_and_fields_are_listed() {
    let mut session = open().await;
    let setup = "create table if not exists public.dbv_campos \
                 (id int8, nombre varchar(20), notas text[])";
    run(&mut *session, setup).await.unwrap();
    let path = ["public".to_owned()];
    let tables = session.list(&path, None).await.unwrap().objects;
    let table = tables.iter().find(|o| o.name == "dbv_campos").unwrap();
    assert_eq!(table.kind, ObjectKind::Table);

    let path = ["public".to_owned(), "dbv_campos".to_owned()];
    let fields = session.fields(&path).await.unwrap();
    let fields: Vec<_> = fields
        .iter()
        .map(|f| (f.name.as_str(), f.native_type.as_str(), f.logical_type))
        .collect();
    assert_eq!(
        fields,
        [
            ("id", "bigint", LogicalType::Integer),
            ("nombre", "character varying(20)", LogicalType::Text),
            ("notas", "text[]", LogicalType::List),
        ]
    );
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn the_preview_reads_objects_with_awkward_names() {
    let mut session = open().await;
    for text in [
        r#"create schema if not exists "Mis ""Datos""""#,
        r#"drop table if exists "Mis ""Datos"""."select.a""b""#,
        r#"create table "Mis ""Datos"""."select.a""b" as select 7 as id"#,
    ] {
        run(&mut *session, text).await.unwrap();
    }
    let object = [r#"Mis "Datos""#.to_owned(), r#"select.a"b"#.to_owned()];
    let preview = PostgresConnector.preview(&object, ObjectKind::Table);
    let output = run(&mut *session, &preview).await.unwrap();
    assert_eq!(output.rows, [[Value::Int(7)]]);
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn the_definition_creates_the_same_table() {
    let mut session = open().await;
    for text in [
        "drop schema if exists dbv_ddl cascade",
        "create schema dbv_ddl",
        "create type dbv_ddl.estado as enum ('a', 'b')",
        "create table dbv_ddl.clientes (id int primary key)",
        r#"create table dbv_ddl."Pedidos" (
            id bigint generated always as identity,
            cliente int not null references dbv_ddl.clientes on delete cascade,
            estado dbv_ddl.estado default 'a',
            nombre text collate "C",
            total numeric(10, 2) default 0 check (total >= 0),
            doble numeric generated always as (total * 2) stored,
            primary key (id), unique (cliente, nombre))"#,
        r#"create index por_nombre on dbv_ddl."Pedidos" (lower(nombre)) where total > 0"#,
        r#"comment on column dbv_ddl."Pedidos".total is 'Con ''IVA'''"#,
        r#"comment on table dbv_ddl."Pedidos" is 'Pedidos'"#,
    ] {
        run(&mut *session, text).await.unwrap();
    }
    let object = ["dbv_ddl".to_owned(), "Pedidos".to_owned()];
    let keys = session.keys(&object).await.unwrap();
    let keys: Vec<_> = keys
        .iter()
        .map(|key| (key.name.as_str(), key.kind, key.definition.as_str()))
        .collect();
    let foreign = "(cliente) REFERENCES dbv_ddl.clientes(id) ON DELETE CASCADE";
    let index = "btree (lower(nombre)) WHERE (total > (0)::numeric)";
    assert_eq!(
        keys,
        [
            ("Pedidos_pkey", KeyKind::Primary, "(id)"),
            (
                "Pedidos_cliente_nombre_key",
                KeyKind::Unique,
                "(cliente, nombre)"
            ),
            ("Pedidos_cliente_fkey", KeyKind::Foreign, foreign),
            ("por_nombre", KeyKind::Index, index),
        ]
    );
    let definition = session.definition(&object).await.unwrap();
    for part in [
        "identity",
        "collate",
        "stored",
        "CHECK",
        "por_nombre",
        "IVA",
    ] {
        assert!(definition.contains(part), "falta {part}:\n{definition}");
    }
    recreate(&mut *session, &object, "table", &definition).await;
}

/// Borra el objeto, lo crea con su DDL y comprueba que vuelve a ser el mismo.
async fn recreate(session: &mut dyn Session, object: &[String], kind: &str, definition: &str) {
    let drop = format!("drop {kind} \"{}\".\"{}\"", object[0], object[1]);
    run(session, &drop).await.unwrap();
    for statement in definition
        .split(";\n")
        .filter(|text| !text.trim().is_empty())
    {
        run(session, statement).await.unwrap();
    }
    assert_eq!(session.definition(object).await.unwrap(), definition);
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn views_and_partitions_have_a_definition() {
    let mut session = open().await;
    for text in [
        "drop schema if exists dbv_vistas cascade",
        "create schema dbv_vistas",
        "create unlogged table dbv_vistas.suelta ()",
        "create table dbv_vistas.ventas (dia date, n int) partition by range (dia)",
        "create table dbv_vistas.enero partition of dbv_vistas.ventas \
         for values from ('2027-01-01') to ('2027-02-01')",
        "create view dbv_vistas.v as select n from dbv_vistas.ventas",
        "create materialized view dbv_vistas.m as select 1 as uno",
        "create unique index por_uno on dbv_vistas.m (uno)",
    ] {
        run(&mut *session, text).await.unwrap();
    }
    let object = |name: &str| ["dbv_vistas".to_owned(), name.to_owned()];
    for (name, kind) in [
        ("v", "view"),
        ("m", "materialized view"),
        ("enero", "table"),
        ("suelta", "table"),
    ] {
        let definition = session.definition(&object(name)).await.unwrap();
        recreate(&mut *session, &object(name), kind, &definition).await;
    }
    let definition = session.definition(&object("ventas")).await.unwrap();
    assert!(
        definition.contains("partition by RANGE (dia)"),
        "{definition}"
    );
    assert!(session.definition(&object("nada")).await.is_err());
}

/// Red intermedia que se puede cortar.
async fn network() -> (Target, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target {
        host: "127.0.0.1".into(),
        port: listener.local_addr().unwrap().port(),
        ..target("disable")
    };
    let proxy = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut server = TcpStream::connect("localhost:5432").await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
    });
    (target, proxy)
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn a_network_cut_ends_the_query() {
    let (target, proxy) = network().await;
    let mut session = PostgresConnector.open(&target, &secret()).await.unwrap();
    let cut = async {
        sleep(Duration::from_millis(200)).await;
        proxy.abort();
    };
    let (result, ()) = tokio::join!(run(&mut *session, "select pg_sleep(60)"), cut);
    assert_eq!(result.unwrap_err().kind, ErrorKind::ConnectionLost);
    assert_eq!(session.state(), SessionState::Lost);
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn a_network_cut_while_committing_leaves_the_outcome_unknown() {
    let (target, proxy) = network().await;
    let mut session = PostgresConnector.open(&target, &secret()).await.unwrap();
    // La comprobación aplazada hace que confirmar tarde.
    for setup in [
        "create temp table lento (a int)",
        "create function pg_temp.esperar() returns trigger language plpgsql \
         as $$ begin perform pg_sleep(60); return null; end $$",
        "create constraint trigger esperar after insert on lento \
         deferrable initially deferred for each row execute function pg_temp.esperar()",
        "begin",
        "insert into lento values (1)",
    ] {
        run(&mut *session, setup).await.unwrap();
    }
    let cut = async {
        sleep(Duration::from_millis(200)).await;
        proxy.abort();
    };
    let (result, ()) = tokio::join!(session.transaction(Transaction::Commit), cut);
    assert_eq!(result.unwrap_err().kind, ErrorKind::OutcomeUnknown);
}

#[tokio::test]
#[ignore = "necesita un servidor PostgreSQL"]
async fn a_late_failure_is_not_taken_for_a_commit() {
    let mut session = open().await;
    session.transaction(Transaction::Begin).await.unwrap();
    {
        // Falla en la última fila, cuando ya nadie está leyendo.
        let text = "select 1 / (200000 - n) from generate_series(1, 200000) n";
        let mut stream = session.execute(request(text)).await.unwrap();
        first_page(&mut *stream).await;
    }
    let error = session.transaction(Transaction::Commit).await.unwrap_err();
    assert_eq!(error.session, SessionState::FailedTransaction);
    let state = session.transaction(Transaction::Rollback).await;
    assert_eq!(state, Ok(SessionState::Ready));
}

async fn one(session: &mut dyn Session, text: &str) -> Output {
    let output = run(session, text).await;
    output.unwrap_or_else(|error| panic!("{text}: {error}"))
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn rows_are_changed_from_a_result() {
    let mut session = open().await;
    let s = &mut *session;
    let sql = PostgresConnector.change_sql().unwrap();
    for text in [
        "create extension if not exists citext",
        "create schema if not exists dbv_editar",
        "drop table if exists dbv_editar.\"Mi 'tabla'\" cascade",
        "create table dbv_editar.\"Mi 'tabla'\" (
            id uuid primary key, n int8, d numeric(10, 2), f real, g float8, b bool, t text,
            c char(5), y bytea, j json, jb jsonb, a int[], ts timestamptz, i interval,
            x citext, r int4range, p point, calc int generated always as (1) stored)",
    ] {
        one(s, text).await;
    }
    one(
        s,
        r#"insert into dbv_editar."Mi 'tabla'" values ('6f1c1f5e-1c2f-4a58-9d3b-0c6a5b1f0a11', 5,
            1.50, 0.1, 1e300, true, E'it''s \\ \n ñ', 'ab', '\x00ff', '{"a":  1}', '{"b": 1}',
            '{1,2}', '2026-01-02 03:04:05.678+00', '1 day 02:00', 'Hola', '[1,5)', '(1,2)')"#,
    )
    .await;
    let select = r#"select * from dbv_editar."Mi 'tabla'""#;
    let output = one(s, select).await;
    let origin = output.columns[0].origin.clone().unwrap();
    let table = s.table(&origin.table).await.unwrap();
    assert_eq!(table.path, ["dbv_editar", "Mi 'tabla'"]);
    assert_eq!(table.keys, [[0]]);
    assert!(!table.columns[17].writable && table.columns[1].writable);
    let ids = output
        .columns
        .iter()
        .map(|c| &c.origin.as_ref().unwrap().column);
    assert!(ids.eq(table.columns.iter().map(|column| &column.id)));

    // Cada valor leído se vuelve a encontrar.
    let before: Vec<_> = output.rows[0].iter().cloned().enumerate().collect();
    let key = vec![before[0].clone()];
    let after = [
        (1, NewValue::Text("-7".into())),
        (6, NewValue::Text(r"a\'b".into())),
        (8, NewValue::Text("0x01".into())),
        (11, NewValue::Text("{3}".into())),
        (12, NewValue::Null),
        (9, NewValue::Default),
    ];
    let update = Change::Update {
        key: key.clone(),
        before: before.clone(),
        after: after.into(),
    };
    let update = statement(sql, &table, &update).unwrap();
    assert_eq!(one(s, &update).await.affected, Some(1), "{update}");
    assert_eq!(one(s, &update).await.affected, Some(0), "ya cambió");
    let output = one(s, select).await;
    let row = &output.rows[0];
    assert_eq!(row[1], Value::Int(-7));
    assert_eq!(row[6], Value::Text(r"a\'b".into()));
    assert_eq!(row[8], Value::Bytes(vec![1]));
    assert_eq!((&row[9], &row[12]), (&Value::Null, &Value::Null));

    let before = row.iter().cloned().enumerate().collect();
    let delete = statement(sql, &table, &Change::Delete { key, before }).unwrap();
    assert_eq!(one(s, &delete).await.affected, Some(1), "{delete}");
    let id = NewValue::Text("6f1c1f5e-1c2f-4a58-9d3b-0c6a5b1f0a12".into());
    let insert = Change::Insert {
        values: vec![(0, id)],
    };
    let insert = statement(sql, &table, &insert).unwrap();
    assert_eq!(one(s, &insert).await.affected, Some(1));
    one(s, "drop schema dbv_editar cascade").await;
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn only_tables_with_a_safe_key_can_be_edited() {
    let mut session = open().await;
    let s = &mut *session;
    for text in [
        "create temp table claves (a int, b int not null, c int not null, d int not null)",
        "create unique index on claves (a)",
        "create unique index on claves (b) where b > 0",
        "create unique index on claves ((c + 1))",
        "create unique index on claves (d, c) include (a)",
        "create temp view vista as select * from claves",
    ] {
        one(s, text).await;
    }
    let output = one(s, "select d, a + 1 from claves").await;
    assert!(output.columns[1].origin.is_none());
    let origin = output.columns[0].origin.clone().unwrap();
    assert_eq!(s.table(&origin.table).await.unwrap().keys, [[3, 2]]);
    let output = one(s, "select * from vista").await;
    let origin = output.columns[0].origin.clone().unwrap();
    let error = s.table(&origin.table).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    let error = s.table(&["1".to_owned()]).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn rows_from_elsewhere_keep_their_number() {
    let mut session = open().await;
    let session = session.as_mut();
    one(session, "drop table if exists \"Llegan\"").await;
    let create = "create table \"Llegan\" (id int generated always as identity primary key, \
                  doble int generated always as (1 + 1) stored, a jsonb)";
    one(session, create).await;
    let path = ["public", "Llegan"].map(str::to_owned);
    let table = session.table(&path).await.unwrap();
    assert_eq!(table.path, path);
    let loadable: Vec<_> = table.columns.iter().map(|c| c.loadable()).collect();
    assert_eq!(loadable, [true, false, true]);
    let sql = PostgresConnector.change_sql().unwrap();
    let insert = Insert::new(sql, &path, ["id", "a"], table.columns[0].numbered);
    let rows = ["(7, '{}')", "(9, null)"].map(str::to_owned);
    let savepoint = Transaction::Savepoint("s".into());
    session.transaction(Transaction::Begin).await.unwrap();
    session.transaction(savepoint).await.unwrap();
    assert_eq!(
        one(session, &insert.statement(&rows)).await.affected,
        Some(2)
    );
    let release = Transaction::Release("s".into());
    session.transaction(release).await.unwrap();
    session.transaction(Transaction::Commit).await.unwrap();
    let missing = ["public", "no existe"].map(str::to_owned);
    assert!(session.table(&missing).await.is_err());
    one(session, "drop table \"Llegan\"").await;
}

fn described(programs: &[Program]) -> Vec<(&str, ProgramKind, &str, bool)> {
    programs
        .iter()
        .map(|p| (p.name.as_str(), p.kind, p.detail.as_str(), p.enabled))
        .collect()
}

#[tokio::test]
#[ignore = "necesita PostgreSQL"]
async fn routines_and_triggers_are_read_and_recreated() {
    let mut session = open().await;
    let s = &mut *session;
    for text in [
        "drop schema if exists dbv_programas cascade",
        "create schema dbv_programas",
        r#"create table dbv_programas."Pedidos" (id int primary key references dbv_programas."Pedidos", n int)"#,
        r#"create view dbv_programas.v as select * from dbv_programas."Pedidos""#,
        "create function dbv_programas.total(a int) returns int language sql as 'select a'",
        "create function dbv_programas.total(a text, out b int) language sql as 'select 1'",
        "create function dbv_programas.tocar() returns trigger language plpgsql as \
         $$ begin return new; end; $$",
        "create procedure dbv_programas.cerrar(dia date) language sql as 'select 1'",
        "create aggregate dbv_programas.suma(int) (sfunc = int4pl, stype = int)",
        r#"create trigger "Antes" before insert or update of n on dbv_programas."Pedidos"
           for each row when (new.n > 0) execute function dbv_programas.tocar()"#,
        r#"create trigger despues after delete on dbv_programas."Pedidos"
           execute function dbv_programas.tocar()"#,
        r#"alter table dbv_programas."Pedidos" disable trigger despues"#,
        "create trigger en_vista instead of update on dbv_programas.v
           for each row execute function dbv_programas.tocar()",
    ] {
        run(s, text).await.unwrap();
    }
    let schema = ["dbv_programas".to_owned()];
    let routines = s.routines(&schema).await.unwrap();
    let (function, procedure) = (ProgramKind::Function, ProgramKind::Procedure);
    assert_eq!(
        described(&routines),
        [
            ("cerrar(IN dia date)", procedure, "", true),
            ("suma(integer)", function, "integer", true),
            ("tocar()", function, "trigger", true),
            ("total(a integer)", function, "integer", true),
            ("total(a text, OUT b integer)", function, "integer", true),
        ]
    );
    let table = ["dbv_programas".to_owned(), "Pedidos".to_owned()];
    let triggers = s.triggers(&table).await.unwrap();
    let trigger = ProgramKind::Trigger;
    let before = "before insert or update execute dbv_programas.tocar";
    let after = "after delete execute dbv_programas.tocar";
    assert_eq!(
        described(&triggers),
        [
            ("Antes", trigger, before, true),
            ("despues", trigger, after, false)
        ]
    );
    let view = ["dbv_programas".to_owned(), "v".to_owned()];
    let on_view = s.triggers(&view).await.unwrap();
    assert!(on_view[0].detail.starts_with("instead of update"));

    // El texto vuelve a crear lo mismo.
    for routine in routines.iter().filter(|r| !r.name.starts_with("suma")) {
        let path = [schema[0].clone(), routine.name.clone()];
        let source = s.source(routine.kind, &path).await.unwrap();
        let text = source.strip_suffix(";\n").unwrap();
        run(s, text).await.unwrap();
        assert_eq!(s.source(routine.kind, &path).await.unwrap(), source);
    }
    for name in ["Antes", "despues"] {
        let path = [table.as_slice(), &[name.to_owned()]].concat();
        let source = s.source(trigger, &path).await.unwrap();
        let drop = format!(r#"drop trigger "{name}" on dbv_programas."Pedidos""#);
        run(s, &drop).await.unwrap();
        for statement in source.split(";\n").filter(|text| !text.trim().is_empty()) {
            run(s, statement).await.unwrap();
        }
        assert_eq!(s.source(trigger, &path).await.unwrap(), source);
    }
    let aggregate = [schema[0].clone(), "suma(integer)".to_owned()];
    let error = s.source(function, &aggregate).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    let missing = [schema[0].clone(), "nada()".to_owned()];
    assert!(s.source(function, &missing).await.is_err());
}

#[test]
fn only_the_engine_schemas_are_internal() {
    let internal = |name: &str| PostgresConnector.is_internal(&[name.to_owned()]);
    assert!(internal("pg_catalog") && internal("information_schema"));
    assert!(!internal("public"));
}
