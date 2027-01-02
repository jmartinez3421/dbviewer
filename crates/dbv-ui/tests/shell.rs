//! Conexiones guardadas, desde la ventana principal.

mod common;

use std::sync::Arc;

use common::Fixture;
use dbv_app::connections::Connections;
use dbv_core::{
    capabilities::Syntax,
    connector::{
        BoxFuture, Connector, Credentials, DbResult, ObjectKind, ProgramKind, Session,
        SessionState, Stage, Target, TestReport, TunnelAuth,
    },
    edit::ChangeSql,
    error::{DbError, ErrorKind},
    favorites::{Favorite, FavoriteStore as _},
    panes::PaneStore as _,
    profile::{Color, ProfileStore as _, SecretKind, SecretStore as _},
    results::Limits,
    tabs::TabStore as _,
};
use dbv_driver_mock::{MockConnector, Profile, memory::MemorySecrets};
use dbv_storage::workspace::Workspace;
use dbv_ui::{
    query::RUN_KEYS,
    shell::{self, Shell},
    themes,
    workbench::{FAVORITE_KEYS, REOPEN_KEYS, SAVE_DELAY},
};
use gpui_kit::{
    AppContext as _, ScrollDelta, TestAppContext, component::Theme, point, px,
    test::TestWindowExt as _,
};

/// Hace de PostgreSQL: solo acepta la contraseña «clave» y, por un túnel, «paso».
struct FakePostgres(MockConnector);

fn accepts(target: &Target, credentials: &Credentials) -> bool {
    let tunnel = target.tunnel.is_none() || credentials.tunnel.expose() == "paso";
    tunnel && credentials.password.expose() == "clave"
}

fn rejected() -> DbError {
    let kind = ErrorKind::Connect(Stage::Authentication);
    DbError::new(kind, "Contraseña incorrecta.", SessionState::Lost)
}

impl Connector for FakePostgres {
    fn id(&self) -> &'static str {
        "postgres"
    }

    fn syntax(&self) -> Syntax {
        Syntax::default()
    }

    fn preview(&self, object: &[String], kind: ObjectKind) -> String {
        self.0.preview(object, kind)
    }

    fn change_sql(&self) -> Option<&'static dyn ChangeSql> {
        self.0.change_sql()
    }

    fn namespace(&self, target: &Target) -> Vec<String> {
        self.0.namespace(target)
    }

    fn database(&self, target: &Target) -> Option<String> {
        self.0.database(target)
    }

    fn test<'a>(&'a self, t: &'a Target, c: &'a Credentials) -> BoxFuture<'a, TestReport> {
        if accepts(t, c) {
            return self.0.test(t, c);
        }
        let stages = vec![
            (Stage::Network, Ok(())),
            (Stage::Authentication, Err(rejected())),
        ];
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

struct Stores {
    workspace: Arc<Workspace>,
    secrets: Arc<MemorySecrets>,
}

fn open(cx: &mut TestAppContext) -> (Fixture<'_>, Stores) {
    open_with(cx, MockConnector::new(Profile::Relational))
}

fn open_with(cx: &mut TestAppContext, engine: MockConnector) -> (Fixture<'_>, Stores) {
    let stores = Stores {
        workspace: Arc::new(Workspace::in_memory()),
        secrets: Arc::default(),
    };
    let fixture = common::open(cx, |runtime, window, cx| {
        let engine = FakePostgres(engine);
        let connections = Connections::new(
            runtime.clone(),
            vec![Arc::new(engine)],
            stores.workspace.clone(),
            stores.secrets.clone(),
            stores.workspace.clone(),
            common::results(Limits::default()),
        );
        let shell = cx.new(|cx| Shell::new(connections, None, cx));
        shell::guard(&shell, window, cx);
        shell
    });
    (fixture, stores)
}

/// Crea «ventas» y vuelve a la lista.
fn create(f: &mut Fixture<'_>, remember: bool) {
    f.click("new");
    f.write("name", "ventas");
    f.write("host", "db.local");
    f.write("user", "ana");
    f.write("database", "tienda");
    f.write("password", "clave");
    if !remember {
        f.click("remember");
    }
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
}

#[gpui_kit::test]
fn a_connection_is_created_and_opened(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    create(&mut f, true);
    assert!(f.shows("ventas, ana@db.local:5432/tienda"));
    let saved = stores.workspace.list().unwrap();
    assert_eq!(saved[0].target.options["tls"], "verify-full");
    assert!(!format!("{saved:?}").contains("clave"));
    assert_eq!(stores.secrets.len(), 1);

    f.click(("open", 0_usize));
    f.wait("la consulta", |f| f.exists("run"));
    f.write("editor", "rows 3");
    f.click("run");
    f.wait_status("3 filas");
    f.click("back");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
}

