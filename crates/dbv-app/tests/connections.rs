//! Conexiones guardadas, con almacenes en memoria y el conector simulado.

use std::{sync::Arc, time::Duration};

use dbv_app::{
    connections::{Connections, Opened},
    tab::{Outcome, Phase},
};
use dbv_core::{
    connector::{
        BoxFuture, Connector, Credentials, DbResult, Secret, Session, SessionState, Stage, Target,
        TestReport,
    },
    error::{DbError, ErrorKind},
    page::Page,
    profile::{PasswordMode, Profile, ProfileStore as _},
    results::{Limits, ResultStore, Spill, SpillFactory, SpillRef, StoreError},
};
use dbv_driver_mock::{
    MockConnector, Profile as Engine,
    memory::{MemoryProfiles, MemorySecrets},
};
use tokio::runtime::Handle;

/// Solo acepta la contraseña «clave».
struct Strict(MockConnector);

fn rejected() -> DbError {
    let kind = ErrorKind::Connect(Stage::Authentication);
    DbError::new(kind, "Contraseña incorrecta.", SessionState::Lost)
}

impl Connector for Strict {
    fn id(&self) -> &'static str {
        "strict"
    }

    fn preview(&self, object: &[String]) -> String {
        self.0.preview(object)
    }

    fn test<'a>(&'a self, t: &'a Target, c: &'a Credentials) -> BoxFuture<'a, TestReport> {
        if c.password.expose() == "clave" {
            return self.0.test(t, c);
        }
        let stages = vec![(Stage::Authentication, Err(rejected()))];
        Box::pin(async { TestReport { stages } })
    }

    fn open<'a>(
        &'a self,
        target: &'a Target,
        credentials: &'a Credentials,
    ) -> BoxFuture<'a, DbResult<Box<dyn Session>>> {
        if credentials.password.expose() == "clave" {
            return self.0.open(target, credentials);
        }
        Box::pin(async { Err(rejected()) })
    }
}

struct NoDisk;

impl SpillFactory for NoDisk {
    fn create(&self) -> Result<Box<dyn Spill>, StoreError> {
        Err(StoreError::DiskLimit)
    }
}

impl Spill for NoDisk {
    fn write(&self, _: &Page) -> Result<SpillRef, StoreError> {
        Err(StoreError::DiskLimit)
    }

    fn read(&self, _: SpillRef) -> Result<Page, StoreError> {
        Err(StoreError::DiskLimit)
    }
}

struct Fixture {
    connections: Connections,
    profiles: Arc<MemoryProfiles>,
    secrets: Arc<MemorySecrets>,
}

fn fixture_with(latency: Duration) -> Fixture {
    let profiles = Arc::new(MemoryProfiles::default());
    let secrets = Arc::new(MemorySecrets::default());
    let engine = MockConnector::new(Engine::Relational).with_latency(latency);
    let connections = Connections::new(
        Handle::current(),
        vec![Arc::new(Strict(engine))],
        profiles.clone(),
        secrets.clone(),
        Arc::new(ResultStore::new(Limits::default(), Box::new(NoDisk))),
    );
    Fixture {
        connections,
        profiles,
        secrets,
    }
}

fn fixture() -> Fixture {
    fixture_with(Duration::ZERO)
}

fn profile(password: PasswordMode) -> Profile {
    Profile {
        id: Connections::new_id(),
        name: "ventas".into(),
        engine: "strict".into(),
        target: Target::default(),
        password,
    }
}

fn secret(text: &str) -> Option<Secret> {
    Some(Secret::new(text))
}

/// Ejecuta una consulta y devuelve si la contraseña sirvió.
async fn works(opened: Opened) -> bool {
    let Opened::Ready(source) = opened else {
        panic!("pidió la contraseña");
    };
    let tab = source.tab();
    assert!(tab.run("rows 1"));
    let mut changes = tab.changes();
    let done = changes
        .wait_for(|snapshot| matches!(snapshot.phase, Phase::Finished(_)))
        .await
        .unwrap();
    matches!(done.phase, Phase::Finished(Outcome::Done { .. }))
}

