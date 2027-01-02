//! Conexiones guardadas: crear, probar, borrar y abrir una pestaña con ellas.
//!
//! Ningún método espera: devuelven un futuro que se puede atender desde cualquier
//! ejecutor. El trabajo continúa aunque ese futuro se abandone.

use std::{future::pending, panic::resume_unwind, sync::Arc, time::Duration};

use dbv_core::{
    capabilities::Language,
    connector::{
        BoxFuture, Connector, Credentials, DbResult, ObjectKind, Secret, Session, SessionState,
        Stage, Target, TestReport,
    },
    error::{DbError, ErrorKind},
    files::Disk,
    migrate::OtherApp,
    profile::{
        PasswordMode, Profile, ProfileId, ProfileStore, SecretKind, SecretStore, StorageError,
    },
    results::ResultStore,
    tabs::{Journal, SavedTab},
};
use tokio::{runtime::Handle, task::JoinHandle, time::timeout};

use crate::{
    drafts::Drafts, explorer::Explorer, favorites::Favorites, files::Files, history::History,
    import::Importer, journal::Queue, panes::Panes, tab::Tab,
};

/// Tiempo para abrir una conexión, con todas sus etapas.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct Connections {
    runtime: Handle,
    connectors: Arc<[Arc<dyn Connector>]>,
    profiles: Arc<dyn ProfileStore>,
    secrets: Arc<dyn SecretStore>,
    journal: Queue,
    store: Arc<dyn Journal>,
    pub(crate) files: Option<(Queue, Arc<dyn Disk>)>,
    pub(crate) other_app: Option<Arc<dyn OtherApp>>,
    results: Arc<ResultStore>,
}

/// Secretos escritos por el usuario. `None` es que no escribió ese.
#[derive(Debug, Clone, Default)]
pub struct Passwords {
    pub database: Option<Secret>,
    pub tunnel: Option<Secret>,
}

impl Passwords {
    fn get(&self, kind: SecretKind) -> Option<&Secret> {
        match kind {
            SecretKind::Database => self.database.as_ref(),
            SecretKind::Tunnel => self.tunnel.as_ref(),
        }
    }

    /// Busca con `missing` los que no se escribieron.
    fn complete<E>(
        self,
        missing: impl Fn(SecretKind) -> Result<Secret, E>,
    ) -> Result<Credentials, E> {
        let or = |secret: Option<Secret>, kind| secret.map_or_else(|| missing(kind), Ok);
        Ok(Credentials {
            password: or(self.database, SecretKind::Database)?,
            tunnel: or(self.tunnel, SecretKind::Tunnel)?,
        })
    }
}

pub enum Opened {
    Ready(Box<Source>),
    /// Hay que pedir los secretos. Si debían estar guardados, explica por qué no se
    /// pudieron usar.
    NeedsPassword(Option<String>),
}

/// Conexión lista para usar. Cada pestaña y cada explorador abren su propia sesión.
#[derive(Clone)]
pub struct Source {
    runtime: Handle,
    connector: Arc<dyn Connector>,
    target: Target,
    credentials: Credentials,
    production: bool,
    history: History,
    drafts: Drafts,
    favorites: Favorites,
    files: Option<Files>,
    panes: Panes,
    restored: Result<(Vec<SavedTab>, usize), StorageError>,
    results: Arc<ResultStore>,
}

impl Source {
    /// Pestaña que conectará con la primera consulta. Sin `database`, a la de la conexión.
    pub fn tab(&self, database: Option<&str>) -> Tab {
        Tab::open(
            &self.runtime,
            self.connector.clone(),
            self.target_in(database),
            self.credentials.clone(),
            self.results.clone(),
        )
        .with_history(self.history.clone())
    }

    fn target_in(&self, database: Option<&str>) -> Target {
        match database {
            Some(name) => self.target.with_database(name),
            None => self.target.clone(),
        }
    }

    /// Base de datos de la conexión, si para ver otra hace falta conectar de nuevo.
    pub fn database(&self) -> Option<String> {
        self.connector.database(&self.target)
    }