#[gpui_kit::test]
fn a_mongodb_address_fills_the_form(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    f.click("new");
    let address = "mongodb+srv://ana:cl%40ve@grupo.ejemplo.net/tienda?replicaSet=rs0";
    f.write("host", address);
    // Cada servidor tiene su puerto en el DNS.
    f.wait("los campos", |f| !f.exists("port"));
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    assert!(f.shows("tienda en grupo.ejemplo.net, ana@grupo.ejemplo.net/tienda"));
    let saved = stores.workspace.list().unwrap();
    let target = &saved[0].target;
    assert_eq!(saved[0].engine, "mongodb");
    assert_eq!(target.options["srv"], "true");
    assert_eq!(target.options["tls"], "verify-full");
    assert_eq!(target.options["replica_set"], "rs0");
    assert!(!format!("{saved:?}").contains("cl@ve"));
    let secret = stores.secrets.get(&saved[0].id, SecretKind::Database);
    assert_eq!(secret.unwrap().unwrap().expose(), "cl@ve");
}

#[gpui_kit::test]
fn a_mongodb_without_users_is_saved(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    f.click("new");
    f.write("host", "mongodb://localhost:27018");
    f.wait("los campos", |f| f.exists("srv"));
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    assert!(f.shows("localhost, localhost:27018"));
    let saved = stores.workspace.list().unwrap();
    assert_eq!(saved[0].target.options["tls"], "disable");
}

#[gpui_kit::test]
fn a_redis_address_fills_the_form(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    f.click("new");
    let host = "claves.ejemplo.net";
    f.write("host", "rediss://:cl%40ve@claves.ejemplo.net:6390/3");
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    let saved = stores.workspace.list().unwrap();
    let target = &saved[0].target;
    assert_eq!(saved[0].engine, "redis");
    assert_eq!((target.port, target.database.as_str()), (6390, "3"));
    assert_eq!(target.options["tls"], "verify-full");
    // Con contraseña y sin usuario, Redis entiende este.
    assert_eq!(target.user, "default");
    assert!(!format!("{saved:?}").contains("cl@ve"));
    let secret = stores.secrets.get(&saved[0].id, SecretKind::Database);
    assert_eq!(secret.unwrap().unwrap().expose(), "cl@ve");

    f.click("new");
    f.write("host", "redis-sentinel://uno,dos:26380/0#grupo");
    // Cada Sentinel puede llevar su puerto.
    f.wait("los campos", |f| !f.exists("port"));
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 1_usize)));
    assert!(f.shows("uno,dos:26380, uno,dos:26380/0"));
    let saved = stores.workspace.list().unwrap();
    let group = saved.iter().find(|saved| saved.target.host != host);
    let target = &group.unwrap().target;
    assert_eq!(
        (target.port, target.host.as_str()),
        (26379, "uno,dos:26380")
    );
    assert_eq!(target.options["sentinel"], "grupo");

    f.click("new");
    f.write("host", "redis://localhost");
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 2_usize)));
    let saved = stores.workspace.list().unwrap();
    let local = saved.iter().find(|saved| saved.target.host == "localhost");
    let target = &local.unwrap().target;
    assert_eq!((target.port, target.user.as_str()), (6379, ""));
    assert_eq!(target.options["tls"], "disable");
}

#[gpui_kit::test]
fn dark_mode_is_chosen_without_opening_a_connection(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    let dark = |f: &mut Fixture<'_>| f.update(|_, cx| Theme::global(cx).is_dark());
    f.update(|_, cx| themes::init(Some("crema"), |_| {}, cx));
    assert!(!dark(&mut f));
    f.click("dark");
    assert!(dark(&mut f));
    // Vuelve al tema claro que se estaba usando.
    f.click("dark");
    f.update(|_, cx| assert_eq!(themes::current(cx), "crema"));
}

#[gpui_kit::test]
fn a_connection_can_be_tested_before_saving(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    f.click("new");
    f.click("test");
    assert!(f.shows("Escribe el usuario."));
    f.write("user", "ana");
    f.write("password", "otra");
    f.click("test");
    f.wait("el fallo", |f| {
        f.shows("✗ Usuario y contraseña: Contraseña incorrecta.")
    });
    assert!(f.shows("✓ Red"));
    f.write("password", "clave");
    f.click("test");
    f.wait("el resultado", |f| f.shows("La conexión funciona."));
    f.click("close");
    assert!(stores.workspace.list().unwrap().is_empty());
}

#[gpui_kit::test]
fn a_password_that_is_not_saved_is_asked(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    create(&mut f, false);
    assert!(stores.secrets.is_empty());
    f.click(("open", 0_usize));
    f.wait("la contraseña", |f| f.exists("submit"));
    // El campo ya tiene el foco y se envía con Intro.
    f.update(|window, cx| {
        window.input("clave", cx);
        window.press("enter", cx);
    });
    f.wait("la consulta", |f| f.exists("run"));
    f.write("editor", "rows 2");
    f.click("run");
    f.wait_status("2 filas");
}

