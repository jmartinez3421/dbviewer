//! Pruebas contra un Redis real.
//!
//! Necesitan dos servidores en esta máquina: en el puerto 6379, un Redis 8 sin contraseña; en
//! el 6380, un Redis 5 con la contraseña `clave`, que no conoce ni los usuarios ni la versión
//! 3 del protocolo. La de Sentinel necesita además lo que arranca `tests/sentinel.sh`. Se ejecutan con `cargo test -p dbv-driver-redis -- --ignored`.

use std::{
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use dbv_core::{
    connector::{
        Connector, Credentials, Demand, ExecutionId, ObjectKind, Request, Secret, Session,
        SessionState, Stage, StreamEvent, Target, Transaction, ValueKind,
    },
    edit::{Change, NewValue},
    error::{DbError, ErrorKind},
    value::{Column, Value},
};
use dbv_driver_mock::{
    conformance::{self, Harness, Queries},
    sshd::Sshd,
};
use dbv_driver_redis::RedisConnector;
use rustls::{
    ServerConfig,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_rustls::TlsAcceptor;

const NEW: u16 = 6379;
const OLD: u16 = 6380;

/// Cada prueba usa su base de datos.
fn target(port: u16, database: u32) -> Target {
    Target {
        host: "127.0.0.1".into(),
        port,
        user: if port == OLD { "default" } else { "" }.into(),
        database: format!("db{database}"),
        tunnel: None,
        options: [("tls".to_owned(), "disable".to_owned())].into(),
    }
}

fn password(text: &str) -> Credentials {
    Credentials {
        password: Secret::new(text),
        ..Credentials::default()
    }
}

fn credentials(port: u16) -> Credentials {
    password(if port == OLD { "clave" } else { "" })
}

/// La base de datos empieza vacía.
async fn open(port: u16, database: u32) -> Box<dyn Session> {
    let target = target(port, database);
    let opened = RedisConnector.open(&target, &credentials(port)).await;
    let mut session =
        opened.unwrap_or_else(|error| panic!("no se pudo abrir el servidor de pruebas: {error}"));
    one(&mut *session, "FLUSHDB").await;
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
        let columns = self.columns.iter();
        columns.map(|column| column.name.as_str()).collect()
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

/// Hace varias órdenes, una por línea.
async fn given(session: &mut dyn Session, orders: &str) {
    let orders = orders.lines().map(str::trim);
    for order in orders.filter(|line| !line.is_empty()) {
        one(session, order).await;
    }
}

fn text(text: &str) -> Value {
    Value::Text(text.into())
}

async fn conforms(target: Target, credentials: Credentials) {
    let mut session = RedisConnector.open(&target, &credentials).await.unwrap();
    let orders = r#"
        SET suite:uno 1
        SET suite:dos 2
        CONFIG SET client-output-buffer-limit "normal 32mb 32mb 0"
    "#;
    given(&mut *session, orders).await;
    let harness = Harness {
        connector: Box::new(RedisConnector),
        target,
        credentials,
        queries: Queries {
            rows: |n| {
                format!(r#"EVAL "local t={{}} for i=1,ARGV[1] do t[i]=i end return t" 0 {n}"#)
            },
            slow: "BLPOP nada 60".into(),
            invalid: "NADA 1".into(),
            // Pasa del límite de arriba, y el servidor corta.
            lose_connection: r#"EVAL "return string.rep('x', 67108864)" 0"#.into(),
        },
    };
    conformance::run(&harness).await;
}

#[tokio::test]
#[ignore = "necesita Redis"]
async fn conformance_suite() {
    conforms(target(NEW, 1), credentials(NEW)).await;
}

#[tokio::test]
#[ignore = "necesita Redis"]
async fn conformance_suite_on_an_old_server() {
    conforms(target(OLD, 1), credentials(OLD)).await;
}

#[tokio::test]
#[ignore = "necesita Redis"]
async fn it_works_through_an_ssh_tunnel_and_tls() {
    let (secure, authority) = encrypted(NEW).await;
    let server = Sshd::start();
    let authority = authority.path().to_str().unwrap();
    let options = [("tls", "verify-full"), ("tls_ca", authority)];
    let target = Target {
        tunnel: Some(server.tunnel()),
        host: "localhost".into(),
        options: options.map(|(k, v)| (k.to_owned(), v.to_owned())).into(),
        ..target(secure, 2)
    };
    let report = RedisConnector.test(&target, &credentials(NEW)).await;
    assert!(report.is_ok(), "{report:?}");
    let stages: Vec<_> = report.stages.iter().map(|(stage, _)| *stage).collect();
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
    conforms(target, credentials(NEW)).await;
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
#[ignore = "necesita Redis"]
async fn connection_failures_name_their_stage() {
    async fn failed(target: Target, secret: &str) -> (Stage, String) {
        let report = RedisConnector.test(&target, &password(secret)).await;
        let (stage, result) = report.stages.last().cloned().unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Connect(stage));
        (stage, error.message)
    }
    assert_eq!(failed(target(1, 0), "").await.0, Stage::Network);
    assert_eq!(failed(target(NEW, 99), "").await.0, Stage::Database);
    let (stage, message) = failed(target(OLD, 0), "mala").await;
    assert_eq!(stage, Stage::Authentication, "{message}");
    let nobody = Target {
        user: String::new(),
        ..target(OLD, 0)
    };
    let (stage, message) = failed(nobody, "").await;
    assert_eq!(stage, Stage::Authentication);
    assert!(message.contains("contraseña"), "{message}");

    let mut session = open(NEW, 3).await;
    let user = "ACL SETUSER lector on >secreta ~solo:* +@read +client|id";
    one(&mut *session, user).await;
    let reader = Target {
        user: "lector".into(),
        ..target(NEW, 0)
    };
    let (stage, message) = failed(reader.clone(), "mala").await;
    assert_eq!(stage, Stage::Authentication);
    assert!(message.contains("no acepta"), "{message}");
    let opened = RedisConnector.open(&reader, &password("secreta")).await;
    let mut reader = opened.unwrap();
    let refused = run(&mut *reader, "SET solo:a 1").await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::Permission);
    assert!(run(&mut *reader, "GET solo:a").await.is_ok());

    // El certificado de pruebas es autofirmado.
    let (secure, _authority) = encrypted(NEW).await;
    let mut target = target(secure, 0);
    target.options.clear();
    assert_eq!(failed(target, "").await.0, Stage::Tls);
}

const SAMPLES: &str = r#"
    SET texto "hola\nmundo"
    SET sesion:1 a EX 1000
    SET sesion:2 "\xff"
    HSET usuario:1:datos nombre Ana edad 30
    RPUSH cola uno dos tres
    SADD etiquetas roja
    ZADD puntos 1.5 ana 20 luis
    XADD eventos 1-1 tipo alta quien ana
    XADD eventos 1-2 tipo baja
"#;

#[tokio::test]
#[ignore = "necesita Redis"]
async fn values_are_shown_as_rows() {
    for port in [NEW, OLD] {
        let mut session = open(port, 4).await;
        given(&mut *session, SAMPLES).await;
        let session = &mut *session;
        let found = one(session, "GET texto").await;
        assert_eq!(found.names(), ["valor"]);
        assert_eq!(found.rows, [[text("hola\nmundo")]]);
        let found = one(session, "GET sesion:2").await;
        assert_eq!(found.rows, [[Value::Bytes(vec![0xff])]]);
        let found = one(session, "GET nada").await;
        assert_eq!((&found.rows[0][0], found.notices.len()), (&Value::Null, 1));
        let found = one(session, "HGETALL usuario:1:datos").await;
        assert_eq!(found.names(), ["campo", "valor"]);
        assert_eq!(found.rows[1], [text("edad"), text("30")]);
        let found = one(session, "LRANGE cola 1 -1").await;
        assert_eq!(found.rows[0], [Value::Int(1), text("dos")]);
        assert_eq!(found.rows[1], [Value::Int(2), text("tres")]);
        let found = one(session, "ZRANGE puntos 0 -1 WITHSCORES").await;
        assert_eq!(found.rows[0], [text("ana"), Value::Float(1.5)]);
        let found = one(session, "XRANGE eventos - +").await;
        let fields = Value::Document(vec![("tipo".into(), text("baja"))]);
        assert_eq!(found.rows[1], [text("1-2"), fields]);
        let found = one(session, "MGET texto nada").await;
        assert_eq!(found.rows[1], [text("nada"), Value::Null]);
        let found = one(session, "HSCAN usuario:1:datos 0").await;
        assert_eq!((found.rows.len(), found.notices.len()), (2, 1));
        let found = one(session, "INFO server").await;
        assert!(found.rows.iter().any(|row| row[1] == text("redis_version")));
        assert!(one(session, "CONFIG GET maxmemory*").await.rows.len() > 1);
        let found = one(session, "DEL texto nada").await;
        assert_eq!((found.affected, found.columns.len()), (Some(1), 0));
        assert_eq!(one(session, "HGETALL texto").await.rows.len(), 0);
        let wrong = run(session, "LPUSH puntos a").await.unwrap_err();
        assert_eq!(wrong.kind, ErrorKind::Server);
        assert_eq!(wrong.native_code.as_deref(), Some("WRONGTYPE"));
        for refused in ["SELECT 2", "HELLO 2", "client reply off"] {
            let error = run(session, refused).await.unwrap_err();
            assert_eq!(error.kind, ErrorKind::Unsupported);
        }
    }
}

#[tokio::test]
#[ignore = "necesita Redis"]
async fn keys_are_listed_with_what_they_hold() {
    for port in [NEW, OLD] {
        let mut session = open(port, 5).await;
        given(&mut *session, SAMPLES).await;
        let long = r#"
            EVAL "for i=1,600 do redis.call('rpush',KEYS[1],i) end" 1 larga
            EVAL "redis.call('set',KEYS[1],string.rep('x',100000))" 1 enorme
        "#;
        given(&mut *session, long).await;
        let session = &mut *session;
        let found = one(session, "KEYS *").await;
        assert_eq!(
            found.names(),
            ["clave", "tipo", "caduca", "tamaño", "valor"]
        );
        assert_eq!(found.rows.len(), 10);
        let row = |key: &str| found.rows.iter().find(|row| row[0] == text(key)).unwrap();
        let expires = [text("string"), Value::Int(1000), Value::Int(1)];
        assert_eq!(row("sesion:1")[1..4], expires);
        let items = ["uno", "dos", "tres"].map(text);
        assert_eq!(row("cola")[4], Value::List(items.into()));
        let points = [("ana", 1.5), ("luis", 20.0)];
        let points = points.map(|(name, score)| (name.to_owned(), Value::Float(score)));
        assert_eq!(row("puntos")[4], Value::Document(points.into()));
        let Value::Large { preview, .. } = &row("larga")[4] else {
            panic!("se ha leído entera");
        };
        assert_eq!(preview, "600 elementos");
        let Value::Large { size, .. } = &row("enorme")[4] else {
            panic!("se ha leído entera");
        };
        assert_eq!(*size, Some(100_000));
        for (pattern, count) in [("sesion:?", 2), ("cola", 1), ("nada", 0)] {
            let found = one(session, &format!("KEYS {pattern}")).await;
            assert_eq!(found.rows.len(), count, "{pattern}");
        }
    }
}

#[tokio::test]
#[ignore = "necesita Redis"]
async fn the_tree_has_folders_and_describes_keys() {
    let mut session = open(NEW, 6).await;
    given(&mut *session, SAMPLES).await;
    one(&mut *session, r#"JSON.SET doc $ '{"a":[1]}'"#).await;
    let root = session.list(&[], None).await.unwrap();
    let seen = root.objects.iter().map(|o| (o.name.as_str(), o.kind));
    assert_eq!(
        seen.collect::<Vec<_>>(),
        [
            ("sesion:", ObjectKind::Schema),
            ("cola", ObjectKind::Key(ValueKind::List)),
            ("doc", ObjectKind::Key(ValueKind::Json)),
            ("etiquetas", ObjectKind::Key(ValueKind::Set)),
            ("eventos", ObjectKind::Key(ValueKind::Stream)),
            ("puntos", ObjectKind::Key(ValueKind::SortedSet)),
            ("texto", ObjectKind::Key(ValueKind::Text)),
            ("usuario:1:datos", ObjectKind::Key(ValueKind::Hash)),
        ]
    );
    let inside = session.list(&["sesion:".into()], None).await.unwrap();
    assert_eq!(inside.objects.len(), 2);
    for object in &root.objects[1..] {
        let path = [object.name.clone()];
        // Lo que enseña el doble clic se puede leer, y lo que la crea hace otra igual.
        let preview = RedisConnector.preview(&path, object.kind);
        let before = one(&mut *session, &preview).await;
        assert!(!before.rows.is_empty(), "{preview}");
        assert!(!session.fields(&path).await.unwrap().is_empty());
        let made = session.definition(&path).await.unwrap();
        one(&mut *session, &format!("DEL {}", path[0])).await;
        given(&mut *session, &made).await;
        let after = one(&mut *session, &preview).await;
        assert_eq!(after.rows, before.rows, "{made}");
        // Y se sabe cambiar.
        let origin = before.columns[0].origin.clone().unwrap().table;
        let from_result = session.table(&origin).await.unwrap();
        assert_eq!(from_result, session.table(&path).await.unwrap());
    }
    let databases = session.databases().await.unwrap();
    assert_eq!(databases[0], "db0");
    assert!(databases.contains(&"db6".to_owned()));
    assert!(session.definition(&["nada".into()]).await.is_err());
}

/// Cambia una fila y devuelve cuántas se han cambiado.
async fn change(session: &mut dyn Session, name: &str, change: Change) -> u64 {
    let path = Some(name.to_owned()).filter(|name| !name.is_empty());
    let path = Vec::from_iter(path);
    let table = session.table(&path).await.unwrap();
    let changer = RedisConnector.changer().unwrap();
    let statement = changer.statement(&table, &change).unwrap();
    one(session, &statement).await.affected.unwrap()
}

fn new(text: &str) -> NewValue {
    NewValue::Text(text.into())
}

#[tokio::test]
#[ignore = "necesita Redis"]
async fn rows_can_be_changed_safely() {
    let mut session = open(NEW, 7).await;
    given(&mut *session, SAMPLES).await;
    let session = &mut *session;
    one(session, "JSON.SET doc $ 1").await;

    let update = |key, before, after| Change::Update { key, before, after };
    let insert = |values| Change::Insert { values };
    let text_now = update(vec![], vec![(0, text("a"))], vec![(0, new("b c"))]);
    assert_eq!(change(session, "sesion:1", text_now.clone()).await, 1);
    // Ya no es lo que se leyó.
    assert_eq!(change(session, "sesion:1", text_now).await, 0);
    let left = one(session, "TTL sesion:1").await.rows;
    assert_ne!(left, [[Value::Int(-1)]]);

    let pair = vec![(0, text("nombre")), (1, text("Ana"))];
    let rename = update(pair, vec![], vec![(0, new("alias"))]);
    assert_eq!(change(session, "usuario:1:datos", rename).await, 1);
    let found = one(session, "HGET usuario:1:datos alias").await;
    assert_eq!(found.rows, [[text("Ana")]]);

    let delete = Change::Delete {
        key: vec![(0, Value::Int(1))],
        before: vec![(1, text("dos"))],
    };
    assert_eq!(change(session, "cola", delete).await, 1);
    assert_eq!(one(session, "LRANGE cola 0 -1").await.rows.len(), 2);

    let member = vec![(0, text("ana"))];
    let score = update(member, vec![(1, Value::Float(1.5))], vec![(1, new("3"))]);
    assert_eq!(change(session, "puntos", score).await, 1);
    let blue = || insert(vec![(0, new("azul"))]);
    assert_eq!(change(session, "etiquetas", blue()).await, 1);
    assert_eq!(change(session, "etiquetas", blue()).await, 0);
    let entry = insert(vec![(1, new(r#"{"a": 1}"#))]);
    assert_eq!(change(session, "eventos", entry).await, 1);
    let before = vec![(0, Value::Json("1".into()))];
    let json = update(vec![], before, vec![(0, new("[2]"))]);
    assert_eq!(change(session, "doc", json).await, 1);

    let create = insert(vec![
        (0, new("nueva")),
        (1, new("hash")),
        (2, new("50")),
        (4, new(r#"{"a": 1}"#)),
    ]);
    assert_eq!(change(session, "", create.clone()).await, 1);
    assert_eq!(change(session, "", create).await, 0);
    let gone = Change::Delete {
        key: vec![(0, text("nueva")), (1, text("hash"))],
        before: vec![],
    };
    assert_eq!(change(session, "", gone).await, 1);
    let found = one(session, "EXISTS nueva").await;
    assert_eq!(found.rows, [[Value::Int(0)]]);
}

#[tokio::test]
#[ignore = "necesita Redis"]
async fn several_changes_are_all_or_nothing() {
    let mut session = open(NEW, 8).await;
    let session = &mut *session;
    let orders = "IF EXISTS a = 0 THEN SET a 1\nRPUSH lista x\nIF EXISTS a = 0 THEN SET a 2";
    let error = run(session, orders).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.position, orders.rfind("IF"));
    assert_eq!(one(session, "KEYS *").await.rows.len(), 0);
    let orders = "IF EXISTS a = 0 THEN SET a 1\nNADA 1";
    let error = run(session, orders).await.unwrap_err();
    assert_eq!((error.kind, error.position), (ErrorKind::Syntax, Some(29)));
    assert_eq!(one(session, "KEYS *").await.rows.len(), 0);
    let orders = "IF EXISTS a = 0 THEN SET a 1\nRPUSH lista x";
    assert_eq!(one(session, orders).await.affected, Some(2));
    let found = one(session, "IF GET a = 2 THEN DEL a").await;
    assert_eq!((found.affected, found.notices.len()), (Some(0), 1));
    assert_eq!(session.state(), SessionState::Ready);
}

#[tokio::test]
#[ignore = "necesita Redis"]
async fn a_queue_is_a_transaction() {
    for port in [NEW, OLD] {
        let mut session = open(port, 9).await;
        let session = &mut *session;
        let ready = Ok(SessionState::Ready);
        one(session, "MULTI").await;
        assert_eq!(session.state(), SessionState::InTransaction);
        assert_eq!(one(session, "SET a 1").await.notices.len(), 1);
        session.ping().await.unwrap();
        assert!(session.list(&[], None).await.is_err());
        assert!(run(session, "IF GET a = 1 THEN DEL a").await.is_err());
        one(session, "GET a").await;
        let done = one(session, "EXEC").await;
        assert_eq!(done.rows, [[text("OK")], [text("1")]]);
        assert_eq!(session.state(), SessionState::Ready);

        given(session, "MULTI\nSET a 2").await;
        assert_eq!(session.transaction(Transaction::Commit).await, ready);
        assert_eq!(one(session, "GET a").await.rows, [[text("2")]]);
        given(session, "MULTI\nSET a 3").await;
        assert!(run(session, "NADA").await.is_err());
        assert_eq!(session.state(), SessionState::FailedTransaction);
        assert!(session.transaction(Transaction::Commit).await.is_err());
        assert_eq!(session.transaction(Transaction::Rollback).await, ready);
        one(session, "MULTI").await;
        assert!(run(session, "GET").await.is_err());
        assert!(run(session, "EXEC").await.is_err());
        assert_eq!(session.state(), SessionState::Ready);
        assert_eq!(one(session, "GET a").await.rows, [[text("2")]]);

        // También se sabe si nadie llegó a leer la respuesta.
        {
            let mut stream = session.execute(request("MULTI")).await.unwrap();
            let _ = timeout(Duration::ZERO, stream.next(Demand::default())).await;
        }
        session.ping().await.unwrap();
        assert_eq!(session.state(), SessionState::InTransaction);
        one(session, "DISCARD").await;
    }
}

#[tokio::test]
#[ignore = "necesita Redis"]
async fn messages_arrive_until_cancelled() {
    // Un servidor antiguo no deja de enseñar órdenes sin cerrar la conexión.
    for (port, listen, columns) in [
        (NEW, "SUBSCRIBE canal", 2),
        (NEW, "PSUBSCRIBE can*", 3),
        (NEW, "MONITOR", 4),
        (OLD, "SUBSCRIBE canal", 2),
        (OLD, "PSUBSCRIBE can*", 3),
    ] {
        let mut session = open(port, 10).await;
        let mut other = open(port, 11).await;
        for cancelled in [true, false] {
            let canceller = session.canceller();
            let request = request(listen);
            let execution = request.execution;
            let mut stream = session.execute(request).await.unwrap();
            let mut next = async || {
                let next = stream.next(Demand::default());
                timeout(Duration::from_secs(10), next).await.unwrap()
            };
            assert!(matches!(next().await, Ok(StreamEvent::Notice(_))));
            let Ok(StreamEvent::SetStart { columns: found }) = next().await else {
                panic!("faltan las columnas");
            };
            assert_eq!(found.len(), columns);
            one(&mut *other, "PUBLISH canal hola").await;
            let Ok(StreamEvent::Page(page)) = next().await else {
                panic!("no llega el mensaje");
            };
            // `MONITOR` enseña también las de las otras pruebas.
            if listen != "MONITOR" {
                let last = Value::from(page.get(0, columns - 1).unwrap());
                assert_eq!(last, text("hola"));
            }
            if cancelled {
                canceller.cancel(execution).await.unwrap();
                let error = loop {
                    match next().await {
                        Ok(StreamEvent::Page(_)) => {}
                        other => break other.unwrap_err(),
                    }
                };
                assert_eq!(error.kind, ErrorKind::Cancelled);
                assert_eq!(error.session, SessionState::Ready);
            }
            drop(stream);
            one(&mut *other, "PUBLISH canal tarde").await;
            assert_eq!(one(&mut *session, "ECHO a").await.rows, [[text("a")]]);
        }
    }
}

#[tokio::test]
#[ignore = "necesita Redis"]
async fn an_abandoned_wait_does_not_block_the_session() {
    let mut session = open(NEW, 12).await;
    {
        let mut stream = session.execute(request("BLPOP nada 0")).await.unwrap();
        let next = stream.next(Demand::default());
        let _ = timeout(Duration::from_millis(100), next).await;
    }
    let echo = one(&mut *session, "ECHO a");
    let echo = timeout(Duration::from_secs(5), echo).await.unwrap();
    assert_eq!(echo.rows, [[text("a")]]);
}

/// Conecta con el principal del grupo `group` y dice su puerto.
async fn primary(servers: &str, group: &str, password: &str) -> Result<String, DbError> {
    let mut target = target(26379, 0);
    target.host = servers.into();
    target.user = "default".into();
    target.options.insert("sentinel".into(), group.into());
    let credentials = self::password(password);
    let mut session = RedisConnector.open(&target, &credentials).await?;
    // Solo el principal admite cambios.
    one(&mut *session, "SET sentinel:prueba 1").await;
    let rows = run(&mut *session, "CONFIG GET port").await;
    Ok(format!("{rows:?}"))
}

#[tokio::test]
#[ignore = "necesita Redis Sentinel"]
async fn sentinels_lead_to_the_primary() {
    let both = "127.0.0.1:1, 127.0.0.1";
    let before = primary(both, "grupo", "clave").await.unwrap();
    // Un Sentinel con la misma contraseña que los servidores.
    let secured = primary("127.0.0.1:26380", "grupo", "clave").await.unwrap();
    assert_eq!(secured, before);

    for (servers, group, password, expected) in [
        (
            "127.0.0.1",
            "otro",
            "clave",
            "no conoce ningún grupo «otro»",
        ),
        ("127.0.0.1:26380", "grupo", "", "pide una contraseña"),
        (
            "127.0.0.1:26380",
            "grupo",
            "mala",
            "no acepta la contraseña",
        ),
        ("127.0.0.1:6379", "grupo", "", "no es un Sentinel"),
        ("127.0.0.1:1", "grupo", "", "Sentinel 127.0.0.1:1:"),
    ] {
        let error = primary(servers, group, password).await.unwrap_err();
        assert!(error.message.contains(expected), "{}", error.message);
    }

    let mut sentinel = TcpStream::connect("127.0.0.1:26379").await.unwrap();
    sentinel
        .write_all(b"SENTINEL FAILOVER grupo\r\n")
        .await
        .unwrap();
    let mut answer = [0; 5];
    sentinel.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"+OK\r\n");
    let changed = async {
        loop {
            // Mientras cambia, puede no haber ninguno.
            match primary(both, "grupo", "clave").await {
                Ok(now) if now != before => break,
                _ => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        }
    };
    timeout(Duration::from_secs(60), changed).await.unwrap();
}
