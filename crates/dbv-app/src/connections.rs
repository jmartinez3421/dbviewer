//! Conexiones guardadas: crear, probar, borrar y abrir una pestaña con ellas.
//!
//! Ningún método espera: devuelven un futuro que se puede atender desde cualquier
//! ejecutor. El trabajo continúa aunque ese futuro se abandone.

use std::{sync::Arc, time::Duration};

use dbv_core::{
    connector::{
        BoxFuture, Connector, Credentials, DbResult, Secret, Session, SessionState, Stage, Target,
        TestReport,
    },
    error::{DbError, ErrorKind},
    profile::{PasswordMode, Profile, ProfileId, ProfileStore, SecretStore, StorageError},
    results::ResultStore,
};
use tokio::{runtime::Handle, time::timeout};

use crate::{explorer::Explorer, tab::Tab};

/// Tiempo para abrir una conexión, con todas sus etapas.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct Connections {
    runtime: Handle,
    connectors: Arc<[Arc<dyn Connector>]>,
    profiles: Arc<dyn ProfileStore>,
    secrets: Arc<dyn SecretStore>,
    results: Arc<ResultStore>,
}

pub enum Opened {
    Ready(Box<Source>),
    /// Hay que pedirla. Si debía estar guardada, explica por qué no se pudo usar.
    NeedsPassword(Option<String>),
}

/// Conexión lista para usar. Cada pestaña y cada explorador abren su propia sesión.
#[derive(Clone)]
pub struct Source {
    runtime: Handle,
    connector: Arc<dyn Connector>,
    target: Target,
    credentials: Credentials,
    results: Arc<ResultStore>,
}

impl Source {
    /// Pestaña que conectará con la primera consulta.
    pub fn tab(&self) -> Tab {
        Tab::open(
            &self.runtime,
            self.connector.clone(),
            self.target.clone(),
            self.credentials.clone(),
            self.results.clone(),
        )
    }

    /// Conecta y lee el primer nivel de objetos.
    pub fn explorer(&self) -> Explorer {
        Explorer::open(
            &self.runtime,
            self.connector.clone(),
            self.target.clone(),
            self.credentials.clone(),
        )
    }

    /// Consulta que lee todas las filas de un objeto.
    pub fn preview(&self, object: &[String]) -> String {
        self.connector.preview(object)
    }
}

impl Connections {
    pub fn new(
        runtime: Handle,
        connectors: Vec<Arc<dyn Connector>>,
        profiles: Arc<dyn ProfileStore>,
        secrets: Arc<dyn SecretStore>,
        results: Arc<ResultStore>,
    ) -> Self {
        Self {
            runtime,
            connectors: connectors.into(),
            profiles,
            secrets,
            results,
        }
    }

    pub fn new_id() -> ProfileId {
        let random = getrandom::u64().expect("el sistema da números aleatorios");
        ProfileId(format!("{random:016x}"))
    }

