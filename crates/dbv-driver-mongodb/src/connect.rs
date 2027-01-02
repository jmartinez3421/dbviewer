use std::{path::PathBuf, time::Duration};

use dbv_core::{
    capabilities::Syntax,
    connector::{
        BoxFuture, Connector, Credentials, DbResult, ObjectKind, Session, SessionState, Stage,
        Target, TestReport,
    },
    edit::Changer,
    error::{DbError, ErrorKind},
};
use dbv_transport::{
    route::Route,
    tls::{Tls, Verification},
};
use mongodb::{
    Client,
    bson::{Document, doc},
    error::{Error, ErrorKind as Kind},
    options::{ClientOptions, Credential, ServerAddress, Tls as DriverTls, TlsOptions},
};

use crate::{
    edit::{MongoChanges, path},
    error::code,
    relay::{Path, Relay},
    session::MongoSession,
    uri::split_port,
};

/// Plazo para encontrar un servidor que responda.
const LIMIT: Duration = Duration::from_secs(10);

/// La que usa la consola si no se dice otra.
const DATABASE: &str = "test";

#[derive(Debug, Clone, Copy, Default)]
pub struct MongoConnector;

impl Connector for MongoConnector {
    fn id(&self) -> &'static str {
        "mongodb"
    }

    fn syntax(&self) -> Syntax {
        Syntax::MONGODB
    }

    fn changer(&self) -> Option<&'static dyn Changer> {
        Some(&MongoChanges)
    }

    fn preview(&self, object: &[String], _: ObjectKind) -> String {
        match object {
            [database, name] => format!("{}.find({{}})", path(database, name)),
            _ => "show dbs".into(),
        }
    }

    fn namespace(&self, target: &Target) -> Vec<String> {
        vec![database(target)]
    }

    fn is_internal(&self, container: &[String]) -> bool {
        matches!(container, [name] if ["admin", "config", "local"].contains(&name.as_str()))
    }

    fn test<'a>(
        &'a self,
        target: &'a Target,
        credentials: &'a Credentials,
    ) -> BoxFuture<'a, TestReport> {
        Box::pin(async {
            let mut stages = Vec::new();
            let opened = open(target, credentials, &mut |stage| {
                stages.push((stage, Ok(())))
            })
            .await;
            match opened {
                Ok(session) => Box::new(session).close().await,
                Err((stage, error)) => stages.push((stage, Err(error))),
            }
            TestReport { stages }
        })
    }

    fn open<'a>(
        &'a self,
        target: &'a Target,
        credentials: &'a Credentials,
    ) -> BoxFuture<'a, DbResult<Box<dyn Session>>> {
        Box::pin(async {
            match open(target, credentials, &mut |_| {}).await {
                Ok(session) => Ok(Box::new(session) as Box<dyn Session>),
                Err((_, error)) => Err(error),
            }
        })
    }
}

fn database(target: &Target) -> String {
    match target.database.as_str() {
        "" => DATABASE.into(),
        name => name.into(),
    }
}

type StageResult<T> = Result<T, (Stage, DbError)>;

fn option<'a>(target: &'a Target, name: &str) -> Option<&'a str> {
    let value = target.options.get(name).map(String::as_str);
    value.filter(|value| !value.is_empty())
}

/// Abre una sesión y avisa de cada etapa superada.
async fn open(
    target: &Target,
    credentials: &Credentials,
    passed: &mut (dyn FnMut(Stage) + Send),
) -> StageResult<MongoSession> {
    let verification = verification(target)?;
    let srv = option(target, "srv") == Some("true");
    // Con varios servidores hay que averiguar cuál es el principal, y los nombres que dan
    // ellos no se alcanzan por un túnel.
    let several = srv || target.host.contains(',');
    if several && target.tunnel.is_some() {
        let message = "Por un túnel SSH solo se llega a un servidor concreto: escribe su nombre \
                       y su puerto.";
        return Err(failed(Stage::Tunnel, message));
    }
    let single = !several && (target.tunnel.is_some() || option(target, "replica_set").is_none());
    let tls = verification.is_some();
    let (mut options, relay) = match single {
        true => one_server(target, credentials, verification, passed).await?,
        false => (many_servers(target, srv, verification).await?, None),
    };
    options.app_name = Some("Ferroquery".into());
    options.server_selection_timeout = Some(LIMIT);
    options.connect_timeout = Some(LIMIT);

    // Sin usuario, para distinguir un servidor que no responde de uno que no deja entrar.
    let first = client(options.clone())?;
    let answered = first
        .database("admin")
        .run_command(doc! { "hello": 1 })
        .await;
    first.shutdown().immediate(true).await;
    let hello = answered.map_err(|error| unreachable(&error, tls))?;
    if !single {
        passed(Stage::Network);
        if tls {
            passed(Stage::Tls);
        }
    }

    let secured = !target.user.is_empty();
    if secured {
        let source = option(target, "auth_source").unwrap_or("admin");
        let credential = Credential::builder()
            .username(target.user.clone())
            .password(credentials.password.expose().to_owned())
            .source(source.to_owned())
            .build();
        options.credential = Some(credential);
    }
    let client = client(options)?;
    let admin = client.database("admin");
    let list = doc! { "listDatabases": 1, "nameOnly": true };
    if let Err(error) = admin.run_command(list).await {
        // Quien ha entrado puede no tener permiso para esto.
        if !(secured && code(&error) == Some(13)) {
            return Err(rejected(&error, secured));
        }
    }
    passed(Stage::Authentication);
    let session = client.start_session().await;
    let session = session.map_err(|error| failed(Stage::Database, error.to_string()))?;
    passed(Stage::Database);
    let transactions = has_transactions(&hello);
    Ok(MongoSession::new(
        session,
        database(target),
        transactions,
        relay,
    ))
}