    /// Separa la ruta de un objeto del árbol en su base de datos y lo que entiende una
    /// sesión abierta en ella. La base de datos es `None` si es la de la conexión.
    pub fn locate<'a>(&self, path: &'a [String]) -> (Option<String>, &'a [String]) {
        match (self.database(), path.split_first()) {
            (Some(own), Some((name, rest))) => ((own != *name).then(|| name.clone()), rest),
            _ => (None, path),
        }
    }

    /// Cómo se llama un objeto fuera del árbol. El nombre de una clave incluye sus carpetas.
    pub fn title(&self, path: &[String]) -> String {
        let (_, inside) = self.locate(path);
        match self.connector.syntax().language {
            Language::Redis if !inside.is_empty() => inside.concat(),
            _ => path.last().cloned().unwrap_or_default(),
        }
    }

    /// Sus datos son los de verdad.
    pub fn is_production(&self) -> bool {
        self.production
    }

    /// Consultas que se ejecutaron en sus pestañas.
    pub fn history(&self) -> &History {
        &self.history
    }

    /// Donde se guardan sus pestañas.
    pub fn drafts(&self) -> &Drafts {
        &self.drafts
    }

    /// Consultas guardadas con un nombre.
    pub fn favorites(&self) -> &Favorites {
        &self.favorites
    }

    /// Sus archivos de consultas, si la aplicación puede usar el disco.
    pub fn files(&self) -> Option<&Files> {
        self.files.as_ref()
    }

    /// Tamaño de los paneles.
    pub fn panes(&self) -> &Panes {
        &self.panes
    }

    /// Pestañas que estaban abiertas la última vez y la posición de la última que se
    /// cambió.
    pub fn restored(&self) -> Result<(&[SavedTab], usize), &StorageError> {
        let restored = self.restored.as_ref();
        restored.map(|(tabs, active)| (tabs.as_slice(), *active))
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

    /// Lleva archivos a una base de datos, o a la de la conexión. `None` si el motor no lo admite.
    pub fn importer(&self, database: Option<&str>) -> Option<Importer> {
        Importer::new(
            &self.runtime,
            self.connector.clone(),
            self.target_in(database),
            self.credentials.clone(),
        )
    }

    /// Consulta que lee todas las filas de un objeto, dentro de su base de datos.
    pub fn preview(&self, object: &[String], kind: ObjectKind) -> String {
        self.connector.preview(object, kind)
    }
}

impl Connections {
    pub fn new(
        runtime: Handle,
        connectors: Vec<Arc<dyn Connector>>,
        profiles: Arc<dyn ProfileStore>,
        secrets: Arc<dyn SecretStore>,
        journal: Arc<dyn Journal>,
        results: Arc<ResultStore>,
    ) -> Self {
        Self {
            files: None,
            other_app: None,
            store: journal.clone(),
            journal: Queue::new(&runtime, journal),
            runtime,
            connectors: connectors.into(),
            profiles,
            secrets,
            results,
        }
    }

    /// Cada conexión tendrá una carpeta con archivos de consultas.
    pub fn with_files(mut self, disk: Arc<dyn Disk>) -> Self {
        // Con su propia cola: un disco lento no debe retrasar lo demás.
        let queue = Queue::new(&self.runtime, self.store.clone());
        self.files = Some((queue, disk));
        self
    }

    /// Se podrá traer lo que haya en otra aplicación.
    pub fn with_other_app(mut self, app: Arc<dyn OtherApp>) -> Self {
        self.other_app = Some(app);
        self
    }

    pub fn new_id() -> ProfileId {
        let random = getrandom::u64().expect("el sistema da números aleatorios");
        ProfileId(format!("{random:016x}"))
    }