#[gpui_kit::test]
fn a_connection_is_edited_without_typing_the_password_again(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    create(&mut f, true);
    f.click(("edit", 0_usize));
    f.write("host", "otro.local");
    f.click("mysql");
    f.click("save");
    f.wait("el cambio", |f| {
        f.shows("ventas, ana@otro.local:3306/tienda")
    });
    assert_eq!(stores.workspace.list().unwrap()[0].engine, "mysql");
    assert_eq!(stores.secrets.len(), 1);
}

#[gpui_kit::test]
fn deleting_asks_first(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    create(&mut f, true);
    f.click(("delete", 0_usize));
    f.click("keep");
    assert_eq!(stores.workspace.list().unwrap().len(), 1);
    f.click(("delete", 0_usize));
    f.click("confirm-delete");
    f.wait("la lista vacía", |f| !f.exists(("profile", 0_usize)));
    assert!(stores.workspace.list().unwrap().is_empty());
    assert!(stores.secrets.is_empty());
}

#[gpui_kit::test]
fn leaving_an_open_transaction_asks_first(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    create(&mut f, true);
    f.click(("open", 0_usize));
    f.wait("la consulta", |f| f.exists("run"));
    f.write("editor", "begin");
    f.click("run");
    f.wait_status("Hecho");
    f.click("back");
    f.click("stay");
    assert!(f.exists("run"));
    f.click("back");
    f.click("leave");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
}

/// Abre la conexión «ventas» y espera al árbol.
fn enter(f: &mut Fixture<'_>) {
    create(f, true);
    f.click(("open", 0_usize));
    f.wait("el árbol", |f| f.shows("principal, esquema"));
}

#[gpui_kit::test]
fn a_table_is_found_and_read_from_the_tree(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    enter(&mut f);
    f.click(("node", 0_usize));
    f.wait("las tablas", |f| f.shows("tabla_003, tabla"));
    f.write("filter", "tabla_24");
    f.wait("el filtro", |f| f.shows("tabla_249, tabla"));
    assert!(!f.shows("tabla_003, tabla"));
    f.click(("node", 1_usize));
    f.wait("las columnas", |f| f.shows("nombre, text"));
    assert!(f.shows("tabla_240_pkey, clave primaria (id)"));

    f.write("editor", "sleep 1");
    f.click(("data", 1_usize));
    f.wait_status("1000 filas");
    assert!(
        f.shows("tabla_240"),
        "la pestaña lleva el nombre de la tabla"
    );
    // La consulta que ya había sigue en su pestaña.
    f.click(("tab", 0_usize));
    f.wait_status("Sin ejecutar");
    f.click("run");
    f.wait_status("Hecho");
}

#[gpui_kit::test]
fn a_double_click_reads_a_table(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    enter(&mut f);
    f.click(("node", 0_usize));
    f.wait("las tablas", |f| f.shows("tabla_003, tabla"));
    f.update(|window, cx| {
        window.render_frame(cx);
        window.double_click(("node", 1_usize), cx);
    });
    f.wait_status("1000 filas");
}

#[gpui_kit::test]
fn closing_a_tab_asks_only_with_an_open_transaction(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    enter(&mut f);
    f.write("editor", "begin");
    f.click("run");
    f.wait_status("Hecho");
    f.click("new-tab");
    f.wait_status("Sin ejecutar");

    // Cada pestaña tiene su transacción.
    f.click(("close-tab", 1_usize));
    assert!(!f.exists(("tab", 1_usize)));
    f.click(("close-tab", 0_usize));
    f.click("stay");
    assert!(f.exists(("tab", 0_usize)));
    f.click(("close-tab", 0_usize));
    f.click("leave");
    f.wait("la pestaña nueva", |f| f.status() == "Sin ejecutar");
    // Ya no queda ninguna transacción: se sale sin preguntar.
    f.click("back");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
}

#[gpui_kit::test]
fn leaving_looks_at_every_tab(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    enter(&mut f);
    f.write("editor", "begin");
    f.click("run");
    f.wait_status("Hecho");
    f.click("new-tab");
    f.wait_status("Sin ejecutar");
    f.click("back");
    f.click("leave");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
}

fn scroll_form(f: &mut Fixture<'_>) {
    f.update(|window, cx| {
        window.render_frame(cx);
        let delta = ScrollDelta::Lines(point(0., -100.));
        window.scroll("form", delta, cx);
    });
}

/// Activa el túnel y deja a la vista sus campos.
fn show_tunnel(f: &mut Fixture<'_>) {
    scroll_form(f);
    f.click("tunnel");
    scroll_form(f);
}

