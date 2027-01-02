use std::time::Duration;

use dbv_core::{
    capabilities::Syntax,
    connector::{
        BoxFuture, Connector, Credentials, DbResult, ObjectKind, Session, SessionState, Stage,
        Target, TestReport,
    },
    edit::ChangeSql,
    error::{DbError, ErrorKind},
};
use dbv_transport::route::Route;
use mssql_tds::{
    connection::{client_context::ClientContext, tds_client::TdsClient},
    connection_provider::tds_connection_provider::TdsConnectionProvider,
    core::{EncryptionOptions, EncryptionSetting},
};

use crate::{edit::MsChanges, error::translate_startup, session::MsSession, text::path};

/// Lo que se espera a que la red y el servidor acepten la conexión.
const LIMIT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, Default)]
pub struct SqlServerConnector;

impl Connector for SqlServerConnector {
    fn id(&self) -> &'static str {
        "sqlserver"
    }

    fn syntax(&self) -> Syntax {
        Syntax::SQLSERVER
    }

    fn preview(&self, object: &[String], _: ObjectKind) -> String {
        format!("select * from {}", path(object))
    }

    fn change_sql(&self) -> Option<&'static dyn ChangeSql> {
        Some(&MsChanges)
    }

    fn namespace(&self, _: &Target) -> Vec<String> {
        // El esquema por defecto de casi todos los usuarios.
        vec!["dbo".into()]
    }

    fn database(&self, target: &Target) -> Option<String> {
        Some(database(target).to_owned())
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

/// Sin nombre se entra en `master`, donde cualquier usuario puede ver qué más hay.
fn database(target: &Target) -> &str {
    match target.database.as_str() {
        "" => "master",
        name => name,
    }
}

type StageResult<T> = Result<T, (Stage, DbError)>;

/// Abre una sesión y avisa de cada etapa superada.
async fn open(
    target: &Target,
    credentials: &Credentials,
    passed: &mut (dyn FnMut(Stage) + Send),
) -> StageResult<MsSession> {
    let encryption = encryption(target)?;
    let encrypted = encryption.mode != EncryptionSetting::PreferOff;
    let route = Route::open(target, credentials)
        .await
        .map_err(|error| failed(Stage::Tunnel, error.to_string()))?;
    let connected = connect(target, credentials, encryption, &route).await;
    // El cliente resuelve todas las etapas a la vez: se deducen de la que falló.
    let stopped = connected.as_ref().err().map(|(stage, _)| *stage);
    for (stage, used) in [
        (Stage::Tunnel, route.is_tunnelled()),
        (Stage::Network, true),
        (Stage::Tls, encrypted),
        (Stage::Authentication, true),
        (Stage::Database, true),
    ] {
        if used && stopped.is_none_or(|stopped| stage < stopped) {
            passed(stage);
        }
    }
    let client = connected?;
    Ok(MsSession::new(client, route))
}

async fn connect(
    target: &Target,
    credentials: &Credentials,
    encryption: EncryptionOptions,
    route: &Route,
) -> StageResult<TdsClient> {
    let (host, port) = match route.is_tunnelled() {
        true => {
            let port = route.local_port().await;
            let port = port.map_err(|error| failed(Stage::Network, error.to_string()))?;
            ("127.0.0.1", port)
        }
        false => (host(target), target.port),
    };
    let mut context = ClientContext::default();
    context.user_name = target.user.clone();
    context.password = credentials.password.expose().to_owned();
    context.database = database(target).to_owned();
    context.application_name = "Ferroquery".into();
    context.encryption_options = encryption;
    context.connect_timeout = LIMIT.as_secs() as u32;
    // Volver a conectar sin avisar perdería la transacción y lo que tuviera la sesión.
    context.connect_retry_count = 0;
    let address = format!("tcp:{host},{port}");
    let connected = TdsConnectionProvider {}
        .create_client(context, &address, None)
        .await;
    let mut client = connected.map_err(|error| translate_startup(&error))?;
    // La bienvenida del servidor no es de ninguna sentencia.
    client.take_info_messages();
    Ok(client)
}

/// El puerto ya dice qué instancia es, así que su nombre sobra.
fn host(target: &Target) -> &str {
    target.host.split('\\').next().unwrap_or_default()
}

fn encryption(target: &Target) -> StageResult<EncryptionOptions> {
    let option = |name: &str| target.options.get(name).map(String::as_str);
    let mut options = EncryptionOptions::new();
    options.mode = EncryptionSetting::On;
    // Con un túnel se conecta a esta máquina, pero el certificado es del servidor.
    options.host_name_in_cert = Some(host(target).to_owned());
    match option("tls").unwrap_or("verify-full") {
        "verify-full" => {
            if let Some(file) = option("tls_ca") {
                // Se exige ese certificado exacto: el nombre ya no importa.
                options.server_certificate = Some(file.into());
                options.host_name_in_cert = None;
            }
        }
        "require" => options.trust_server_certificate = true,
        "disable" => {
            options.mode = EncryptionSetting::PreferOff;
            options.trust_server_certificate = true;
        }
        other => {
            let message = format!("Modo TLS desconocido: {other}.");
            return Err(failed(Stage::Tls, message));
        }
    }
    Ok(options)
}

fn failed(stage: Stage, message: String) -> (Stage, DbError) {
    let kind = ErrorKind::Connect(stage);
    (stage, DbError::new(kind, message, SessionState::Lost))
}