    pub fn list(&self) -> BoxFuture<'static, Result<Vec<Profile>, StorageError>> {
        self.blocking(|this| this.profiles.list())
    }

    /// Guarda la conexión y su contraseña. `None` conserva la que hubiera.
    pub fn save(
        &self,
        profile: Profile,
        password: Option<Secret>,
    ) -> BoxFuture<'static, Result<(), StorageError>> {
        self.blocking(move |this| {
            let id = &profile.id;
            let previous = this.previous(id)?;
            let keep = profile.password == PasswordMode::Saved;
            if let Some(password) = password.filter(|_| keep) {
                this.secrets.set(id, &password)?;
            }
            if let Err(error) = this.profiles.save(&profile) {
                if previous.is_none() {
                    // Que no quede un secreto sin conexión. Ya hay un error que contar.
                    let _ = this.secrets.delete(id);
                }
                return Err(error);
            }
            match previous {
                Some(previous) if !keep => this.forget_secret(&previous),
                _ => Ok(()),
            }
        })
    }

    pub fn delete(&self, id: ProfileId) -> BoxFuture<'static, Result<(), StorageError>> {
        self.blocking(move |this| {
            let previous = this.previous(&id)?;
            this.profiles.delete(&id)?;
            previous.map_or(Ok(()), |previous| this.forget_secret(&previous))
        })
    }

    /// Prueba una conexión sin guardarla. Sin `password` usa la guardada.
    pub fn test(
        &self,
        profile: Profile,
        password: Option<Secret>,
    ) -> BoxFuture<'static, Result<TestReport, StorageError>> {
        let connector = self.connector(&profile.engine);
        let saved = password.is_none() && profile.password == PasswordMode::Saved;
        let id = profile.id.clone();
        let secret = self.blocking(move |this| match saved {
            true => this.secrets.get(&id),
            false => Ok(password),
        });
        self.spawn(async move {
            let connector = connector?;
            let credentials = credentials(secret.await?.unwrap_or_default());
            let report = connector.test(&profile.target, &credentials);
            let report = timeout(CONNECT_TIMEOUT, report).await;
            Ok(report.unwrap_or_else(|_| TestReport {
                stages: vec![(Stage::Network, Err(connect_timed_out()))],
            }))
        })
    }

    /// Reúne lo necesario para usar una conexión. Todavía no conecta.
    pub fn open(
        &self,
        profile: Profile,
        password: Option<Secret>,
    ) -> BoxFuture<'static, Result<Opened, StorageError>> {
        self.blocking(move |this| {
            let connector = this.connector(&profile.engine)?;
            let password = match (password, profile.password) {
                (Some(password), _) => password,
                (None, PasswordMode::Ask) => return Ok(Opened::NeedsPassword(None)),
                (None, PasswordMode::Saved) => match this.secrets.get(&profile.id) {
                    Ok(Some(password)) => password,
                    Ok(None) => {
                        let reason = "La contraseña ya no está en el llavero.";
                        return Ok(Opened::NeedsPassword(Some(reason.into())));
                    }
                    Err(error) => return Ok(Opened::NeedsPassword(Some(error.0))),
                },
            };
            Ok(Opened::Ready(Box::new(Source {
                runtime: this.runtime.clone(),
                connector,
                target: profile.target,
                credentials: credentials(password),
                results: this.results.clone(),
            })))
        })
    }

    fn connector(&self, engine: &str) -> Result<Arc<dyn Connector>, StorageError> {
        let found = self.connectors.iter().find(|c| c.id() == engine);
        found
            .cloned()
            .ok_or_else(|| StorageError(format!("Esta versión no incluye el motor «{engine}».")))
    }

    fn previous(&self, id: &ProfileId) -> Result<Option<Profile>, StorageError> {
        let profiles = self.profiles.list()?;
        Ok(profiles.into_iter().find(|profile| profile.id == *id))
    }

    fn forget_secret(&self, previous: &Profile) -> Result<(), StorageError> {
        if previous.password == PasswordMode::Ask {
            return Ok(());
        }
        self.secrets
            .delete(&previous.id)
            .map_err(|error| StorageError(format!("La contraseña sigue en el llavero. {error}")))
    }

    fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Self) -> T + Send + 'static,
    ) -> BoxFuture<'static, T> {
        let this = self.clone();
        let task = self.runtime.spawn_blocking(move || work(&this));
        Box::pin(async move { task.await.expect("la tarea no se cancela") })
    }

    fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> BoxFuture<'static, T> {
        let task = self.runtime.spawn(work);
        Box::pin(async move { task.await.expect("la tarea no se cancela") })
    }
}

fn credentials(password: Secret) -> Credentials {
    Credentials {
        password,
        tunnel: Secret::default(),
    }
}

pub(crate) async fn connect(
    connector: &dyn Connector,
    target: &Target,
    credentials: &Credentials,
) -> DbResult<Box<dyn Session>> {
    let opened = timeout(CONNECT_TIMEOUT, connector.open(target, credentials)).await;
    opened.unwrap_or_else(|_| Err(connect_timed_out()))
}

pub(crate) fn connect_timed_out() -> DbError {
    DbError::new(
        ErrorKind::Connect(Stage::Network),
        format!(
            "El servidor no respondió en {} segundos.",
            CONNECT_TIMEOUT.as_secs()
        ),
        SessionState::Lost,
    )
}