fn client(options: ClientOptions) -> StageResult<Client> {
    Client::with_options(options).map_err(|error| failed(Stage::Network, error.to_string()))
}

/// Solo las hay en un conjunto de réplicas o en un clúster.
fn has_transactions(hello: &Document) -> bool {
    hello.contains_key("setName") || hello.get_str("msg").is_ok_and(|msg| msg == "isdbgrid")
}

fn verification(target: &Target) -> StageResult<Option<Verification>> {
    let authorities = option(target, "tls_ca").map(PathBuf::from);
    match (option(target, "tls").unwrap_or("verify-full"), authorities) {
        ("disable", _) => Ok(None),
        ("require", _) => Ok(Some(Verification::None)),
        ("verify-full", Some(path)) => Ok(Some(Verification::Authorities(path))),
        ("verify-full", None) => Ok(Some(Verification::System)),
        (other, _) => Err(failed(
            Stage::Tls,
            format!("Modo TLS desconocido: {other}."),
        )),
    }
}

/// Habla solo con el servidor indicado, aunque forme parte de un conjunto. El túnel y el
/// cifrado los pone un puerto local.
async fn one_server(
    target: &Target,
    credentials: &Credentials,
    verification: Option<Verification>,
    passed: &mut (dyn FnMut(Stage) + Send),
) -> StageResult<(ClientOptions, Option<Relay>)> {
    let at = |stage| move |error: std::io::Error| failed(stage, error.to_string());
    let opened = Route::open(target, credentials).await;
    let route = opened.map_err(at(Stage::Tunnel))?;
    if route.is_tunnelled() {
        passed(Stage::Tunnel);
    }
    let stream = route.connect().await.map_err(at(Stage::Network))?;
    passed(Stage::Network);
    let tls = match verification {
        Some(verification) => {
            let tls = Tls::new(&target.host, &verification).map_err(at(Stage::Tls))?;
            tls.connect(stream).await.map_err(at(Stage::Tls))?;
            passed(Stage::Tls);
            Some(tls)
        }
        None => None,
    };
    let direct = !route.is_tunnelled() && tls.is_none();
    let (address, relay) = match direct {
        true => (address(&target.host, target.port), None),
        false => {
            let relay = Relay::start(Path { route, tls }).await;
            let relay = relay.map_err(at(Stage::Network))?;
            (address("127.0.0.1", relay.port), Some(relay))
        }
    };
    let options = ClientOptions::builder()
        .hosts(vec![address])
        .direct_connection(true)
        .build();
    Ok((options, relay))
}

async fn many_servers(
    target: &Target,
    srv: bool,
    verification: Option<Verification>,
) -> StageResult<ClientOptions> {
    let mut options = match srv {
        true => {
            let uri = format!("mongodb+srv://{}", target.host);
            let found = ClientOptions::parse(uri).await;
            found.map_err(|error| failed(Stage::Network, error.to_string()))?
        }
        false => {
            let hosts = target.host.split(',').map(|host| {
                let (name, port) = split_port(host.trim());
                address(
                    name,
                    port.and_then(|p| p.parse().ok()).unwrap_or(target.port),
                )
            });
            ClientOptions::builder()
                .hosts(hosts.collect::<Vec<_>>())
                .build()
        }
    };
    if let Some(name) = option(target, "replica_set") {
        options.repl_set_name = Some(name.to_owned());
    }
    options.tls = Some(match verification {
        None => DriverTls::Disabled,
        Some(verification) => {
            let mut tls = TlsOptions::default();
            match verification {
                Verification::System => {}
                Verification::Authorities(path) => tls.ca_file_path = Some(path),
                Verification::None => tls.allow_invalid_certificates = Some(true),
            }
            DriverTls::Enabled(tls)
        }
    });
    Ok(options)
}

fn address(host: &str, port: u16) -> ServerAddress {
    ServerAddress::Tcp {
        host: host.to_owned(),
        port: Some(port),
    }
}

/// El servidor no llegó a responder.
fn unreachable(error: &Error, tls: bool) -> (Stage, DbError) {
    let message = error.to_string();
    let lower = message.to_lowercase();
    // El cliente no distingue la etapa: solo lo cuenta en el mensaje.
    let about_tls = ["certificate", "tls", "handshake"];
    let stage = match tls && about_tls.iter().any(|word| lower.contains(word)) {
        true => Stage::Tls,
        false => Stage::Network,
    };
    failed(stage, message)
}

/// El servidor responde, pero no deja entrar.
fn rejected(error: &Error, secured: bool) -> (Stage, DbError) {
    if !secured && code(error) == Some(13) {
        return failed(
            Stage::Authentication,
            "El servidor pide un usuario y una contraseña.",
        );
    }
    let message = match &*error.kind {
        Kind::Authentication { .. } => {
            "El servidor no acepta ese usuario o esa contraseña. Comprueba también en qué base \
             de datos está el usuario."
                .into()
        }
        Kind::Command(command) => command.message.clone(),
        _ => error.to_string(),
    };
    failed(Stage::Authentication, message)
}

fn failed(stage: Stage, message: impl Into<String>) -> (Stage, DbError) {
    let error = DbError::new(ErrorKind::Connect(stage), message, SessionState::Lost);
    (stage, error)
}
