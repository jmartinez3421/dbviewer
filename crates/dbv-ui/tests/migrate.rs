//! Traer las conexiones y los scripts de otra aplicación.

mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use common::Fixture;
use dbv_app::connections::Connections;
use dbv_core::{
    capabilities::{Language, Syntax},
    connector::{Secret, Target},
    files::FolderStore as _,
    migrate::{Found, FoundConnection, OtherApp, Script},
    profile::{PasswordMode, ProfileStore as _, SecretKind, SecretStore as _, StorageError},
    results::Limits,
    tabs::TabStore as _,
};
use dbv_driver_mock::{MockConnector, Profile as Engine, memory::MemorySecrets};
use dbv_storage::{files::LocalDisk, workspace::Workspace};
use dbv_ui::shell::{self, Shell};
use gpui_kit::{AppContext as _, TestAppContext};

/// Encuentra siempre lo mismo, salvo en una carpeta.
struct Other(Option<PathBuf>);

fn script(path: &str, text: &str, database: &str) -> Script {
    Script {
        path: path.into(),
        text: text.into(),
        database: Some(database.into()),
    }
}

fn connection(name: &str, host: &str) -> FoundConnection {
    FoundConnection {
        name: name.into(),
        engine: "mock".into(),
        target: Target {
            host: host.into(),
            port: 5432,
            user: "ana".into(),
            database: "tienda".into(),
            ..Target::default()
        },
        production: false,
        color: None,
        password: None,
        tunnel: None,
        scripts: Vec::new(),
        warnings: Vec::new(),
    }
}

impl OtherApp for Other {
    fn locate(&self) -> Option<PathBuf> {
        self.0.clone()
    }

    fn read(&self, folder: &Path) -> Result<Found, StorageError> {
        if folder.ends_with("vacía") {
            return Err(StorageError("Aquí no hay nada.".into()));
        }
        let ventas = FoundConnection {
            password: Some(Secret::new("clave")),
            scripts: vec![
                script("informes/año.sql", "rows 3", "archivo"),
                script("uno.sql", "rows 1", "tienda"),
            ],
            ..connection("Ventas", "a")
        };
        Ok(Found {
            source: folder.to_owned(),
            connections: vec![ventas, connection("Sin clave", "b")],
            unsupported: vec![("Nóminas".into(), "SQL Server".into())],
            loose: vec![script("sueldos.sql", "select 1", "rrhh")],
            problems: Vec::new(),
        })
    }
}

struct Place {
    directory: tempfile::TempDir,
    workspace: Arc<Workspace>,
    secrets: Arc<MemorySecrets>,
}

impl Place {
    fn new() -> Self {
        Self {
            directory: tempfile::tempdir().unwrap(),
            workspace: Arc::new(Workspace::in_memory()),
            secrets: Arc::default(),
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.directory.path().join("Ferroquery").join(path)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap_or_default()
    }

    fn open<'a>(&self, cx: &'a mut TestAppContext, other: Option<&str>) -> Fixture<'a> {
        self.open_with(cx, other, Syntax::default())
    }

    fn open_with<'a>(
        &self,
        cx: &'a mut TestAppContext,
        other: Option<&str>,
        syntax: Syntax,
    ) -> Fixture<'a> {
        let engine = MockConnector::new(Engine::Relational).with_syntax(syntax);
        let engine = engine.with_tables(0).with_databases(&["archivo", "tienda"]);
        common::open(cx, |runtime, window, cx| {
            let connections = Connections::new(
                runtime.clone(),
                vec![Arc::new(engine)],
                self.workspace.clone(),
                self.secrets.clone(),
                self.workspace.clone(),
                common::results(Limits::default()),
            )
            .with_files(Arc::new(LocalDisk::new(self.path(""))))
            .with_other_app(Arc::new(Other(other.map(PathBuf::from))));
            let shell = cx.new(|cx| Shell::new(connections, None, cx));
            shell::guard(&shell, window, cx);
            shell
        })
    }
}

