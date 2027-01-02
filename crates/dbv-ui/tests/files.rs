//! Archivos de consultas de cada conexión, con un disco de verdad.

mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use common::Fixture;
use dbv_app::{
    connections::{Connections, Opened, Passwords},
    files::{Files, Listing, Look, Place, Saved},
};
use dbv_core::{
    connector::Target,
    profile::{PasswordMode, Profile, ProfileId, ProfileStore as _},
    results::Limits,
    tabs::TabStore as _,
};
use dbv_driver_mock::{MockConnector, Profile as Engine, memory::MemorySecrets};
use dbv_storage::{files::LocalDisk, workspace::Workspace};
use dbv_ui::{
    shell::{self, Shell},
    workbench::{SAVE_DELAY, SAVE_KEYS, WATCH_EVERY},
};
use gpui_kit::{AppContext as _, TestAppContext, point, px, test::TestWindowExt as _};
use tokio::runtime::Handle;

fn profile(id: &str, name: &str) -> Profile {
    Profile {
        id: ProfileId(id.into()),
        name: name.into(),
        engine: "mock".into(),
        target: Target::default(),
        password: PasswordMode::Ask,
        history: true,
        production: false,
        color: None,
    }
}

struct Disk {
    directory: tempfile::TempDir,
    workspace: Arc<Workspace>,
}