#[gpui_kit::test]
fn a_tunnel_is_created_and_edited(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    f.click("new");
    f.write("user", "ana");
    f.write("password", "clave");
    show_tunnel(&mut f);
    f.click("save");
    assert!(f.shows("Escribe la dirección del servidor SSH."));
    f.write("ssh-host", "salto.local");
    f.write("ssh-user", "pepa");
    f.click("ssh-key");
    scroll_form(&mut f);
    f.click("save");
    assert!(f.shows("Escribe dónde está la clave privada."));
    f.write("ssh-key-path", "~/.ssh/id_ed25519");
    f.write("ssh-secret", "paso");
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    assert!(f.shows("localhost, ana@localhost:5432 por salto.local"));
    let tunnel = || stores.workspace.list().unwrap()[0].target.tunnel.clone();
    let saved = tunnel().unwrap();
    let key = std::env::home_dir().unwrap().join(".ssh/id_ed25519");
    assert_eq!((saved.port, saved.user.as_str()), (22, "pepa"));
    assert_eq!(saved.auth, TunnelAuth::Key(key));
    assert_eq!(stores.secrets.len(), 2);

    // Sin volver a escribir nada se conserva todo.
    f.click(("edit", 0_usize));
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    assert_eq!(tunnel(), Some(saved));
    assert_eq!(stores.secrets.len(), 2);

    f.click(("edit", 0_usize));
    scroll_form(&mut f);
    f.click("tunnel");
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    assert_eq!(tunnel(), None);
    assert_eq!(stores.secrets.len(), 1);
}

#[gpui_kit::test]
fn another_key_does_not_inherit_the_saved_passphrase(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    f.click("new");
    f.write("user", "ana");
    f.write("password", "clave");
    show_tunnel(&mut f);
    f.write("ssh-host", "salto.local");
    f.write("ssh-user", "pepa");
    f.click("ssh-password");
    scroll_form(&mut f);
    f.write("ssh-secret", "paso");
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    f.click(("edit", 0_usize));
    scroll_form(&mut f);
    f.click("ssh-key");
    scroll_form(&mut f);
    f.write("ssh-key-path", "/claves/otra");
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    let id = stores.workspace.list().unwrap()[0].id.clone();
    let secret = stores.secrets.get(&id, SecretKind::Tunnel).unwrap();
    assert_eq!(secret.unwrap().expose(), "");
}

#[gpui_kit::test]
fn the_tunnel_secret_is_asked_when_it_is_not_saved(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    f.click("new");
    f.write("user", "ana");
    f.click("remember");
    show_tunnel(&mut f);
    f.write("ssh-host", "salto.local");
    f.write("ssh-user", "pepa");
    f.click("ssh-password");
    scroll_form(&mut f);
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    f.click(("open", 0_usize));
    f.wait("las contraseñas", |f| f.exists("submit"));
    f.write("password", "clave");
    f.write("ssh-secret", "paso");
    f.click("submit");
    f.wait("el árbol", |f| f.shows("principal, esquema"));
}

#[gpui_kit::test]
fn the_definition_opens_in_its_own_tab(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    enter(&mut f);
    f.click(("node", 0_usize));
    f.wait("las tablas", |f| f.shows("tabla_003, tabla"));
    f.click(("definition", 1_usize));
    f.wait("la pestaña", |f| f.shows("DDL de tabla_000"));
    // No se ejecuta solo; al hacerlo, el motor de prueba no entiende el texto.
    f.wait_status("Sin ejecutar");
    f.click("run");
    f.wait_status("Orden desconocida");
}

#[gpui_kit::test]
fn routines_and_triggers_open_their_code(cx: &mut TestAppContext) {
    let engine = MockConnector::new(Profile::Relational)
        .with_tables(1)
        .with_program(ProgramKind::Function, "total()", "integer")
        .with_program(ProgramKind::Trigger, "avisar", "after insert");
    let (mut f, _stores) = open_with(cx, engine);
    enter(&mut f);
    f.click(("node", 0_usize));
    f.wait("la carpeta", |f| f.shows("Funciones, 1"));
    f.click(("node", 2_usize));
    f.wait("la función", |f| f.shows("total(), función integer"));
    f.click(("source", 3_usize));
    f.wait("la pestaña", |f| f.shows("DDL de total()"));
    f.click(("node", 1_usize));
    f.wait("el disparador", |f| {
        f.shows("avisar, disparador after insert")
    });
    f.click(("source", 5_usize));
    f.wait("la pestaña", |f| f.shows("DDL de avisar"));
}