#[gpui_kit::test]
fn everything_found_is_imported_once(cx: &mut TestAppContext) {
    let place = Place::new();
    // Otra aplicación dejó ahí un archivo con el mismo nombre.
    fs::create_dir_all(place.path("Ventas")).unwrap();
    fs::write(place.path("Ventas/uno.sql"), "mío").unwrap();
    let mut f = place.open(cx, Some("/otra"));
    f.wait("la lista", |f| f.exists("migrate"));
    f.click("migrate");
    f.wait("lo encontrado", |f| f.exists(("found", 1_usize)));
    assert!(f.exists("unsupported"));
    assert!(f.checked(("choose", 0_usize)) && f.checked(("choose", 1_usize)));
    f.click("import");
    f.wait("el resultado", |f| f.exists("imported"));
    assert!(!f.exists("failures"));

    let saved = place.workspace.list().unwrap();
    let [without, ventas] = &saved[..] else {
        panic!("{saved:?}");
    };
    assert_eq!(
        (ventas.name.as_str(), ventas.password),
        ("Ventas", PasswordMode::Saved)
    );
    let secret = place.secrets.get(&ventas.id, SecretKind::Database).unwrap();
    assert_eq!(secret.unwrap().expose(), "clave");
    assert_eq!(without.password, PasswordMode::Ask);
    assert_eq!(place.read("Ventas/informes/año.sql"), "rows 3");
    assert_eq!(place.read("Ventas/uno.sql"), "mío");
    assert_eq!(place.read("Ventas/uno 2.sql"), "rows 1");
    assert_eq!(place.read("Scripts de DBeaver/sueldos.sql"), "select 1");
    let databases = place.workspace.folder(&ventas.id).unwrap().databases;
    assert_eq!(databases["informes/año.sql"], "archivo");

    // La segunda vez no propone repetirlas.
    let ventas = ventas.id.clone();
    f.click("leave");
    f.wait("la lista", |f| f.exists(("open", 1_usize)));
    f.click("migrate");
    f.wait("lo encontrado", |f| f.exists(("found", 1_usize)));
    assert!(!f.checked(("choose", 0_usize)) && !f.checked(("choose", 1_usize)));
    f.click("leave");

    // Cada script se abre en la base de datos en la que se usaba.
    f.wait("la lista", |f| f.exists(("open", 1_usize)));
    f.click(("open", 1_usize));
    f.wait("el panel", |f| f.exists("side-files"));
    f.click("side-files");
    f.wait("los archivos", |f| f.exists(("file", 2_usize)));
    f.click(("file", 0_usize));
    f.wait("la carpeta abierta", |f| f.exists(("file", 3_usize)));
    f.click(("file", 1_usize));
    f.wait("su pestaña", |f| f.label("database").ends_with("archivo"));
    f.wait("guardarla", |_| {
        let (tabs, _) = place.workspace.open_tabs(&ventas).unwrap();
        let mut places = tabs.iter().map(|tab| tab.database.as_deref());
        places.any(|name| name == Some("archivo"))
    });
}

#[gpui_kit::test]
fn what_is_not_chosen_is_left_out(cx: &mut TestAppContext) {
    let place = Place::new();
    let mut f = place.open(cx, None);
    f.wait("la lista", |f| f.exists("migrate"));
    f.click("migrate");
    f.wait("el aviso", |f| f.exists("nothing"));
    f.click("other-folder");
    f.choose_file(Path::new("/vacía"));
    f.wait("el motivo", |f| f.label("nothing").contains("no hay nada"));
    f.click("other-folder");
    f.choose_file(Path::new("/otra"));
    f.wait("lo encontrado", |f| f.exists(("found", 1_usize)));
    f.click(("choose", 0_usize));
    f.click("loose");
    f.click("import");
    f.wait("el resultado", |f| f.exists("imported"));
    let saved = place.workspace.list().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].name, "Sin clave");
    assert!(!place.path("").exists());
}

#[gpui_kit::test]
fn scripts_end_as_their_engine_expects(cx: &mut TestAppContext) {
    let place = Place::new();
    let syntax = Syntax {
        language: Language::Redis,
        ..Syntax::default()
    };
    let mut f = place.open_with(cx, Some("/otra"), syntax);
    f.wait("la lista", |f| f.exists("migrate"));
    f.click("migrate");
    f.wait("lo encontrado", |f| f.exists(("found", 1_usize)));
    f.click("import");
    f.wait("el resultado", |f| f.exists("imported"));
    assert_eq!(place.read("Ventas/uno.redis"), "rows 1");
    let saved = place.workspace.list().unwrap();
    let databases = place.workspace.folder(&saved[1].id).unwrap().databases;
    assert_eq!(databases["informes/año.redis"], "archivo");
}
