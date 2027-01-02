use std::io;

use dbv_core::{
    capabilities::Syntax,
    connector::{
        BoxFuture, Connector, Credentials, DbResult, ObjectKind, Session, SessionState, Stage,
        Target, TestReport,
    },
    edit::ChangeSql,
    error::{DbError, ErrorKind},
};
use dbv_transport::{
    BoxStream,
    route::Route,
    tls::{Tls, Verification},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_postgres::{Config, NoTls, config::SslMode};

use crate::{
    edit::PgChanges,
    error::translate_startup,
    session::{PgSession, quote},
    status::{Status, Tap},
};

#[derive(Debug, Clone, Copy, Default)]
pub struct PostgresConnector;

impl Connector for PostgresConnector {
    fn id(&self) -> &'static str {
        "postgres"
    }

    fn syntax(&self) -> Syntax {
        Syntax::POSTGRES
    }

    fn preview(&self, object: &[String], _: ObjectKind) -> String {
        let path: Vec<_> = object.iter().map(|name| quote(name)).collect();
        format!("select * from {}", path.join("."))
    }

    fn change_sql(&self) -> Option<&'static dyn ChangeSql> {
        Some(&PgChanges)
    }

    fn namespace(&self, _: &Target) -> Vec<String> {
        // El `search_path` habitual.
        vec!["public".into()]
    }

    fn database(&self, target: &Target) -> Option<String> {
        // Sin nombre, el servidor usa el del usuario.
        let name = match target.database.is_empty() {
            true => &target.user,
            false => &target.database,
        };
        Some(name.clone())
    }

    fn is_internal(&self, container: &[String]) -> bool {
        // PostgreSQL reserva el prefijo `pg_`.
        matches!(container, [schema] if schema == "information_schema" || schema.starts_with("pg_"))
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

type StageResult<T> = Result<T, (Stage, DbError)>;

/// Abre una sesión y avisa de cada etapa superada.
async fn open(
    target: &Target,
    credentials: &Credentials,
    passed: &mut (dyn FnMut(Stage) + Send),
) -> StageResult<PgSession> {
    let endpoint = Endpoint::new(target, credentials).await?;
    if endpoint.route.is_tunnelled() {
        passed(Stage::Tunnel);
    }
    let stream = endpoint.connect(passed).await?;

    let mut config = Config::new();
    config
        .user(&target.user)
        .password(credentials.password.expose())
        .dbname(&target.database)
        .application_name("Ferroquery")
        // El cifrado ya está resuelto por debajo.
        .ssl_mode(SslMode::Disable);
    let status = Status::new();
    let started = config
        .connect_raw(Tap::new(stream, status.clone()), NoTls)
        .await;
    let (client, connection) = started.map_err(|error| {
        let (stage, error) = translate_startup(&error);
        if stage == Stage::Database {
            passed(Stage::Authentication);
        }
        (stage, error)
    })?;
    passed(Stage::Authentication);
    passed(Stage::Database);
    Ok(PgSession::new(client, connection, status, endpoint))
}

/// Cómo llegar al servidor. Sirve para la sesión y para sus cancelaciones.
pub(crate) struct Endpoint {
    route: Route,
    tls: Option<Tls>,
    /// Si el servidor no cifra, se sigue sin cifrar.
    optional: bool,
}

impl Endpoint {
    async fn new(target: &Target, credentials: &Credentials) -> StageResult<Self> {
        let option = |name: &str| target.options.get(name).map(String::as_str);
        let verification = match (option("tls").unwrap_or("verify-full"), option("tls_ca")) {
            ("disable", _) => None,
            ("prefer" | "require", _) => Some(Verification::None),
            ("verify-full", Some(path)) => Some(Verification::Authorities(path.into())),
            ("verify-full", None) => Some(Verification::System),
            (other, _) => {
                let message = format!("Modo TLS desconocido: {other}.");
                return Err(failed(Stage::Tls, io::Error::other(message)));
            }
        };
        let tls = match verification {
            Some(verification) => {
                let host = target.host.clone();
                let build = move || Tls::new(&host, &verification);
                let built = tokio::task::spawn_blocking(build).await;
                let built = built.map_err(io::Error::other).flatten();
                Some(built.map_err(|error| failed(Stage::Tls, error))?)
            }
            None => None,
        };
        let route = Route::open(target, credentials)
            .await
            .map_err(|error| failed(Stage::Tunnel, error))?;
        let optional = option("tls") == Some("prefer");
        Ok(Self {
            route,
            tls,
            optional,
        })
    }

    /// Conexión cifrada si procede, antes de cualquier mensaje de PostgreSQL.
    pub(crate) async fn connect(
        &self,
        passed: &mut (dyn FnMut(Stage) + Send),
    ) -> StageResult<BoxStream> {
        let stream = self
            .route
            .connect()
            .await
            .map_err(|error| failed(Stage::Network, error))?;
        passed(Stage::Network);
        let Some(tls) = &self.tls else {
            return Ok(stream);
        };
        let upgraded = upgrade(stream, tls).await;
        match upgraded.map_err(|error| failed(Stage::Tls, error))? {
            Upgraded::Encrypted(stream) => {
                passed(Stage::Tls);
                Ok(stream)
            }
            Upgraded::Refused(stream) if self.optional => Ok(stream),
            Upgraded::Refused(_) => {
                let message = "El servidor no admite conexiones cifradas.";
                Err(failed(Stage::Tls, io::Error::other(message)))
            }
        }
    }
}

/// Petición de cifrado: longitud 8 y código 80877103.
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 4, 210, 22, 47];

enum Upgraded {
    Encrypted(BoxStream),
    /// El servidor no cifra. Se puede seguir con la misma conexión.
    Refused(BoxStream),
}

async fn upgrade(mut stream: BoxStream, tls: &Tls) -> io::Result<Upgraded> {
    stream.write_all(&SSL_REQUEST).await?;
    // Se lee un solo byte: lo que venga detrás ya pertenece a TLS.
    match stream.read_u8().await? {
        b'S' => tls.connect(stream).await.map(Upgraded::Encrypted),
        b'N' => Ok(Upgraded::Refused(stream)),
        _ => Err(io::Error::other(
            "El servidor no responde como un PostgreSQL.",
        )),
    }
}

fn failed(stage: Stage, error: io::Error) -> (Stage, DbError) {
    let kind = ErrorKind::Connect(stage);
    (
        stage,
        DbError::new(kind, error.to_string(), SessionState::Lost),
    )
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;

    /// Lo que pasa con un servidor que no cifra.
    async fn without_encryption(tls: &str) -> Result<Vec<Stage>, Stage> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 8];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(request, SSL_REQUEST);
            stream.write_all(b"N").await.unwrap();
        });
        let target = Target {
            host: "127.0.0.1".into(),
            port,
            options: [("tls".into(), tls.into())].into(),
            ..Target::default()
        };
        let endpoint = Endpoint::new(&target, &Credentials::default()).await;
        let endpoint = endpoint.map_err(|(stage, _)| stage)?;
        let mut stages = Vec::new();
        let connected = endpoint.connect(&mut |stage| stages.push(stage)).await;
        server.await.unwrap();
        connected.map(|_| stages).map_err(|(stage, _)| stage)
    }

    #[tokio::test]
    async fn only_prefer_goes_on_without_encryption() {
        assert_eq!(without_encryption("prefer").await, Ok(vec![Stage::Network]));
        assert_eq!(without_encryption("require").await, Err(Stage::Tls));
    }
}