    pub fn list(&self) -> BoxFuture<'static, Result<Vec<Profile>, StorageError>> {
        self.blocking(|this| this.profiles.list())
    }

    /// Guarda la conexión y sus secretos. Los que falten conservan el valor que
    /// hubiera.
    pub fn save(
        &self,
        profile: Profile,
        passwords: Passwords,
    ) -> BoxFuture<'static, Result<(), StorageError>> {
        self.blocking(move |this| {
            let id = &profile.id;
            let previous = this.previous(id)?;
            let result = this.save_secrets(&profile, &passwords);
            if let Err(error) = result.and_then(|()| this.profiles.save(&profile)) {
                if previous.is_none() {
                    // Que no quede un secreto sin conexión. Ya hay un error que contar.
                    let _ = this.forget(id, profile.saved());
                }
                return Err(error);
            }
            let saved = previous.as_ref().map_or(&[][..], Profile::saved);
            let unused = saved.iter().filter(|kind| !profile.saved().contains(kind));
            this.forget(id, unused)
        })
    }

    pub fn delete(&self, id: ProfileId) -> BoxFuture<'static, Result<(), StorageError>> {
        self.blocking(move |this| {
            let previous = this.previous(&id)?;
            this.profiles.delete(&id)?;
            previous.map_or(Ok(()), |previous| this.forget(&id, previous.saved()))
        })
    }

    /// Prueba una conexión sin guardarla. Los secretos que falten se buscan entre
    /// los guardados.
    pub fn test(
        &self,
        profile: Profile,
        passwords: Passwords,
    ) -> BoxFuture<'static, Result<TestReport, StorageError>> {
        let connector = self.connector(&profile.engine);
        let id = profile.id.clone();
        let saved = profile.saved();
        let credentials = self.blocking(move |this| {
            passwords.complete(|kind| match saved.contains(&kind) {
                true => Ok(this.secrets.get(&id, kind)?.unwrap_or_default()),
                false => Ok(Secret::default()),
            })
        });
        self.spawn(async move {
            let connector = connector?;
            let credentials = credentials.await?;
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
        passwords: Passwords,
    ) -> BoxFuture<'static, Result<Opened, StorageError>> {
        let opened = self.blocking(move |this| {
            let connector = this.connector(&profile.engine)?;
            // El error es el motivo para pedirlas.
            let credentials = passwords.complete(|kind| {
                if !profile.needs().contains(&kind) {
                    return Ok(Secret::default());
                }
                if profile.password == PasswordMode::Ask {
                    return Err(None);
                }
                match this.secrets.get(&profile.id, kind) {
                    Ok(Some(secret)) => Ok(secret),
                    Ok(None) => Err(Some("La contraseña ya no está en el llavero.".into())),
                    Err(error) => Err(Some(error.0)),
                }
            });
            let files = this.files_of(&profile, connector.syntax().language);
            Ok(match credentials {
                Err(reason) => Opened::NeedsPassword(reason),
                Ok(credentials) => Opened::Ready(Box::new(Source {
                    runtime: this.runtime.clone(),
                    target: profile.target,
                    credentials,
                    production: profile.production,
                    history: History::new(
                        this.journal.clone(),
                        profile.id.clone(),
                        profile.history,
                    ),
                    favorites: Favorites::new(
                        this.journal.clone(),
                        profile.id.clone(),
                        connector.syntax(),
                    ),
                    files,
                    drafts: Drafts::new(this.journal.clone(), profile.id, connector.syntax()),
                    panes: Panes::new(this.journal.clone()),
                    restored: Ok(Default::default()),
                    connector,
                    results: this.results.clone(),
                })),
            })
        });
        self.spawn(async move {
            let mut opened = opened.await?;
            if let Opened::Ready(source) = &mut opened {
                source.restored = source.drafts.load().await;
                source.panes.load().await;
            }
            Ok(opened)
        })
    }

    /// Recuerda una preferencia. No avisa si no se puede guardar.
    pub fn save_setting(&self, name: &'static str, value: String) {
        self.journal.send(move |store| {
            let _ = store.save_setting(name, &value);
        });
    }

    /// Espera a que se guarde lo que está en la cola, antes de cerrar la aplicación.
    pub fn flush(&self) -> BoxFuture<'static, ()> {
        let flushed = self.journal.ask(|_| Ok(()));
        Box::pin(async move { drop(flushed.await) })
    }

    /// Los archivos de una conexión, si la aplicación puede usar el disco.
    pub(crate) fn files_of(&self, profile: &Profile, language: Language) -> Option<Files> {
        let (queue, disk) = self.files.as_ref()?;
        let (id, name) = (profile.id.clone(), profile.name.clone());
        Some(Files::new(queue.clone(), disk.clone(), id, name, language))
    }

    pub(crate) fn connector(&self, engine: &str) -> Result<Arc<dyn Connector>, StorageError> {
        let found = self.connectors.iter().find(|c| c.id() == engine);
        found
            .cloned()
            .ok_or_else(|| StorageError(format!("Esta versión no incluye el motor «{engine}».")))
    }

    fn previous(&self, id: &ProfileId) -> Result<Option<Profile>, StorageError> {
        let profiles = self.profiles.list()?;
        Ok(profiles.into_iter().find(|profile| profile.id == *id))
    }

    fn save_secrets(&self, profile: &Profile, passwords: &Passwords) -> Result<(), StorageError> {
        for kind in profile.saved() {
            if let Some(secret) = passwords.get(*kind) {
                self.secrets.set(&profile.id, *kind, secret)?;
            }
        }
        Ok(())
    }

    fn forget<'a>(
        &self,
        id: &ProfileId,
        kinds: impl IntoIterator<Item = &'a SecretKind>,
    ) -> Result<(), StorageError> {
        kinds.into_iter().try_for_each(|kind| {
            self.secrets.delete(id, *kind).map_err(|error| {
                StorageError(format!("La contraseña sigue en el llavero. {error}"))
            })
        })
    }

    pub(crate) fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Self) -> T + Send + 'static,
    ) -> BoxFuture<'static, T> {
        let this = self.clone();
        let task = self.runtime.spawn_blocking(move || work(&this));
        Box::pin(finished(task))
    }

    pub(crate) fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> BoxFuture<'static, T> {
        let task = self.runtime.spawn(work);
        Box::pin(finished(task))
    }
}

/// Una tarea solo se cancela al cerrar la aplicación. Entonces ya no hay nadie a quien
/// contestar, así que no termina nunca.
pub(crate) async fn finished<T>(task: JoinHandle<T>) -> T {
    match task.await {
        Ok(value) => value,
        Err(error) if error.is_panic() => resume_unwind(error.into_panic()),
        Err(_) => pending().await,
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
