//! Pruebas contra un MongoDB 8 real.
//!
//! Necesitan dos servidores en esta máquina, los dos con `enableTestCommands=1`: en el puerto
//! 27017, un conjunto de réplicas de un solo miembro y sin usuarios; en el 27018, uno suelto
//! con el usuario `root` y la contraseña `root`. Se ejecutan con
//! `cargo test -p dbv-driver-mongodb -- --ignored`.

use std::{
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use dbv_core::{
    connector::{
        Connector, Credentials, Demand, ExecutionId, KeyKind, ObjectKind, Request, Secret, Session,
        SessionState, Stage, StreamEvent, Target, Transaction,
    },
    error::{DbError, ErrorKind},
    value::{Column, LogicalType, TemporalKind, Value},
};
use dbv_driver_mock::{
    conformance::{self, Harness, Queries},
    sshd::Sshd,
};
use dbv_driver_mongodb::MongoConnector;
use rustls::{
    ServerConfig,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::sleep,
};
use tokio_rustls::TlsAcceptor;

fn target(port: u16, database: &str, options: &[(&str, &str)]) -> Target {
    let all = [("tls", "disable")].iter().chain(options);
    Target {
        host: "127.0.0.1".into(),
        port,
        user: if port == 27018 { "root" } else { "" }.into(),
        database: database.into(),
        tunnel: None,
        options: all
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    }
}

fn password(password: &str) -> Credentials {
    Credentials {
        password: Secret::new(password),
        ..Credentials::default()
    }
}

/// Cada prueba usa su base de datos, que empieza vacía.
async fn open(database: &str) -> Box<dyn Session> {
    let target = target(27017, database, &[]);
    let opened = MongoConnector.open(&target, &Credentials::default()).await;
    let mut session =
        opened.unwrap_or_else(|error| panic!("no se pudo abrir el servidor de pruebas: {error}"));
    run(&mut *session, "db.dropDatabase()").await.unwrap();
    session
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

impl Output {
    fn names(&self) -> Vec<&str> {
        self.columns
            .iter()
            .map(|column| column.name.as_str())
            .collect()
    }
}

async fn run(session: &mut dyn Session, text: &str) -> Result<Output, DbError> {
    let mut stream = session.execute(request(text)).await?;
    let mut output = Output::default();
    loop {
        match stream.next(Demand::default()).await? {
            StreamEvent::SetStart { columns } => output.columns = columns.to_vec(),
            StreamEvent::Page(page) => {
                for row in 0..page.rows() {
                    let cells = (0..page.columns()).map(|c| page.get(row, c).unwrap().into());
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

async fn one(session: &mut dyn Session, text: &str) -> Output {
    let output = run(session, text).await;
    output.unwrap_or_else(|error| panic!("{text}: {error}"))
}

fn text(text: &str) -> Value {
    Value::Text(text.into())
}

/// Prepara lo que usa [`harness`]: un documento en el que entretenerse y una orden que corta
/// la conexión.
async fn prepare(target: &Target, secret: &Credentials) {
    let mut session = MongoConnector.open(target, secret).await.unwrap();
    for text in [
        "db.uno.replaceOne({ _id: 1 }, {}, { upsert: true })",
        "db.adminCommand({ configureFailPoint: 'failCommand', mode: 'alwaysOn', \
         data: { failCommands: ['whatsmyuri'], closeConnection: true } })",
    ] {
        one(&mut *session, text).await;
    }
}

fn harness(target: Target, credentials: Credentials) -> Harness {
    Harness {
        connector: Box::new(MongoConnector),
        target,
        credentials,
        queries: Queries {
            rows: |n| {
                format!(
                    "db.aggregate([{{ $documents: {{ $map: {{ input: {{ $range: [0, {n}] }}, \
                     in: {{ n: '$$this' }} }} }} }}])"
                )
            },
            slow: "db.uno.find({ $where: 'sleep(60000) || true' })".into(),
            // Lo que no entiende el conector no llega al servidor ni estropea la transacción.
            invalid: "db.uno.aggregate([{ $nada: 1 }])".into(),
            lose_connection: "db.runCommand({ whatsmyuri: 1 })".into(),
        },
    }
}

async fn conforms(target: Target, credentials: Credentials) {
    prepare(&target, &credentials).await;
    conformance::run(&harness(target, credentials)).await;
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn conformance_suite_on_a_replica_set() {
    conforms(target(27017, "dbv_suite", &[]), Credentials::default()).await;
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn conformance_suite_on_a_single_server() {
    conforms(target(27018, "dbv_suite", &[]), password("root")).await;
}

/// Buscando el servidor principal, como con Atlas.
#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn conformance_suite_finding_the_primary() {
    let target = target(27017, "dbv_suite_rs", &[("replica_set", "rs0")]);
    conforms(target, Credentials::default()).await;
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn it_works_through_an_ssh_tunnel_and_tls() {
    let (secure, authority) = encrypted(27018).await;
    let server = Sshd::start();
    let authority = authority.path().to_str().unwrap();
    let options = [("tls", "verify-full"), ("tls_ca", authority)];
    let target = Target {
        tunnel: Some(server.tunnel()),
        host: "localhost".into(),
        user: "root".into(),
        ..target(secure, "dbv_suite_ssh", &options)
    };
    let report = MongoConnector.test(&target, &password("root")).await;
    let stages: Vec<_> = report.stages.iter().map(|(stage, _)| *stage).collect();
    assert!(report.is_ok(), "{report:?}");
    assert_eq!(
        stages,
        [
            Stage::Tunnel,
            Stage::Network,
            Stage::Tls,
            Stage::Authentication,
            Stage::Database
        ]
    );
    conforms(target, password("root")).await;
}

/// Un puerto que cifra y lleva a un servidor de pruebas, con su autoridad.
async fn encrypted(port: u16) -> (u16, tempfile::NamedTempFile) {
    let made = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let mut authority = tempfile::NamedTempFile::new().unwrap();
    authority.write_all(made.cert.pem().as_bytes()).unwrap();
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()));
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![made.cert.der().clone()], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let secure = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut client) = acceptor.accept(client).await else {
                    return;
                };
                let mut server = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            });
        }
    });
    (secure, authority)
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn connection_failures_name_their_stage() {
    async fn failed_stage(target: Target, secret: Credentials) -> Stage {
        let report = MongoConnector.test(&target, &secret).await;
        let (stage, result) = report.stages.last().cloned().unwrap();
        assert_eq!(result.unwrap_err().kind, ErrorKind::Connect(stage));
        let opened = MongoConnector.open(&target, &secret).await;
        assert_eq!(opened.err().unwrap().kind, ErrorKind::Connect(stage));
        stage
    }
    let none = Credentials::default;
    assert_eq!(
        failed_stage(target(1, "", &[]), none()).await,
        Stage::Network
    );
    // El certificado de pruebas es autofirmado.
    let (secure, _authority) = encrypted(27018).await;
    for options in [
        &[("tls", "verify-full")][..],
        &[("tls", "verify-full"), ("replica_set", "x")],
    ] {
        let by_default = target(secure, "", options);
        assert_eq!(failed_stage(by_default, none()).await, Stage::Tls);
    }
    let known = target(27018, "", &[]);
    assert_eq!(
        failed_stage(known.clone(), password("mala")).await,
        Stage::Authentication
    );
    let nobody = Target {
        user: String::new(),
        ..known.clone()
    };
    assert_eq!(failed_stage(nobody, none()).await, Stage::Authentication);
    let elsewhere = target(27018, "", &[("auth_source", "otra")]);
    assert_eq!(
        failed_stage(elsewhere, password("root")).await,
        Stage::Authentication
    );
    let server = Sshd::start();
    let tunnelled = Target {
        tunnel: Some(server.tunnel()),
        ..target(1, "", &[])
    };
    assert_eq!(
        failed_stage(tunnelled.clone(), none()).await,
        Stage::Network
    );
    drop(server);
    assert_eq!(failed_stage(tunnelled, none()).await, Stage::Tunnel);
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn every_type_arrives_exactly() {
    use LogicalType as L;
    let native = |type_name: &str, text: &str| Value::Native {
        type_name: type_name.into(),
        text: text.into(),
    };
    let date = Value::Temporal {
        kind: TemporalKind::DateTimeZoned,
        text: "2026-01-02T03:04:05.678Z".into(),
    };
    let cases = [
        ("null", "null", L::Unknown, Value::Null),
        ("true", "bool", L::Bool, Value::Bool(true)),
        ("-5", "int", L::Integer, Value::Int(-5)),
        (
            "Long('9223372036854775807')",
            "long",
            L::Integer,
            Value::Int(i64::MAX),
        ),
        ("0.1", "double", L::Float, Value::Float(0.1)),
        (
            "Decimal128('1234567890123456789.10')",
            "decimal",
            L::Decimal,
            Value::Decimal("1234567890123456789.10".into()),
        ),
        ("'ñandú 🦤'", "string", L::Text, text("ñandú 🦤")),
        (
            "ISODate('2026-01-02T03:04:05.678Z')",
            "date",
            L::Temporal(TemporalKind::DateTimeZoned),
            date,
        ),
        (
            "ObjectId('65a1b2c3d4e5f60718293a4b')",
            "objectId",
            L::Unknown,
            native("objectId", "65a1b2c3d4e5f60718293a4b"),
        ),
        (
            "UUID('00112233-4455-6677-8899-aabbccddeeff')",
            "binData",
            L::Bytes,
            native("uuid", "00112233-4455-6677-8899-aabbccddeeff"),
        ),
        (
            "/a\\/b/mi",
            "regex",
            L::Unknown,
            native("regex", "/a\\/b/im"),
        ),
        (
            "Timestamp(5, 6)",
            "timestamp",
            L::Unknown,
            native("timestamp", "Timestamp(5, 6)"),
        ),
        (
            "MinKey()",
            "minKey",
            L::Unknown,
            native("minKey", "MinKey()"),
        ),
        (
            "[1, { a: 'x' }]",
            "array",
            L::List,
            Value::List(vec![
                Value::Int(1),
                Value::Document(vec![("a".into(), text("x"))]),
            ]),
        ),
        (
            "{ b: 1, a: { c: null } }",
            "object",
            L::Document,
            Value::Document(vec![
                ("b".into(), Value::Int(1)),
                ("a".into(), Value::Document(vec![("c".into(), Value::Null)])),
            ]),
        ),
    ];
    let mut session = open("dbv_tipos").await;
    let fields: Vec<_> = cases
        .iter()
        .enumerate()
        .map(|(i, case)| format!("c{i}: {}", case.0))
        .collect();
    let insert = format!("db.t.insertOne({{ _id: 1, {} }})", fields.join(", "));
    assert_eq!(one(&mut *session, &insert).await.affected, Some(1));
    let output = one(&mut *session, "db.t.find({})").await;
    for (index, (written, native_type, logical_type, value)) in cases.into_iter().enumerate() {
        let column = &output.columns[index + 1];
        assert_eq!(column.native_type, native_type, "{written}");
        assert_eq!(column.logical_type, logical_type, "{written}");
        assert_eq!(output.rows[0][index + 1], value, "{written}");
    }
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn columns_join_the_fields_of_every_document() {
    let mut session = open("dbv_columnas").await;
    let s = &mut *session;
    one(
        s,
        "db.t.insertMany([{ _id: 1, a: 1 }, { _id: 2, b: null, a: 'x' }])",
    )
    .await;
    let output = one(s, "db.t.find({}).sort({ _id: 1 })").await;
    // La última, para los campos que se quieran añadir.
    assert_eq!(output.names(), ["_id", "a", "b", "(otros campos)"]);
    assert_eq!(output.columns[1].native_type, "int | string");
    assert_eq!(
        output.rows,
        [
            [Value::Int(1), Value::Int(1), Value::Missing, Value::Missing],
            [Value::Int(2), text("x"), Value::Null, Value::Missing],
        ]
    );
    // Solo lo que se ve como está guardado se puede cambiar.
    let places = |output: &Output| {
        let origins = output.columns.iter().map(|column| column.origin.clone());
        let names = origins.map(|origin| origin.map(|origin| origin.column));
        names.collect::<Vec<_>>()
    };
    let whole = places(&output);
    assert_eq!(whole[3].as_deref(), Some("(otros campos)"));
    let origin = output.columns[1].origin.as_ref().unwrap();
    assert_eq!(origin.table, ["dbv_columnas", "t"]);
    let chosen = one(s, "db.t.find({}, { a: 1 })").await;
    assert_eq!(places(&chosen), [Some("_id".into()), Some("a".into())]);
    for computed in [
        "db.t.find({}, { a: { $add: ['$a', 1] } }).limit(1)",
        "db.t.aggregate([{ $match: {} }])",
    ] {
        let output = one(s, computed).await;
        assert!(places(&output).iter().all(Option::is_none), "{computed}");
    }
    // Lo que aparece en otra tanda no se pierde.
    let output = one(s, "db.t.find({}).sort({ _id: 1 }).batchSize(1)").await;
    assert_eq!(output.names(), ["_id", "a", "(otros campos)"]);
    assert_eq!(output.rows[0][2], Value::Missing);
    assert_eq!(
        output.rows[1][2],
        Value::Document(vec![("b".into(), Value::Null)])
    );
    assert_eq!(
        one(s, "db.nada.find({})").await.names(),
        ["_id", "(otros campos)"]
    );
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn the_usual_orders_work() {
    let mut session = open("dbv_ordenes").await;
    let s = &mut *session;
    for (order, affected) in [
        ("db.createCollection('t')", None),
        (
            "db.t.insertMany([{ _id: 1, n: 1 }, { _id: 2, n: 2 }, { _id: 3, n: 3 }])",
            Some(3),
        ),
        (
            "db.t.updateMany({ n: { $gte: 2 } }, { $set: { x: true } })",
            Some(2),
        ),
        (
            "db.t.updateOne({ _id: 9 }, { $inc: { n: 9 } }, { upsert: true })",
            Some(1),
        ),
        ("db.t.replaceOne({ _id: 3 }, { n: 30 })", Some(1)),
        ("db.t.deleteOne({ n: 9 })", Some(1)),
        ("db.t.createIndex({ n: 1 }, { unique: true })", None),
        (
            "db.createView('v', 't', [{ $match: { n: { $gt: 1 } } }])",
            None,
        ),
    ] {
        assert_eq!(one(s, order).await.affected, affected, "{order}");
    }
    for (order, names, rows) in [
        (
            "db.t.countDocuments({ n: { $gt: 1 } })",
            vec!["n"],
            vec![vec![Value::Int(2)]],
        ),
        (
            "db.t.estimatedDocumentCount()",
            vec!["n"],
            vec![vec![Value::Int(3)]],
        ),
        (
            "db.t.distinct('n', { x: true })",
            vec!["valor"],
            vec![vec![Value::Int(2)]],
        ),
        (
            "db.t.findOne({ _id: 1 }, { n: 1, _id: 0 })",
            vec!["n"],
            vec![vec![Value::Int(1)]],
        ),
        (
            "db.t.findOneAndUpdate({ _id: 1 }, { $set: { n: 5 } }, { returnDocument: 'after' })",
            vec!["_id", "n"],
            vec![vec![Value::Int(1), Value::Int(5)]],
        ),
        ("db.t.findOneAndDelete({ _id: 77 })", vec!["_id"], vec![]),
        (
            "db.v.aggregate([{ $group: { _id: null, total: { $sum: '$n' } } }])",
            vec!["_id", "total"],
            vec![vec![Value::Null, Value::Int(37)]],
        ),
        ("db.getCollectionNames()", vec!["name", "type"], vec![]),
        ("db.version()", vec!["version"], vec![]),
        ("db.runCommand({ ping: 1 })", vec![], vec![vec![]]),
    ] {
        let output = one(s, order).await;
        if !names.is_empty() {
            assert_eq!(output.names(), names, "{order}");
        }
        if !rows.is_empty() {
            assert_eq!(output.rows, rows, "{order}");
        }
    }
    let plan = one(s, "explain db.t.find({ n: 2 })").await;
    let Value::Text(shown) = &plan.rows[0][0] else {
        panic!("no es un texto");
    };
    assert!(
        shown.contains("IXSCAN") && shown.contains("\n  queryPlanner: {"),
        "{shown}"
    );
    one(s, "db.t.renameCollection('t2')").await;
    assert_eq!(
        one(s, "db.t2.countDocuments()").await.rows,
        [[Value::Int(3)]]
    );

    let output = one(s, "use dbv_ordenes_2").await;
    assert!(output.notices[0].contains("dbv_ordenes_2"));
    assert_eq!(
        one(s, "db.t2.countDocuments()").await.rows,
        [[Value::Int(0)]]
    );
    let other = "db.getSiblingDB('dbv_ordenes').t2.countDocuments()";
    assert_eq!(one(s, other).await.rows, [[Value::Int(3)]]);
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn errors_are_classified_and_located() {
    let mut session = open("dbv_errores").await;
    let s = &mut *session;
    let text = "db.t.find({ 'ñ': 1 }).ordena({})";
    let error = run(s, text).await.unwrap_err();
    assert_eq!(
        (error.kind, error.position),
        (ErrorKind::Syntax, text.find("ordena"))
    );
    let error = run(s, "db.t.aggregate([{ $nada: 1 }])").await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Syntax);
    assert_eq!(error.native_code.as_deref(), Some("40324"));
    let error = run(s, "db.t.insertMany([{ _id: 1 }, { _id: 1 }])")
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Constraint);
    assert!(error.message.contains("se guardaron 1"), "{error}");
    assert_eq!(s.state(), SessionState::Ready);
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn transactions_group_changes() {
    let mut session = open("dbv_transacciones").await;
    let s = &mut *session;
    one(s, "db.createCollection('t')").await;
    s.transaction(Transaction::Begin).await.unwrap();
    one(s, "db.t.insertOne({ _id: 1 })").await;
    // Lo que no llega al servidor no la estropea, ni mirar el árbol.
    run(s, "db.t.find({").await.unwrap_err();
    s.list(&["dbv_transacciones".to_owned()], None)
        .await
        .unwrap();
    assert_eq!(s.state(), SessionState::InTransaction);
    let outside = open_again("dbv_transacciones").await;
    assert_eq!(outside, 0);
    s.transaction(Transaction::Commit).await.unwrap();
    assert_eq!(open_again("dbv_transacciones").await, 1);

    s.transaction(Transaction::Begin).await.unwrap();
    one(s, "db.t.insertOne({ _id: 2 })").await;
    let error = run(s, "db.t.insertOne({ _id: 1 })").await.unwrap_err();
    assert_eq!(error.session, SessionState::FailedTransaction);
    s.transaction(Transaction::Commit).await.unwrap_err();
    s.transaction(Transaction::Rollback).await.unwrap();
    assert_eq!(
        one(s, "db.t.countDocuments()").await.rows,
        [[Value::Int(1)]]
    );
}

async fn open_again(database: &str) -> usize {
    let target = target(27017, database, &[]);
    let opened = MongoConnector.open(&target, &Credentials::default()).await;
    one(&mut *opened.unwrap(), "db.t.find({})").await.rows.len()
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn a_single_server_has_no_transactions() {
    let target = target(27018, "dbv_suelto", &[]);
    let mut session = MongoConnector
        .open(&target, &password("root"))
        .await
        .unwrap();
    assert!(session.capabilities().transactions.is_none());
    let error = session.transaction(Transaction::Begin).await.unwrap_err();
    assert_eq!(
        (error.kind, error.session),
        (ErrorKind::Unsupported, SessionState::Ready)
    );
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn dropping_a_huge_result_leaves_the_session_usable() {
    let mut session = open("dbv_grande").await;
    let huge = "db.aggregate([{ $documents: [{ l: { $range: [0, 100000] } }] }, \
                { $unwind: '$l' }, { $addFields: { t: { $concat: ['x', { $toString: '$l' }] } } }])";
    session.transaction(Transaction::Begin).await.unwrap();
    session.transaction(Transaction::Rollback).await.unwrap();
    for _ in 0..10 {
        let mut stream = session.execute(request(huge)).await.unwrap();
        while !matches!(
            stream.next(Demand::default()).await.unwrap(),
            StreamEvent::Page(_)
        ) {}
    }
    // Abandonada mientras el servidor trabaja, se detiene.
    one(&mut *session, "db.uno.insertOne({})").await;
    let slow = "db.uno.find({ $where: 'sleep(60000) || true' })";
    let start = Instant::now();
    {
        let mut stream = session.execute(request(slow)).await.unwrap();
        let next = stream.next(Demand::default());
        tokio::time::timeout(Duration::from_millis(100), next)
            .await
            .unwrap_err();
    }
    one(&mut *session, "db.uno.find({})").await;
    assert!(start.elapsed() < Duration::from_secs(5));
}

/// Una orden puede acabar justo antes de que llegue su cancelación.
#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn a_cancellation_that_arrives_late_hits_nothing_else() {
    let mut session = open("dbv_tarde").await;
    one(&mut *session, "db.uno.insertOne({ _id: 7 })").await;
    for round in 0..40 {
        let canceller = session.canceller();
        let request = request("db.uno.find({ $where: 'sleep(8) || true' })");
        let id = request.execution;
        let cancel = async {
            sleep(Duration::from_micros(round * 400)).await;
            canceller.cancel(id).await.unwrap();
        };
        let running = async {
            let mut stream = session.execute(request).await.unwrap();
            loop {
                match stream.next(Demand::default()).await {
                    Ok(StreamEvent::Finished(_)) => break,
                    Err(error) => {
                        assert_eq!(error.kind, ErrorKind::Cancelled, "{error}");
                        break;
                    }
                    Ok(_) => {}
                }
            }
        };
        tokio::join!(cancel, running);
        let next = run(&mut *session, "db.uno.find({})").await;
        assert_eq!(next.unwrap().rows[0][0], Value::Int(7), "ronda {round}");
    }
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn the_explorer_shows_what_there_is() {
    let mut session = open("dbv_listado").await;
    let s = &mut *session;
    for text in [
        "db.ventas.insertMany([{ c: { ciudad: 'x' } }, { c: { ciudad: 'y' }, l: [{ p: 1 }] }])",
        "db.ventas.createIndex({ 'c.ciudad': 1, l: -1 }, { name: 'por_ciudad', sparse: true })",
        "db.ventas.createIndex({ l: 1 }, { unique: true })",
        "db.getCollection('stats').insertOne({ _id: 1 })",
        "db.createView('vista', 'ventas', [])",
    ] {
        one(s, text).await;
    }
    let root = s.list(&[], None).await.unwrap().objects;
    assert!(
        root.iter()
            .any(|o| o.name == "dbv_listado" && o.kind == ObjectKind::Catalog)
    );
    let inside = s
        .list(&["dbv_listado".to_owned()], None)
        .await
        .unwrap()
        .objects;
    let inside: Vec<_> = inside.iter().map(|o| (o.name.as_str(), o.kind)).collect();
    assert_eq!(
        inside,
        [
            ("stats", ObjectKind::Collection),
            ("ventas", ObjectKind::Collection),
            ("vista", ObjectKind::View),
        ]
    );
    let object = |name: &str| ["dbv_listado".to_owned(), name.to_owned()];
    for name in ["ventas", "vista"] {
        let fields = s.fields(&object(name)).await.unwrap();
        assert!(fields.iter().all(|field| field.inferred));
        let mut fields: Vec<_> = fields.iter().map(|field| field.name.as_str()).collect();
        fields.sort_unstable();
        assert_eq!(fields, ["_id", "c", "c.ciudad", "l", "l.p"]);
    }
    let keys = s.keys(&object("ventas")).await.unwrap();
    let keys: Vec<_> = keys
        .iter()
        .map(|key| (key.name.as_str(), key.kind, key.definition.as_str()))
        .collect();
    assert_eq!(
        keys,
        [
            ("_id_", KeyKind::Primary, "{ _id: 1 }"),
            ("l_1", KeyKind::Unique, "{ l: 1 } unique"),
            (
                "por_ciudad",
                KeyKind::Index,
                "{ \"c.ciudad\": 1, l: -1 } sparse"
            ),
        ]
    );
    assert!(s.keys(&object("vista")).await.unwrap().is_empty());
    assert!(s.keys(&object("nada")).await.unwrap().is_empty());

    let preview = MongoConnector.preview(&object("stats"), ObjectKind::View);
    assert_eq!(one(s, &preview).await.rows[0][0], Value::Int(1));

    // Lo que crea una colección sirve para crearla de nuevo.
    let definition = s.definition(&object("ventas")).await.unwrap();
    let again = definition.replace("use dbv_listado", "use dbv_listado_2");
    assert_ne!(again, definition);
    one(s, "db.getSiblingDB('dbv_listado_2').dropDatabase()").await;
    for range in dbv_mql::split::statements(&again) {
        one(s, &again[range]).await;
    }
    let copy = ["dbv_listado_2".to_owned(), "ventas".to_owned()];
    assert_eq!(s.definition(&copy).await.unwrap(), again);
    assert!(s.definition(&object("nada")).await.is_err());
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn a_network_cut_ends_the_query() {
    let (target, proxy) = network().await;
    let opened = MongoConnector.open(&target, &Credentials::default()).await;
    let mut session = opened.unwrap();
    one(&mut *session, "db.uno.insertOne({})").await;
    let cut = async {
        sleep(Duration::from_millis(200)).await;
        proxy.abort();
    };
    let slow = "db.uno.find({ $where: 'sleep(60000) || true' })";
    let (result, ()) = tokio::join!(run(&mut *session, slow), cut);
    assert_eq!(result.unwrap_err().kind, ErrorKind::ConnectionLost);
    assert_eq!(session.state(), SessionState::Lost);
    let commit = session.transaction(Transaction::Commit).await;
    assert_eq!(commit.unwrap_err().kind, ErrorKind::ConnectionLost);
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn a_network_cut_while_committing_leaves_the_outcome_unknown() {
    let (target, proxy) = network().await;
    let opened = MongoConnector.open(&target, &Credentials::default()).await;
    let mut session = opened.unwrap();
    session.transaction(Transaction::Begin).await.unwrap();
    one(&mut *session, "db.t.insertOne({})").await;
    proxy.abort();
    sleep(Duration::from_millis(50)).await;
    let result = session.transaction(Transaction::Commit).await;
    assert_eq!(result.unwrap_err().kind, ErrorKind::OutcomeUnknown);
}

/// Red intermedia que se puede cortar.
async fn network() -> (Target, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let proxy = tokio::spawn(async move {
        let mut open = tokio::task::JoinSet::new();
        while let Ok((mut client, _)) = listener.accept().await {
            open.spawn(async move {
                let mut server = TcpStream::connect("127.0.0.1:27017").await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            });
        }
    });
    (target(port, "dbv_red", &[]), proxy)
}
