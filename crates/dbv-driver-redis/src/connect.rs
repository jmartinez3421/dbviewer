use std::{io, path::PathBuf, sync::Arc};

use dbv_core::{
    capabilities::Syntax,
    connector::{
        BoxFuture, Connector, Credentials, DbResult, ObjectKind, Secret, Session, SessionState,
        Stage, Target, TestReport, ValueKind,
    },
    edit::Changer,
    error::{DbError, ErrorKind},
};
use dbv_rql::write;
use dbv_transport::{
    BoxStream,
    route::Route,
    tls::{Tls, Verification},
};

use crate::{
    edit::RedisChanges,
    keys::{full_name, is_folder},
    link::Link,
    resp::Reply,
    sentinel::{self, Sentinels},
    session::RedisSession,
    uri,
};

#[derive(Debug, Clone, Copy, Default)]
pub struct RedisConnector;

impl Connector for RedisConnector {
    fn id(&self) -> &'static str {
        "redis"
    }

    fn syntax(&self) -> Syntax {
        Syntax::REDIS
    }

    fn changer(&self) -> Option<&'static dyn Changer> {
        Some(&RedisChanges)
    }

    fn preview(&self, object: &[String], kind: ObjectKind) -> String {
        let key = || write::word(&full_name(object));
        let ObjectKind::Key(kind) = kind else {
            let pattern = match object.is_empty() || !is_folder(object) {
                true => b"*".to_vec(),
                false => write::starting_with(&object.concat()),
            };
            return format!("KEYS {}", write::word(&pattern));
        };
        match kind {
            ValueKind::Text => format!("GET {}", key()),
            ValueKind::Hash => format!("HGETALL {}", key()),
            ValueKind::List => format!("LRANGE {} 0 -1", key()),
            ValueKind::Set => format!("SMEMBERS {}", key()),
            ValueKind::SortedSet => format!("ZRANGE {} 0 -1 WITHSCORES", key()),
            ValueKind::Stream => format!("XRANGE {} - +", key()),
            ValueKind::Json => format!("JSON.GET {}", key()),
            ValueKind::Other => format!("TYPE {}", key()),
        }
    }

    fn namespace(&self, _: &Target) -> Vec<String> {
        Vec::new()
    }

    fn database(&self, target: &Target) -> Option<String> {
        let number = uri::number(&target.database);
        Some(number.map_or_else(|| target.database.clone(), |n| format!("db{n}")))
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

/// Lo necesario para abrir otra conexión igual.
pub(crate) struct Access {
    route: Arc<Route>,
    /// Dónde está el servidor, que con Sentinel no es lo que se escribió.
    host: String,
    port: u16,
    tls: Option<Tls>,
    user: String,
    password: Secret,
    database: u32,
}

impl Access {
    async fn connect(&self) -> io::Result<BoxStream> {
        self.route.connect_to(&self.host, self.port).await
    }

    /// Cifra una conexión y se identifica en ella.
    async fn enter(
        &self,
        stream: BoxStream,
        passed: &mut (dyn FnMut(Stage) + Send),
    ) -> StageResult<Link> {
        passed(Stage::Network);
        let stream = self.secure(stream).await.map_err(at(Stage::Tls))?;
        if self.tls.is_some() {
            passed(Stage::Tls);
        }
        let mut link = Link::new(stream);
        self.identify(&mut link).await?;
        passed(Stage::Authentication);
        Ok(link)
    }

    async fn start(
        self,
        mut link: Link,
        passed: &mut (dyn FnMut(Stage) + Send),
    ) -> StageResult<RedisSession> {
        self.select(&mut link).await?;
        // Hace falta para cancelar. Un servidor viejo, o sin ese permiso, no lo dice.
        let id = ask(&mut link, &["CLIENT", "ID"], Stage::Database).await?;
        let id = match id {
            Reply::Int(id) => Some(id),
            _ => None,
        };
        passed(Stage::Database);
        let database = self.database;
        Ok(RedisSession::new(link, Arc::new(self), id, database))
    }

    async fn secure(&self, stream: BoxStream) -> io::Result<BoxStream> {
        match &self.tls {
            Some(tls) => tls.connect(stream).await,
            None => Ok(stream),
        }
    }

    /// Otra conexión, ya identificada.
    pub(crate) async fn dial(&self) -> Result<Link, DbError> {
        let lost = |error: io::Error| crate::error::lost(&error);
        let stream = self.connect().await.map_err(lost)?;
        let mut link = Link::new(self.secure(stream).await.map_err(lost)?);
        self.greet(&mut link).await.map_err(|(_, error)| error)?;
        Ok(link)
    }

    /// Elige el protocolo, entra y pasa a la base de datos.
    pub(crate) async fn greet(&self, link: &mut Link) -> StageResult<()> {
        self.identify(link).await?;
        self.select(link).await
    }

    async fn identify(&self, link: &mut Link) -> StageResult<()> {
        let stage = Stage::Authentication;
        let password = self.password.expose();
        let secured = !self.user.is_empty();
        let mut hello = vec!["HELLO", "3"];
        if secured {
            hello.extend(["AUTH", &self.user, password]);
        }
        hello.extend(["SETNAME", "Ferroquery"]);
        let message = match ask(link, &hello, stage).await? {
            Reply::Error(message) => message,
            _ => return Ok(()),
        };
        let old = message.starts_with("NOPROTO") || message.contains("nknown command");
        if !old {
            return Err(failed(stage, &refusal(&message, secured)));
        }
        if secured {
            // Antes de Redis 6 no había usuarios, solo una contraseña.
            let mut auth = vec!["AUTH"];
            if self.user != uri::USER {
                auth.push(&self.user);
            }
            auth.push(password);
            if let Reply::Error(message) = ask(link, &auth, stage).await? {
                return Err(failed(stage, &refusal(&message, secured)));
            }
        }
        match ask(link, &["PING"], stage).await? {
            Reply::Error(message) => Err(failed(stage, &refusal(&message, secured))),
            _ => Ok(()),
        }
    }

    async fn select(&self, link: &mut Link) -> StageResult<()> {
        if self.database == 0 {
            return Ok(());
        }
        let number = self.database.to_string();
        match ask(link, &["SELECT", &number], Stage::Database).await? {
            Reply::Error(message) => Err((
                Stage::Database,
                DbError {
                    kind: ErrorKind::Connect(Stage::Database),
                    ..crate::error::server(&message, SessionState::Lost)
                },
            )),
            _ => Ok(()),
        }
    }
}

pub(crate) async fn ask(link: &mut Link, words: &[&str], stage: Stage) -> StageResult<Reply> {
    link.send(words);
    let reply = link.reply().await;
    reply.map_err(|error| {
        let message = match error.kind() {
            io::ErrorKind::UnexpectedEof => {
                "El servidor ha cerrado la conexión. Comprueba si usa cifrado.".into()
            }
            _ => error.to_string(),
        };
        failed(stage, &message)
    })
}

/// Por qué no deja entrar.
fn refusal(message: &str, secured: bool) -> String {
    match message.split(' ').next() {
        Some("NOAUTH") if !secured => {
            "El servidor pide una contraseña. Si no usa nombres de usuario, el usuario es default."
                .into()
        }
        Some("WRONGPASS") => "El servidor no acepta ese usuario o esa contraseña.".into(),
        _ if message.contains("without any password configured") => {
            "Este servidor no tiene contraseña: deja vacíos el usuario y la contraseña.".into()
        }
        _ => message.to_owned(),
    }
}

pub(crate) fn option<'a>(target: &'a Target, name: &str) -> Option<&'a str> {
    let value = target.options.get(name).map(String::as_str);
    value.filter(|value| !value.is_empty())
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
            &format!("Modo TLS desconocido: {other}."),
        )),
    }
}