impl Disk {
    fn new() -> Self {
        Self {
            directory: tempfile::tempdir().unwrap(),
            workspace: Arc::new(Workspace::in_memory()),
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.directory.path().join("Ferroquery").join(path)
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap_or_default()
    }

    fn connections(&self, runtime: &Handle) -> Connections {
        let trash = self.directory.path().join("papelera");
        fs::create_dir_all(&trash).unwrap();
        let discard = move |path: &Path| {
            let to = trash.join(path.file_name().unwrap());
            fs::rename(path, to).map_err(|error| error.to_string())
        };
        Connections::new(
            runtime.clone(),
            vec![Arc::new(MockConnector::new(Engine::Relational))],
            self.workspace.clone(),
            Arc::<MemorySecrets>::default(),
            self.workspace.clone(),
            common::results(Limits::default()),
        )
        .with_files(Arc::new(LocalDisk::with_discard(self.path(""), discard)))
    }

    async fn files(&self, profile: Profile) -> Files {
        let connections = self.connections(&Handle::current());
        match connections.open(profile, Passwords::default()).await {
            Ok(Opened::Ready(source)) => source.files().unwrap().clone(),
            _ => panic!("no se abrió"),
        }
    }
}

/// Las filas, con dos espacios por nivel.
fn shown(listing: &Listing) -> Vec<String> {
    let rows = listing.rows.iter();
    rows.map(|row| format!("{}{}", "  ".repeat(row.depth), row.name))
        .collect()
}

#[tokio::test]
async fn nothing_is_created_until_it_is_needed() {
    let disk = Disk::new();
    let files = disk.files(profile("1", "ventas/2026")).await;
    let listing = files.list().await.unwrap();
    assert!(!listing.exists && !listing.lost);
    assert!(!disk.path("").exists());
    let (listing, path) = files.create("", " altas ", "select 1").await.unwrap();
    assert_eq!(path, disk.path("ventas-2026/altas.sql"));
    assert_eq!(shown(&listing), ["altas.sql"]);
    assert_eq!(disk.read("ventas-2026/altas.sql"), "select 1");

    // Otra conexión con el mismo nombre tiene la suya.
    let other = disk.files(profile("2", "Ventas/2026")).await;
    let (_, path) = other.create("", "altas.SQL", "").await.unwrap();
    assert_eq!(path, disk.path("Ventas-2026 2/altas.SQL"));
    // Y la carpeta no cambia con el nombre de la conexión.
    let renamed = disk.files(profile("1", "otra")).await;
    assert_eq!(shown(&renamed.list().await.unwrap()), ["altas.sql"]);

    fs::remove_dir_all(disk.path("ventas-2026")).unwrap();
    assert!(files.list().await.unwrap().lost);
}

#[tokio::test]
async fn names_are_checked_and_nothing_is_replaced() {
    let disk = Disk::new();
    let files = disk.files(profile("1", "ventas")).await;
    files.create("", "uno", "1").await.unwrap();
    files.create("", "dos", "2").await.unwrap();
    for (name, reason) in [
        (" ", "Escribe"),
        ("../fuera", "punto"),
        ("a/b", "barras"),
        ("uno", "Ya hay"),
    ] {
        let error = files.create("", name, "").await.unwrap_err();
        assert!(error.0.contains(reason), "{}", error.0);
    }
    assert!(files.rename("uno.sql", false, "dos").await.is_err());
    let (listing, (from, to)) = files.rename("uno.sql", false, "tres").await.unwrap();
    assert_eq!(shown(&listing), ["dos.sql", "tres.sql"]);
    assert_eq!(from, disk.path("ventas/uno.sql"));
    assert_eq!(to, disk.path("ventas/tres.sql"));
    assert_eq!(disk.read("ventas/tres.sql"), "1");
}

#[tokio::test]
async fn the_order_is_kept_when_things_move() {
    let disk = Disk::new();
    for path in ["b.sql", "a.sql", "C.sql", "zona/x.sql", "zona/y.sql"] {
        disk.write(&format!("ventas/{path}"), "");
    }
    disk.write("ventas/notas.txt", "no se ve");
    let files = disk.files(profile("1", "ventas")).await;
    let listing = files.list().await.unwrap();
    assert_eq!(shown(&listing), ["zona", "a.sql", "b.sql", "C.sql"]);
    files.toggle("zona").await.unwrap();

    let before = |name: &str| Place::Before(name.into());
    let (listing, _) = files.relocate("C.sql", "", before("zona")).await.unwrap();
    let expected = ["C.sql", "zona", "  x.sql", "  y.sql", "a.sql", "b.sql"];
    assert_eq!(shown(&listing), expected);
    // Delante de sí mismo es donde ya está.
    let (listing, _) = files.relocate("C.sql", "", before("C.sql")).await.unwrap();
    assert_eq!(shown(&listing), expected);
    files
        .relocate("zona/y.sql", "zona", before("x.sql"))
        .await
        .unwrap();
    let (listing, (_, to)) = files
        .relocate("a.sql", "zona", before("x.sql"))
        .await
        .unwrap();
    assert_eq!(to, disk.path("ventas/zona/a.sql"));
    assert!(to.exists());
    let expected = ["C.sql", "zona", "  y.sql", "  a.sql", "  x.sql", "b.sql"];
    assert_eq!(shown(&listing), expected);

    // Lo nuevo va al final, y la carpeta conserva su orden con otro nombre y otro sitio.
    disk.write("ventas/0.sql", "");
    files.rename("zona", true, "área").await.unwrap();
    files.create_folder("", "todo").await.unwrap();
    let (listing, _) = files.relocate("área", "todo", Place::Any).await.unwrap();
    let expected = [
        "C.sql",
        "b.sql",
        "todo",
        "  área",
        "    y.sql",
        "    a.sql",
        "    x.sql",
        "0.sql",
    ];
    assert_eq!(shown(&listing), expected);
    let inside = files.relocate("todo", "todo/área", Place::Any).await;
    assert!(inside.unwrap_err().0.contains("dentro de sí misma"));

    // Ni al mover se sustituye nada.
    disk.write("ventas/todo/b.sql", "otro");
    assert!(files.relocate("b.sql", "todo", Place::Last).await.is_err());
    assert_eq!(disk.read("ventas/todo/b.sql"), "otro");

    let (listing, gone) = files.discard("todo").await.unwrap();
    assert_eq!(gone, disk.path("ventas/todo"));
    assert_eq!(shown(&listing), ["C.sql", "b.sql", "0.sql"]);
    let trash = disk.directory.path().join("papelera/todo/área/x.sql");
    assert!(trash.exists());
}

#[tokio::test]
async fn a_change_made_elsewhere_is_never_overwritten() {
    let disk = Disk::new();
    let files = disk.files(profile("1", "ventas")).await;
    let (_, path) = files.create("", "a", "uno").await.unwrap();
    let read = files.read(&path).await.unwrap();
    let same = files.look(&path, Some(read.stamp)).await.unwrap();
    assert_eq!(same, Look::Same);

    disk.write("ventas/a.sql", "de otro");
    let saved = files.save(&path, "dos", Some(read.print)).await.unwrap();
    assert_eq!(saved, Saved::Changed);
    assert_eq!(files.save(&path, "dos", None).await, Ok(Saved::Changed));
    assert_eq!(disk.read("ventas/a.sql"), "de otro");
    let Look::Changed(read) = files.look(&path, Some(read.stamp)).await.unwrap() else {
        panic!("no vio el cambio");
    };
    assert_eq!(read.text, "de otro");
    let saved = files.save(&path, "dos", Some(read.print)).await.unwrap();
    assert!(matches!(saved, Saved::Done(_)));
    assert_eq!(disk.read("ventas/a.sql"), "dos");

    fs::remove_file(&path).unwrap();
    assert_eq!(files.look(&path, None).await, Ok(Look::Missing));
    files.save(&path, "tres", Some(read.print)).await.unwrap();
    assert_eq!(disk.read("ventas/a.sql"), "tres");
}

#[tokio::test]
async fn each_file_remembers_its_database() {
    let disk = Disk::new();
    let files = disk.files(profile("1", "ventas")).await;
    let (_, path) = files.create("", "a", "uno").await.unwrap();
    assert_eq!(files.read(&path).await.unwrap().database, None);
    files.set_database(&path, "tienda".into()).await.unwrap();
    // Una que está en otra parte no se recuerda.
    let outside = disk.path("otra.sql");
    files.set_database(&outside, "x".into()).await.unwrap();

    files.create_folder("", "zona").await.unwrap();
    let moved = files.relocate("a.sql", "zona", Place::Any).await;
    let (_, (_, path)) = moved.unwrap();
    let (_, (_, folder)) = files.rename("zona", true, "área").await.unwrap();
    let path = folder.join(path.file_name().unwrap());
    let read = files.read(&path).await.unwrap();
    assert_eq!(read.database.as_deref(), Some("tienda"));

    files.discard("área").await.unwrap();
    disk.write("ventas/área/a.sql", "otro");
    assert_eq!(files.read(&path).await.unwrap().database, None);
}

/// La conexión «ventas» abierta, con el panel de archivos a la vista.
fn open<'a>(cx: &'a mut TestAppContext, disk: &Disk) -> Fixture<'a> {
    disk.workspace.save(&profile("1", "ventas")).unwrap();
    let mut f = common::open(cx, |runtime, window, cx| {
        let shell = cx.new(|cx| Shell::new(disk.connections(runtime), None, cx));
        shell::guard(&shell, window, cx);
        shell
    });
    f.update(|window, _| window.activate_window());
    enter(&mut f);
    f
}