#[tokio::test]
async fn a_saved_connection_opens_without_asking() {
    let f = fixture();
    let profile = profile(PasswordMode::Saved);
    f.connections
        .save(profile.clone(), secret("clave"))
        .await
        .unwrap();
    let listed = f.connections.list().await.unwrap();
    assert_eq!(listed, std::slice::from_ref(&profile));
    assert!(works(f.connections.open(profile, None).await.unwrap()).await);
}

#[tokio::test]
async fn editing_without_a_password_keeps_it() {
    let f = fixture();
    let mut profile = profile(PasswordMode::Saved);
    let save = |profile: &Profile, password| f.connections.save(profile.clone(), password);
    save(&profile, secret("clave")).await.unwrap();
    profile.name = "compras".into();
    save(&profile, None).await.unwrap();
    assert!(works(f.connections.open(profile, None).await.unwrap()).await);
}

#[tokio::test]
async fn a_password_that_is_not_saved_is_asked_every_time() {
    let f = fixture();
    let profile = profile(PasswordMode::Ask);
    let save = f.connections.save(profile.clone(), secret("clave"));
    save.await.unwrap();
    assert!(f.secrets.is_empty());
    let open = |password| f.connections.open(profile.clone(), password);
    assert!(matches!(
        open(None).await.unwrap(),
        Opened::NeedsPassword(None)
    ));
    assert!(works(open(secret("clave")).await.unwrap()).await);
    assert!(!works(open(secret("otra")).await.unwrap()).await);
}

#[tokio::test]
async fn no_secret_outlives_its_connection() {
    let f = fixture();
    let mut profile = profile(PasswordMode::Saved);
    let save = |profile: &Profile, password| f.connections.save(profile.clone(), password);
    save(&profile, secret("clave")).await.unwrap();
    profile.password = PasswordMode::Ask;
    save(&profile, None).await.unwrap();
    assert!(f.secrets.is_empty());

    profile.password = PasswordMode::Saved;
    save(&profile, secret("clave")).await.unwrap();
    assert_eq!(f.secrets.len(), 1);
    f.connections.delete(profile.id).await.unwrap();
    assert!(f.secrets.is_empty());
    assert!(f.profiles.list().unwrap().is_empty());
}

#[tokio::test]
async fn a_locked_keychain_saves_nothing_and_opening_asks() {
    let f = fixture();
    let profile = profile(PasswordMode::Saved);
    let save = || f.connections.save(profile.clone(), secret("clave"));
    f.secrets.set_locked(true);
    assert!(save().await.is_err());
    assert!(f.profiles.list().unwrap().is_empty());

    f.secrets.set_locked(false);
    save().await.unwrap();
    f.secrets.set_locked(true);
    let opened = f.connections.open(profile.clone(), None).await.unwrap();
    assert!(matches!(opened, Opened::NeedsPassword(Some(_))));
}

#[tokio::test]
async fn a_connection_can_be_tested_before_saving() {
    let f = fixture();
    let profile = profile(PasswordMode::Saved);
    let test = |password| f.connections.test(profile.clone(), password);
    assert!(test(secret("clave")).await.unwrap().is_ok());
    assert!(!test(secret("otra")).await.unwrap().is_ok());
    assert!(f.secrets.is_empty());
    let save = f.connections.save(profile.clone(), secret("clave"));
    save.await.unwrap();
    assert!(test(None).await.unwrap().is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_test_does_not_wait_forever() {
    let f = fixture_with(Duration::from_secs(3600));
    let test = f
        .connections
        .test(profile(PasswordMode::Ask), secret("clave"));
    assert!(!test.await.unwrap().is_ok());
}

#[tokio::test]
async fn an_unknown_engine_is_an_error() {
    let f = fixture();
    let mut profile = profile(PasswordMode::Ask);
    profile.engine = "oracle".into();
    let opened = f.connections.open(profile, secret("clave")).await;
    assert!(opened.is_err_and(|error| error.0.contains("oracle")));
}