#[gpui_kit::test]
fn past_queries_are_found_and_opened_again(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    enter(&mut f);
    for (text, status) in [
        ("rows 3", "3 filas"),
        ("nada", "desconocida"),
        ("rows 5", "5 filas"),
    ] {
        f.write("editor", text);
        f.click("run");
        f.wait_status(status);
    }
    f.click("history");
    f.wait("las tres", |f| f.exists(("past", 2_usize)));
    assert!(f.shows("nada, ahora, falló"));
    f.write("search", "rows 3");
    f.wait("solo una", |f| !f.exists(("past", 1_usize)));
    f.click(("past", 0_usize));
    // Se abre en otra pestaña y no se ejecuta sola.
    f.wait_status("Sin ejecutar");
    assert!(f.exists(("tab", 1_usize)));
    f.click("run");
    f.wait_status("3 filas");

    f.click("history");
    f.click("clear-history");
    f.click("keep-history");
    f.wait("sigue todo", |f| f.exists(("past", 2_usize)));
    f.click("clear-history");
    f.click("confirm-clear");
    f.wait("vacío", |f| {
        f.shows("Aquí aparecerán las consultas que ejecutes.")
    });
    f.click("history");
    f.wait_status("3 filas");
}

#[gpui_kit::test]
fn a_connection_can_keep_no_history(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    create(&mut f, true);
    f.click(("edit", 0_usize));
    scroll_form(&mut f);
    f.click("history");
    f.click("save");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    assert!(!stores.workspace.list().unwrap()[0].history);
    f.click(("open", 0_usize));
    f.wait("la consulta", |f| f.exists("run"));
    f.write("editor", "rows 3");
    f.click("run");
    f.wait_status("3 filas");
    f.click("history");
    f.wait("el motivo", |f| {
        f.shows("Esta conexión no guarda el historial.")
    });
}

#[gpui_kit::test]
fn a_query_is_kept_as_a_favorite_and_changed_later(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    enter(&mut f);
    let id = stores.workspace.list().unwrap()[0].id.clone();
    let saved = || {
        let all = stores.workspace.favorites(&id).unwrap();
        let pairs = all
            .into_iter()
            .map(|favorite| (favorite.name, favorite.text));
        pairs.collect::<Vec<_>>()
    };
    let pair = |name: &str, text: &str| (name.to_owned(), text.to_owned());
    f.write("editor", "rows 3");
    f.click("save-favorite");
    f.click("confirm-favorite");
    f.wait("el motivo", |f| f.shows("Escribe un nombre."));
    f.write("favorite-name", "Tres filas");
    f.press("enter");
    f.wait("la pestaña con su nombre", |f| f.shows("Tres filas"));
    f.wait("que se cierre", |f| !f.exists("favorite-name"));
    assert_eq!(saved(), [pair("Tres filas", "rows 3")]);

    // El mismo nombre pregunta antes de sustituirlo.
    f.write("editor", "rows 4");
    f.press(FAVORITE_KEYS);
    f.click("confirm-favorite");
    f.wait("la pregunta", |f| f.exists("replace-favorite"));
    assert_eq!(saved(), [pair("Tres filas", "rows 3")]);
    f.click("replace-favorite");
    f.wait("que se cierre", |f| !f.exists("favorite-name"));
    assert_eq!(saved(), [pair("Tres filas", "rows 4")]);
    // Con otro nombre ya no hay nada que sustituir.
    f.press(FAVORITE_KEYS);
    f.click("confirm-favorite");
    f.wait("la pregunta", |f| f.exists("replace-favorite"));
    f.write("favorite-name", "Otra");
    assert!(!f.exists("replace-favorite"));
    f.press("escape");
    assert!(!f.exists("favorite-name"));
    assert_eq!(saved().len(), 1);

    f.click("favorites");
    f.wait("el favorito", |f| f.shows("Tres filas: rows 4"));
    f.write("search", "ROWS 9");
    f.wait("nada", |f| f.shows("Ningún favorito coincide."));
    f.write("search", "tres");
    f.click(("favorite", 0_usize));
    // Se abre en otra pestaña y no se ejecuta solo.
    f.wait_status("Sin ejecutar");
    assert!(f.exists(("tab", 1_usize)));
    f.press(RUN_KEYS);
    f.wait_status("4 filas");
}