fn enter(f: &mut Fixture<'_>) {
    f.wait("la conexión", |f| f.exists(("profile", 0_usize)));
    f.click(("open", 0_usize));
    f.wait("el panel", |f| f.exists("side-files"));
    f.click("side-files");
    f.wait("los archivos", |f| f.exists("new-file"));
}

/// Nombres de las filas a la vista, en orden.
fn rows(f: &mut Fixture<'_>) -> Vec<String> {
    f.update(|window, cx| {
        window.render_frame(cx);
        let rows = (0_usize..).map_while(|index| window.try_find(("file", index)));
        let label = |row: gpui_kit::test::ElementSnapshot| {
            let label = row.label().unwrap_or_default();
            label.split(',').next().unwrap_or_default().to_owned()
        };
        rows.map(label).collect()
    })
}

#[track_caller]
fn wait_rows(f: &mut Fixture<'_>, expected: &[&str]) {
    f.wait(&format!("{expected:?}"), |f| rows(f) == expected);
}

/// Arrastra una fila hasta una altura de otra, de 0 a 1.
fn drag(f: &mut Fixture<'_>, from: usize, to: usize, part: f32) {
    f.update(|window, cx| {
        window.render_frame(cx);
        let from = window.find(("file", from)).bounds();
        let to = window.find(("file", to)).bounds();
        let start = point(from.left() + px(60.), from.center().y);
        let end = point(to.left() + px(60.), to.top() + to.size.height * part);
        window.drag(start, end, cx);
    });
}