/// Abre una sesión y avisa de cada etapa superada.
async fn open(
    target: &Target,
    credentials: &Credentials,
    passed: &mut (dyn FnMut(Stage) + Send),
) -> StageResult<RedisSession> {
    let verification = verification(target)?;
    let database = uri::number(&target.database).ok_or_else(|| {
        let message = "En Redis, las bases de datos son números: 0, 1, 2…";
        failed(Stage::Database, message)
    })?;
    let servers = match sentinel::group(target) {
        Some(_) => sentinel::servers(&target.host, target.port)
            .map_err(|message| failed(Stage::Network, &message))?,
        None => Vec::new(),
    };
    let route = Route::open(target, credentials).await;
    let route = Arc::new(route.map_err(at(Stage::Tunnel))?);
    if route.is_tunnelled() {
        passed(Stage::Tunnel);
    }
    let access = |(host, port): (String, u16)| {
        let verification = verification.as_ref();
        let tls = verification.map(|verification| Tls::new(&host, verification));
        Ok(Access {
            tls: tls.transpose().map_err(at(Stage::Tls))?,
            route: route.clone(),
            host,
            port,
            user: target.user.clone(),
            password: credentials.password.clone(),
            database,
        })
    };
    let Some(group) = sentinel::group(target) else {
        let access = access((target.host.clone(), target.port))?;
        let stream = access.connect().await.map_err(at(Stage::Network))?;
        let link = access.enter(stream, passed).await?;
        return access.start(link, passed).await;
    };
    let sentinels = Sentinels {
        route: &route,
        group,
        servers,
        verification: verification.as_ref(),
        target,
        credentials,
    };
    let mut tries = 0;
    loop {
        let access = access(sentinels.primary().await?)?;
        let stream = access.connect().await.map_err(|error| {
            let message = format!(
                "Los Sentinel dicen que el servidor principal es {}:{}, pero desde aquí no se \
                 llega a él: {error}",
                access.host, access.port
            );
            failed(Stage::Network, &message)
        })?;
        let mut stages = Vec::new();
        let mut link = access
            .enter(stream, &mut |stage| stages.push(stage))
            .await?;
        if sentinel::is_primary(&mut link).await? {
            stages.into_iter().for_each(&mut *passed);
            return access.start(link, passed).await;
        }
        sentinel::wait(&mut tries).await?;
    }
}

fn at(stage: Stage) -> impl FnOnce(io::Error) -> (Stage, DbError) {
    move |error| failed(stage, &error.to_string())
}

pub(crate) fn failed(stage: Stage, message: &str) -> (Stage, DbError) {
    let error = DbError::new(ErrorKind::Connect(stage), message, SessionState::Lost);
    (stage, error)
}
