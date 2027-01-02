//! Conexiones guardadas, con almacenes en memoria y el conector simulado.

use std::{sync::Arc, time::Duration};

use dbv_app::{
    connections::{Connections, Opened, Passwords},
    drafts::Drafts,
    tab::{Outcome, Phase, Snapshot},
};
use dbv_core::{
    capabilities::Syntax,
    connector::{
        BoxFuture, Connector, Credentials, DbResult, ObjectKind, Secret, Session, SessionState,
        Stage, Target, TestReport, Tunnel, TunnelAuth,
    },
    error::{DbError, ErrorKind},
    favorites::{Favorite, Naming},
    history::Ending,
    page::Page,
    profile::{PasswordMode, Profile, ProfileStore as _},
    results::{Limits, ResultStore, Spill, SpillFactory, SpillRef, StoreError},
    tabs::SavedTab,
};
use dbv_driver_mock::{
    MockConnector, Profile as Engine,
    memory::{MemoryJournal, MemoryProfiles, MemorySecrets},
};
use tokio::runtime::Handle;

/// Solo acepta la contraseña «clave» y, con túnel, también la frase «paso».
struct Strict(MockConnector);

fn accepts(target: &Target, credentials: &Credentials) -> bool {
    let tunnel = target.tunnel.is_none() || credentials.tunnel.expose() == "paso";
    tunnel && credentials.password.expose() == "clave"
}

fn rejected() -> DbError {
    let kind = ErrorKind::Connect(Stage::Authentication);
    DbError::new(kind, "Contraseña incorrecta.", SessionState::Lost)
}

impl Connector for Strict {
    fn id(&self) -> &'static str {
        "strict"
    }

    fn syntax(&self) -> Syntax {
        Syntax::default()
    }

    fn preview(&self, object: &[String], kind: ObjectKind) -> String {
        self.0.preview(object, kind)
    }

    fn namespace(&self, target: &Target) -> Vec<String> {
        self.0.namespace(target)
    }

    fn test<'a>(&'a self, t: &'a Target, c: &'a Credentials) -> BoxFuture<'a, TestReport> {
        if accepts(t, c) {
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
        if accepts(target, credentials) {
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
        Arc::new(MemoryJournal::default()),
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
        target: Target {
            user: "ana".into(),
            ..Target::default()
        },
        password,
        history: true,
        production: false,
        color: None,
    }
}

fn secret(text: &str) -> Passwords {
    Passwords {
        database: Some(Secret::new(text)),
        tunnel: None,
    }
}

fn both(database: &str, tunnel: &str) -> Passwords {
    Passwords {
        tunnel: Some(Secret::new(tunnel)),
        ..secret(database)
    }
}

fn nothing() -> Passwords {
    Passwords::default()
}

fn tunnelled(password: PasswordMode, auth: TunnelAuth) -> Profile {
    let mut profile = profile(password);
    profile.target.tunnel = Some(Tunnel {
        host: "salto".into(),
        port: 22,
        user: "ana".into(),
        auth,
        known_hosts: None,
    });
    profile
}

/// Ejecuta una consulta y devuelve si la contraseña sirvió.
async fn works(opened: Opened) -> bool {
    let Opened::Ready(source) = opened else {
        panic!("pidió la contraseña");
    };
    let tab = source.tab(None);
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
    assert!(works(f.connections.open(profile, nothing()).await.unwrap()).await);
}