#[gpui_kit::test]
fn files_are_created_opened_and_saved(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let mut f = open(cx, &disk);
    // Lo que ya se había escrito se guarda en un archivo nuevo.
    f.write("editor", "rows 3");
    f.press(SAVE_KEYS);
    f.update(|window, cx| {
        window.input("tres", cx);
        window.press("enter", cx);
    });
    wait_rows(&mut f, &["tres.sql"]);
    f.wait("la pestaña", |f| f.shows("tres.sql"));
    assert_eq!(disk.read("ventas/tres.sql"), "rows 3");

    f.write("editor", "rows 4");
    assert!(f.shows("tres.sql, sin guardar"));
    assert_eq!(disk.read("ventas/tres.sql"), "rows 3");
    f.press(SAVE_KEYS);
    f.wait("el guardado", |f| f.shows("tres.sql"));
    assert_eq!(disk.read("ventas/tres.sql"), "rows 4");

    f.click("new-folder");
    f.write("file-name", "informes");
    f.press("enter");
    wait_rows(&mut f, &["informes", "tres.sql"]);
    f.click(("file-inside", 0_usize));
    f.write("file-name", "anual");
    f.press("escape");
    assert!(!f.exists("file-name"));
    f.click(("file-inside", 0_usize));
    f.write("file-name", "anual");
    f.press("enter");
    wait_rows(&mut f, &["informes", "anual.sql", "tres.sql"]);
    f.wait("su pestaña", |f| f.exists(("tab", 1_usize)));
    assert!(disk.path("ventas/informes/anual.sql").exists());
    // El que ya está abierto no se abre otra vez, y abrirlo no lo ejecuta.
    f.click(("file", 2_usize));
    assert!(!f.exists(("tab", 2_usize)));
    f.wait_status("Sin ejecutar");
    f.click("run");
    f.wait_status("4 filas");
}

#[gpui_kit::test]
fn files_are_sorted_and_moved_by_dragging(cx: &mut TestAppContext) {
    let disk = Disk::new();
    for name in ["a", "b", "c", "zona/x"] {
        disk.write(&format!("ventas/{name}.sql"), name);
    }
    let mut f = open(cx, &disk);
    wait_rows(&mut f, &["zona", "a.sql", "b.sql", "c.sql"]);
    drag(&mut f, 3, 1, 0.1);
    wait_rows(&mut f, &["zona", "c.sql", "a.sql", "b.sql"]);
    drag(&mut f, 1, 3, 0.9);
    wait_rows(&mut f, &["zona", "a.sql", "b.sql", "c.sql"]);

    // Un archivo abierto sigue siendo el mismo en su carpeta nueva.
    f.click(("file", 2_usize));
    f.wait("la pestaña", |f| f.shows("b.sql"));
    drag(&mut f, 2, 0, 0.5);
    wait_rows(&mut f, &["zona", "a.sql", "c.sql"]);
    assert_eq!(disk.read("ventas/zona/b.sql"), "b");
    f.write("editor", "rows 9");
    f.press(SAVE_KEYS);
    f.wait("el guardado", |_| {
        disk.read("ventas/zona/b.sql") == "rows 9"
    });
    assert!(!disk.path("ventas/b.sql").exists());

    f.click(("file", 0_usize));
    wait_rows(&mut f, &["zona", "b.sql", "x.sql", "a.sql", "c.sql"]);
    // Una carpeta no cabe dentro de sí misma.
    drag(&mut f, 0, 1, 0.1);
    drag(&mut f, 3, 2, 0.1);
    wait_rows(&mut f, &["zona", "b.sql", "a.sql", "x.sql", "c.sql"]);
    // Y debajo de todo es el final de la principal.
    f.update(|window, cx| {
        let from = window.find(("file", 2_usize)).bounds().center();
        window.drag(from, from + point(px(0.), px(200.)), cx);
    });
    wait_rows(&mut f, &["zona", "b.sql", "x.sql", "c.sql", "a.sql"]);
}