#[gpui_kit::test]
fn favorites_are_renamed_and_deleted(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    enter(&mut f);
    let id = stores.workspace.list().unwrap()[0].id.clone();
    f.click("favorites");
    f.wait("la ayuda", |f| f.exists("favorites-message"));
    f.click("favorites");
    for (name, text) in [("altas", "rows 1"), ("bajas", "rows 2")] {
        let (name, text) = (name.into(), text.into());
        let favorite = Favorite { name, text };
        let saved = stores.workspace.save_favorite(&id, &favorite, false);
        saved.unwrap();
    }
    f.click("favorites");
    f.wait("los dos", |f| f.exists(("favorite", 1_usize)));
    f.click(("rename-favorite", 1_usize));
    f.write("new-name", "ALTAS");
    f.click("confirm-rename");
    f.wait("el motivo", |f| {
        f.shows("Ya hay un favorito con ese nombre.")
    });
    f.write("new-name", "ceses");
    f.press("enter");
    f.wait("el nombre nuevo", |f| f.shows("ceses: rows 2"));

    f.click(("delete-favorite", 0_usize));
    f.click("keep-favorite");
    assert!(f.shows("altas: rows 1"));
    f.click(("delete-favorite", 0_usize));
    f.click("confirm-delete-favorite");
    f.wait("solo uno", |f| !f.exists(("favorite", 1_usize)));
    assert!(f.shows("ceses: rows 2"));
}

fn saved_texts(stores: &Stores) -> Vec<String> {
    let id = stores.workspace.list().unwrap()[0].id.clone();
    let (tabs, _) = stores.workspace.open_tabs(&id).unwrap();
    tabs.into_iter().map(|tab| tab.text).collect()
}

#[gpui_kit::test]
fn tabs_are_saved_while_writing_and_restored(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    enter(&mut f);
    f.write("editor", "rows 3");
    f.advance(SAVE_DELAY);
    f.wait("el guardado", |_| saved_texts(&stores) == ["rows 3"]);
    f.click("new-tab");
    f.write("editor", "rows 4");
    // Lo que no dio tiempo a guardar se guarda al salir.
    f.click("back");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    f.wait("el guardado", |_| {
        saved_texts(&stores) == ["rows 3", "rows 4"]
    });

    f.click(("open", 0_usize));
    f.wait("las pestañas", |f| f.exists(("tab", 1_usize)));
    assert_eq!(f.status(), "Sin ejecutar");
    f.click("run");
    f.wait_status("4 filas");
    f.click(("tab", 0_usize));
    f.click("run");
    f.wait_status("3 filas");
}

#[gpui_kit::test]
fn a_closed_tab_is_recovered(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    enter(&mut f);
    f.write("editor", "rows 7");
    f.click(("close-tab", 0_usize));
    f.wait("el cierre", |_| saved_texts(&stores).is_empty());
    f.click("reopen-tab");
    f.wait("la pestaña", |f| f.exists(("tab", 1_usize)));
    f.click("run");
    f.wait_status("7 filas");
    f.click(("close-tab", 1_usize));
    assert!(!f.exists(("tab", 1_usize)));
    f.click("editor");
    f.update(|window, cx| window.press(REOPEN_KEYS, cx));
    f.wait("la pestaña", |f| f.exists(("tab", 1_usize)));
}

#[gpui_kit::test]
fn a_column_is_completed_while_writing(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    enter(&mut f);
    f.write("editor", "select nom from tabla_003");
    f.update(|window, cx| {
        for _ in 0.." from tabla_003".len() {
            window.press("left", cx);
        }
        window.input("b", cx);
    });
    f.wait("la sugerencia", |f| f.shows("nombre"));
    f.update(|window, cx| window.press("enter", cx));
    f.advance(SAVE_DELAY);
    let expected = ["select nombre from tabla_003"];
    f.wait("la columna", |f| {
        f.advance(SAVE_DELAY);
        saved_texts(&stores) == expected
    });
}

/// Deja una transacción abierta en la pestaña actual.
fn begin(f: &mut Fixture<'_>) {
    f.write("editor", "begin");
    f.click("run");
    f.wait_status("Hecho");
}

#[gpui_kit::test]
fn a_tab_can_be_confirmed_and_closed(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    enter(&mut f);
    begin(&mut f);
    f.click("new-tab");
    begin(&mut f);
    f.click(("close-tab", 0_usize));
    f.click("commit-leave");
    f.wait("que se cierre", |f| !f.exists(("tab", 1_usize)));
    assert!(f.shows("Transacción abierta"), "la otra sigue como estaba");
}

#[gpui_kit::test]
fn a_failed_transaction_cannot_be_confirmed_when_closing(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    enter(&mut f);
    begin(&mut f);
    f.write("editor", "nada");
    f.click("run");
    f.wait_status("Orden desconocida.");
    f.click(("close-tab", 0_usize));
    f.click("commit-leave");
    assert!(f.exists("leave"), "el botón no hace nada");
}

#[gpui_kit::test]
fn closing_the_window_asks_for_open_transactions(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    enter(&mut f);
    begin(&mut f);
    assert!(!f.close_window());
    f.click("stay");
    assert!(!f.close_window());
    f.click("commit-leave");
    f.wait("que se cierre la ventana", |f| !f.is_open());
}