#[tokio::test]
async fn editing_without_a_password_keeps_it() {
    let f = fixture();
    let mut profile = profile(PasswordMode::Saved);
    let save = |profile: &Profile, password| f.connections.save(profile.clone(), password);
    save(&profile, secret("clave")).await.unwrap();
    profile.name = "compras".into();
    save(&profile, nothing()).await.unwrap();
    assert!(works(f.connections.open(profile, nothing()).await.unwrap()).await);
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
        open(nothing()).await.unwrap(),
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
    save(&profile, nothing()).await.unwrap();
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
    let opened = f
        .connections
        .open(profile.clone(), nothing())
        .await
        .unwrap();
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
    assert!(test(nothing()).await.unwrap().is_ok());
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

#[tokio::test]
async fn the_tunnel_secret_is_saved_apart_and_kept_when_editing() {
    let f = fixture();
    let mut profile = tunnelled(PasswordMode::Saved, TunnelAuth::Key("clave".into()));
    let save = |profile: &Profile, passwords| f.connections.save(profile.clone(), passwords);
    save(&profile, both("clave", "paso")).await.unwrap();
    assert_eq!(f.secrets.len(), 2);
    profile.name = "compras".into();
    save(&profile, nothing()).await.unwrap();
    let open = || f.connections.open(profile.clone(), nothing());
    assert!(works(open().await.unwrap()).await);
}

#[tokio::test]
async fn a_tunnel_secret_that_is_no_longer_needed_is_forgotten() {
    let f = fixture();
    let mut profile = tunnelled(PasswordMode::Saved, TunnelAuth::Password);
    let save = |profile: &Profile, passwords| f.connections.save(profile.clone(), passwords);
    save(&profile, both("clave", "paso")).await.unwrap();
    profile.target.tunnel.as_mut().unwrap().auth = TunnelAuth::Agent;
    save(&profile, nothing()).await.unwrap();
    assert_eq!(f.secrets.len(), 1);

    profile.target.tunnel.as_mut().unwrap().auth = TunnelAuth::Password;
    save(&profile, both("clave", "paso")).await.unwrap();
    f.connections.delete(profile.id).await.unwrap();
    assert!(f.secrets.is_empty());
}

#[tokio::test]
async fn the_tunnel_secret_is_asked_too() {
    let f = fixture();
    let profile = tunnelled(PasswordMode::Ask, TunnelAuth::Password);
    let open = |passwords| f.connections.open(profile.clone(), passwords);
    assert!(matches!(
        open(secret("clave")).await.unwrap(),
        Opened::NeedsPassword(None)
    ));
    assert!(works(open(both("clave", "paso")).await.unwrap()).await);
    let test = f.connections.test(profile.clone(), both("clave", "paso"));
    assert!(test.await.unwrap().is_ok());
}

#[tokio::test]
async fn what_runs_is_remembered_except_passwords() {
    let f = fixture();
    let profile = profile(PasswordMode::Ask);
    let opened = f.connections.open(profile, secret("clave"));
    let Opened::Ready(source) = opened.await.unwrap() else {
        panic!("pidió la contraseña");
    };
    let tab = source.tab(None);
    let run = async |source: &str, statements: &[&str]| {
        let statements = statements.iter().map(|text| (*text).to_owned());
        assert!(tab.run_script(source, statements.collect()));
        let mut changes = tab.changes();
        let done = |snapshot: &Snapshot| matches!(snapshot.phase, Phase::Finished(_));
        changes.wait_for(done).await.unwrap();
    };
    run("rows 1; rows 2;", &["rows 1", "rows 2"]).await;
    let secret = "create user ana identified by 'x'";
    run("rows 1; create user…", &["rows 1", secret]).await;
    run("nada", &["nada"]).await;
    let found = source.history().search("").await.unwrap();
    let found: Vec<_> = found
        .iter()
        .map(|past| (past.text.as_str(), past.ending.map(|(ending, _)| ending)))
        .collect();
    let expected = [
        ("nada", Some(Ending::Failed)),
        ("rows 1; rows 2;", Some(Ending::Done)),
    ];
    assert_eq!(found, expected);
}

#[test]
fn closing_the_application_does_not_break_what_is_waiting() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let f = {
        let _inside = runtime.enter();
        fixture()
    };
    runtime.shutdown_background();
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(f.connections.list().as_mut().poll(&mut cx).is_pending());
    let mut test = f.connections.test(profile(PasswordMode::Ask), nothing());
    assert!(test.as_mut().poll(&mut cx).is_pending());
}

#[tokio::test]
async fn open_tabs_come_back_without_passwords() {
    let f = fixture();
    let profile = profile(PasswordMode::Ask);
    let open = async || {
        let opened = f.connections.open(profile.clone(), secret("clave")).await;
        match opened.unwrap() {
            Opened::Ready(source) => source,
            Opened::NeedsPassword(_) => panic!("pidió la contraseña"),
        }
    };
    let source = open().await;
    assert_eq!(source.restored().unwrap().0, []);
    let text = "rows 1;\nset password = 'reservada'";
    let tab = SavedTab {
        key: Drafts::new_key(),
        title: "Consulta".into(),
        text: text.into(),
        database: None,
        file: None,
    };
    // No hace falta esperar: lo que se abra después ya lo ve.
    drop(source.drafts().save(tab.clone()));
    let again = open().await;
    let (restored, _) = again.restored().unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].key, tab.key);
    assert!(restored[0].text.starts_with("rows 1;\n--"));
    assert!(!restored[0].text.contains("reservada"));

    drop(source.drafts().close(&tab.key));
    assert_eq!(open().await.restored().unwrap().0, []);
    let reopened = source.drafts().reopen().await.unwrap();
    assert_eq!(reopened.unwrap().key, tab.key);
}

#[tokio::test]
async fn a_favorite_needs_a_name_and_has_no_passwords() {
    let f = fixture();
    let opened = f
        .connections
        .open(profile(PasswordMode::Ask), secret("clave"));
    let Opened::Ready(source) = opened.await.unwrap() else {
        panic!("pidió la contraseña");
    };
    let favorites = source.favorites();
    for (name, text, reason) in [
        (" ", "rows 1", "nombre"),
        ("uno", " \n", "vacía"),
        ("uno", "rows 1;\nset password = 'reservada'", "contraseña"),
    ] {
        let error = favorites.save(name, text, true).await.unwrap_err();
        assert!(error.0.contains(reason), "{}", error.0);
    }
    let saved = favorites.save(" uno ", "rows 1", false).await;
    assert_eq!(saved.unwrap(), Naming::Done);
    let again = favorites.save("uno", "rows 2", false).await;
    assert_eq!(again.unwrap(), Naming::Taken);
    assert!(favorites.rename("uno", "").await.is_err());
    let renamed = favorites.rename("uno", "dos").await;
    assert_eq!(renamed.unwrap(), Naming::Done);
    let expected = Favorite {
        name: "dos".into(),
        text: "rows 1".into(),
    };
    assert_eq!(favorites.list().await.unwrap(), [expected]);
    favorites.delete("dos").await.unwrap();
    assert!(favorites.list().await.unwrap().is_empty());
}