#[gpui_kit::test]
fn a_change_made_elsewhere_is_loaded_or_asked(cx: &mut TestAppContext) {
    let disk = Disk::new();
    disk.write("ventas/a.sql", "rows 1");
    let mut f = open(cx, &disk);
    wait_rows(&mut f, &["a.sql"]);
    f.click(("file", 0_usize));
    f.wait("la pestaña", |f| f.shows("a.sql"));

    let status = |f: &mut Fixture<'_>, text: &str| {
        f.click("run");
        f.wait_status(text);
    };
    disk.write("ventas/a.sql", "rows 22");
    disk.write("ventas/nuevo.sql", "");
    f.advance(WATCH_EVERY);
    wait_rows(&mut f, &["a.sql", "nuevo.sql"]);
    // El editor ya tiene lo nuevo.
    f.wait("la recarga", |f| {
        f.click("run");
        f.app().run_until_parked();
        f.status().contains("22 filas")
    });

    f.write("editor", "rows 33");
    disk.write("ventas/a.sql", "rows 444");
    f.press(SAVE_KEYS);
    f.wait("la pregunta", |f| f.exists("file-problem"));
    assert_eq!(disk.read("ventas/a.sql"), "rows 444");
    f.click("load-theirs");
    f.wait("que se cierre", |f| !f.exists("file-problem"));
    status(&mut f, "444 filas");

    f.write("editor", "rows 5");
    disk.write("ventas/a.sql", "rows 666");
    f.advance(WATCH_EVERY);
    f.wait("la pregunta", |f| f.exists("file-problem"));
    f.click("save-mine");
    f.wait("el guardado", |_| disk.read("ventas/a.sql") == "rows 5");
    f.wait("que se cierre", |f| !f.exists("file-problem"));

    fs::remove_file(disk.path("ventas/a.sql")).unwrap();
    f.advance(WATCH_EVERY);
    f.wait("el aviso", |f| f.exists("save-again"));
    f.click("save-again");
    f.wait("el archivo", |_| disk.read("ventas/a.sql") == "rows 5");
}

#[gpui_kit::test]
fn unsaved_changes_are_asked_or_kept(cx: &mut TestAppContext) {
    let disk = Disk::new();
    // Las pestañas no guardan contraseñas, pero el archivo no debe perderlas.
    let secret = "set password = 'reservada';\nrows 2";
    disk.write("ventas/a.sql", secret);
    disk.write("ventas/b.sql", "rows 1");
    let mut f = open(cx, &disk);
    wait_rows(&mut f, &["a.sql", "b.sql"]);
    f.click(("file", 1_usize));
    f.wait("la pestaña", |f| f.shows("b.sql"));
    f.write("editor", "rows 7");
    f.click(("close-tab", 1_usize));
    f.wait("la pregunta", |f| f.exists("save-leave"));
    f.click("save-leave");
    f.wait("el cierre", |f| !f.exists(("tab", 1_usize)));
    assert_eq!(disk.read("ventas/b.sql"), "rows 7");

    f.click(("file", 1_usize));
    f.wait("la pestaña", |f| f.exists(("tab", 1_usize)));
    f.write("editor", "rows 8");
    f.click(("file", 0_usize));
    f.wait("la pestaña", |f| f.exists(("tab", 2_usize)));
    f.advance(SAVE_DELAY);
    f.click("back");
    f.wait("el guardado", |_| {
        let (tabs, _) = disk.workspace.open_tabs(&ProfileId("1".into())).unwrap();
        tabs.len() >= 2 && tabs.iter().any(|tab| tab.text == "rows 8")
    });
    enter(&mut f);
    f.wait("los cambios", |f| f.shows("b.sql, sin guardar"));
    f.wait("el otro, sin cambios", |f| f.shows("a.sql"));
    assert_eq!(disk.read("ventas/b.sql"), "rows 7");
    // Guardarlo otra vez no cambia nada: la pestaña volvió a leer el archivo.
    let last = if f.exists(("tab", 2_usize)) {
        2_usize
    } else {
        1
    };
    f.click(("tab", last));
    f.click("editor");
    f.press(SAVE_KEYS);
    f.app().run_until_parked();
    assert!(!f.exists("file-problem"));
    f.click(("discard-file", 0_usize));
    f.click("confirm-discard");
    wait_rows(&mut f, &["b.sql"]);
    let trash = disk.directory.path().join("papelera/a.sql");
    assert_eq!(fs::read_to_string(trash).unwrap(), secret);
}