#[gpui_kit::test]
fn closing_the_window_without_transactions_does_not_ask(cx: &mut TestAppContext) {
    let (mut f, _stores) = open(cx);
    enter(&mut f);
    assert!(f.close_window());
}

#[gpui_kit::test]
fn production_asks_before_destroying(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    create(&mut f, true);
    assert!(!f.exists(("production", 0_usize)));
    f.click(("edit", 0_usize));
    f.click("production");
    f.click("save");
    f.wait("la marca", |f| f.exists(("production", 0_usize)));
    assert!(stores.workspace.list().unwrap()[0].production);

    f.click(("open", 0_usize));
    f.wait("la consulta", |f| f.exists("run"));
    assert!(f.exists("production"));
    f.write("editor", "rows 2");
    f.click("run");
    f.wait_status("2 filas");
    f.write("editor", "rows 1;\ndelete from t");
    f.click("run-all");
    assert!(f.shows(
        "Es una conexión de producción: línea 2, un DELETE sin WHERE borra todas las filas."
    ));
    f.click("dont-run");
    assert!(f.status().contains("2 filas"), "no se ejecutó nada");
    f.click("run-all");
    f.click("run-anyway");
    f.wait_status("Línea 2: Orden desconocida.");
}

#[gpui_kit::test]
fn a_connection_has_the_color_of_its_engine_until_one_is_chosen(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    let chosen = |f: &mut Fixture<'_>| {
        let index = (0..Color::ALL.len()).find(|index| f.checked(("color", *index)));
        Color::ALL[index.unwrap()]
    };
    create(&mut f, true);
    assert_eq!(stores.workspace.list().unwrap()[0].color, None);
    f.click(("open", 0_usize));
    f.wait("la consulta", |f| f.exists("run"));
    assert_eq!(f.label("connection-color"), "Color: Azul");
    f.click("back");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));

    f.click(("edit", 0_usize));
    assert!(f.checked("postgres") && !f.checked("mysql"));
    assert_eq!(chosen(&mut f), Color::Blue);
    f.click("mysql");
    assert!(f.checked("mysql") && !f.checked("postgres"));
    assert_eq!(chosen(&mut f), Color::Orange);
    let pink = Color::ALL.iter().position(|color| *color == Color::Pink);
    f.click(("color", pink.unwrap()));
    // El elegido ya no depende del motor. Con las flechas también se cambia.
    f.click("mysql");
    f.press("left");
    assert!(f.checked("postgres"));
    assert_eq!(chosen(&mut f), Color::Pink);
    f.click("save");
    f.wait("la lista", |f| f.exists(("open", 0_usize)));
    assert_eq!(stores.workspace.list().unwrap()[0].color, Some(Color::Pink));
    f.click(("open", 0_usize));
    f.wait("la consulta", |f| f.exists("run"));
    assert_eq!(f.label("connection-color"), "Color: Rosa");
}

#[gpui_kit::test]
fn panes_keep_the_size_they_were_given(cx: &mut TestAppContext) {
    let (mut f, stores) = open(cx);
    create(&mut f, true);
    f.click(("open", 0_usize));
    f.wait("la consulta", |f| f.exists("run"));
    let before = f.bounds("editor").size.height;
    f.drag_bottom("editor", 100.);
    let after = f.bounds("editor").size.height;
    assert!(
        (after - before - px(100.)).abs() < px(3.),
        "{before} {after}"
    );
    // También en las pestañas nuevas.
    f.click("new-tab");
    assert_eq!(f.bounds("editor").size.height, after);
    f.wait("que se guarde", |_| {
        !stores.workspace.panes().unwrap().is_empty()
    });
    f.click("back");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    f.click(("open", 0_usize));
    f.wait("la consulta", |f| f.exists("run"));
    assert_eq!(f.bounds("editor").size.height, after);

    // En una ventana más pequeña que aquella sigue habiendo sitio para todo.
    f.click("back");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    stores.workspace.save_pane("editor", 1900).unwrap();
    f.click(("open", 0_usize));
    f.wait("la consulta", |f| f.exists("run"));
    assert!(f.bounds("status").bottom() <= px(800.));
}

/// Elige un archivo y espera a que se lea. Hay que conservarlo: se lee otra vez al importar.
#[must_use]
fn choose(
    f: &mut Fixture<'_>,
    button: impl Into<gpui_kit::ElementId>,
    text: &str,
) -> tempfile::NamedTempFile {
    let file = tempfile::Builder::new().suffix(".csv").tempfile().unwrap();
    std::fs::write(file.path(), text).unwrap();
    f.click(button);
    f.choose_file(file.path());
    f.wait("la lectura", |f| {
        let status = f.label("import-status");
        !status.is_empty() && !status.contains("Leyendo")
    });
    file
}

