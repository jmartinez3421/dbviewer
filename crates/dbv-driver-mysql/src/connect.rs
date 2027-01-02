use std::path::PathBuf;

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
use mysql_async::{Conn, OptsBuilder, SslOpts};
use rustls::crypto::aws_lc_rs;

use crate::{
    edit::MyChanges,
    error::translate_startup,
    session::{MySession, quote},
};

#[derive(Debug, Clone, Copy, Default)]
pub struct MySqlConnector;

impl Connector for MySqlConnector {
    fn id(&self) -> &'static str {
        "mysql"
    }

    fn syntax(&self) -> Syntax {
        Syntax::MYSQL
    }

    fn preview(&self, object: &[String], _: ObjectKind) -> String {
        let path: Vec<_> = object.iter().map(|name| quote(name)).collect();
        format!("select * from {}", path.join("."))
    }

    fn change_sql(&self) -> Option<&'static dyn ChangeSql> {
        Some(&MyChanges)
    }

    fn namespace(&self, target: &Target) -> Vec<String> {
        let database = Some(&target.database).filter(|name| !name.is_empty());
        database.cloned().into_iter().collect()
    }

    fn is_internal(&self, container: &[String]) -> bool {
        const INTERNAL: [&str; 4] = ["information_schema", "mysql", "performance_schema", "sys"];
        matches!(container, [name] if INTERNAL.contains(&name.to_lowercase().as_str()))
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

pub(crate) type StageResult<T> = Result<T, (Stage, DbError)>;

/// Abre una sesión y avisa de cada etapa superada.
async fn open(
    target: &Target,
    credentials: &Credentials,
    passed: &mut (dyn FnMut(Stage) + Send),
) -> StageResult<MySession> {
    let access = Access::new(target, credentials).await?;
    let connected = access.connect(Some(&target.database)).await;
    // El cliente resuelve todas las etapas a la vez: se deducen de la que falló.
    let failed = connected.as_ref().err().map(|(stage, _)| *stage);
    for (stage, used) in [
        (Stage::Tunnel, access.route.is_tunnelled()),
        (Stage::Network, true),
        (Stage::Tls, access.tls),
        (Stage::Authentication, true),
        (Stage::Database, true),
    ] {
        if used && failed.is_none_or(|failed| stage < failed) {
            passed(stage);
        }
    }
    Ok(MySession::new(connected?, access))
}

/// Cómo llegar al servidor y entrar. Sirve para la sesión y para sus cancelaciones.
pub(crate) struct Access {
    options: OptsBuilder,
    route: Route,
    tls: bool,
}

impl Access {
    async fn new(target: &Target, credentials: &Credentials) -> StageResult<Self> {
        // Varias librerías pueden traer la suya. Si ya hay una elegida, se respeta.
        let _ = aws_lc_rs::default_provider().install_default();
        let option = |name: &str| target.options.get(name).map(String::as_str);
        let tls = SslOpts::default().with_danger_tls_hostname_override(Some(target.host.clone()));
        let tls = match (option("tls").unwrap_or("verify-full"), option("tls_ca")) {
            ("disable", _) => None,
            ("require", _) => Some(tls.with_danger_accept_invalid_certs(true)),
            ("verify-full", Some(path)) => Some(
                tls.with_root_certs(vec![PathBuf::from(path).into()])
                    .with_disable_built_in_roots(true),
            ),
            ("verify-full", None) => Some(tls),
            (other, _) => {
                let message = format!("Modo TLS desconocido: {other}.");
                return Err(failed(Stage::Tls, message));
            }
        };
        let route = Route::open(target, credentials)
            .await
            .map_err(|error| failed(Stage::Tunnel, error.to_string()))?;
        Ok(Self {
            tls: tls.is_some(),
            options: OptsBuilder::default()
                .ip_or_hostname(&target.host)
                .tcp_port(target.port)
                .user(Some(&target.user))
                .pass(Some(credentials.password.expose()))
                .tcp_keepalive(Some(std::time::Duration::from_secs(30)))
                .ssl_opts(tls)
                // Un `update` cuenta las filas que encuentra, aunque ya tuvieran ese valor,
                // como en los demás motores.
                .client_found_rows(true)
                // Por defecto, al ver una dirección local se pasaría al socket del
                // MySQL de esta máquina, que con un túnel no es el servidor pedido.
                .prefer_socket(false),
            route,
        })
    }

    pub(crate) async fn connect(&self, database: Option<&str>) -> StageResult<Conn> {
        let mut options = self.options.clone();
        if self.route.is_tunnelled() {
            let port = self.route.local_port().await;
            let port = port.map_err(|error| failed(Stage::Network, error.to_string()))?;
            options = options.ip_or_hostname("127.0.0.1").tcp_port(port);
        }
        let database = database.filter(|name| !name.is_empty());
        let connected = Conn::new(options.db_name(database)).await;
        connected.map_err(|error| translate_startup(&error))
    }
}

fn failed(stage: Stage, message: String) -> (Stage, DbError) {
    let kind = ErrorKind::Connect(stage);
    (stage, DbError::new(kind, message, SessionState::Lost))
}