#[gpui_kit::test]
fn rows_are_imported_into_a_table(cx: &mut TestAppContext) {
    // La única que el motor simulado sabe describir.
    let engine = MockConnector::new(Profile::Relational).with_table("tabla", &["id"], &[]);
    let (mut f, _) = open_with(cx, engine);
    enter(&mut f);
    f.wait("los esquemas", |f| f.exists(("node", 0_usize)));
    f.click(("node", 0_usize));
    f.wait("las tablas", |f| f.exists(("import", 1_usize)));
    let _file = choose(&mut f, ("import", 1_usize), "ID;otra\n1;a\n2;b\n");
    assert_eq!(f.label("import-status"), "El archivo tiene 2 filas.");
    assert!(f.shows("Se añaden todas las filas o ninguna."));
    f.click("start-import");
    f.wait("el final", |f| {
        f.label("import-status") == "Importado: 2 filas."
    });
    // Las pestañas siguen ahí, y se puede volver a la importación.
    f.click(("tab", 0_usize));
    assert!(f.exists("run"));
    f.click("importing");
    f.click("close-import");
    assert!(f.exists("run") && !f.exists("importing"));

    let _file = choose(&mut f, ("import", 1_usize), "id,nombre\n1,a\n2,imposible\n");
    f.click("start-import");
    let failed = "Línea 3: Orden desconocida. No se ha importado nada.";
    f.wait("el fallo", |f| f.label("import-status") == failed);
}

#[gpui_kit::test]
fn a_file_with_statements_is_run(cx: &mut TestAppContext) {
    let (mut f, _) = open(cx);
    enter(&mut f);
    f.wait("el botón", |f| f.exists("run-file"));
    let _file = choose(&mut f, "run-file", "write;\nwrite;\nsleep 600000;");
    assert_eq!(f.label("import-status"), "El archivo tiene 3 sentencias.");
    f.click("start-import");
    f.wait("el avance", |f| {
        f.label("import-status").starts_with("2 de 3")
    });
    // Salir la cortaría.
    f.click("back");
    assert!(f.exists("leave"));
    f.click("stay");
    f.click("cancel-import");
    f.wait("el final", |f| {
        f.label("import-status") == "Cancelado. No se ha guardado nada."
    });
}

#[gpui_kit::test]
fn every_database_of_the_server_can_be_used(cx: &mut TestAppContext) {
    let engine = MockConnector::new(Profile::Relational);
    let engine = engine.with_tables(0).with_databases(&["archivo", "tienda"]);
    let (mut f, stores) = open_with(cx, engine);
    enter(&mut f);
    assert!(!f.exists("database"), "solo se ve la de la conexión");
    f.click("back");
    f.wait("la lista", |f| f.exists(("profile", 0_usize)));
    f.click(("edit", 0_usize));
    f.click("all-databases");
    f.click("save");
    f.wait("la lista", |f| f.exists(("open", 0_usize)));
    f.click(("open", 0_usize));
    f.wait("las bases de datos", |f| f.shows("archivo, base de datos"));
    f.wait("la propia, abierta", |f| f.shows("principal, esquema"));
    assert!(f.shows("Base de datos: tienda"));

    // Una tabla de otra se lee en una pestaña conectada a ella.
    f.click(("node", 0_usize));
    f.wait("su esquema", |f| {
        f.label("database").ends_with("tienda") && f.exists(("node", 3_usize))
    });
    f.click(("node", 1_usize));
    f.wait("su tabla", |f| f.shows("solo_archivo, tabla"));
    f.click(("data", 2_usize));
    f.wait_status("1000 filas");
    assert!(f.shows("Base de datos: archivo"));

    // Lo siguiente se abre en la misma, y se recuerda.
    f.click("new-tab");
    assert!(f.shows("Base de datos: archivo"));
    f.write("editor", "begin");
    f.advance(SAVE_DELAY);
    let id = stores.workspace.list().unwrap()[0].id.clone();
    f.wait("las pestañas", |_| {
        let (tabs, _) = stores.workspace.open_tabs(&id).unwrap();
        let places: Vec<_> = tabs.iter().map(|tab| tab.database.as_deref()).collect();
        places.ends_with(&[Some("archivo"), Some("archivo")])
    });

    // Con una transacción abierta no se cambia.
    f.click("run");
    f.wait_status("Hecho");
    let choose = |f: &mut Fixture<'_>| {
        f.click("database");
        f.wait("el menú", |f| f.exists("popup-menu"));
        // La segunda.
        f.click(1_usize);
    };
    choose(&mut f);
    f.wait("el aviso", |f| f.exists("failure"));
    assert!(f.shows("Base de datos: archivo"));
    f.click("rollback");
    f.wait_status("revertid");
    choose(&mut f);
    f.wait("la otra", |f| f.shows("Base de datos: tienda"));
    f.click("run");
    f.wait_status("Hecho");
}
