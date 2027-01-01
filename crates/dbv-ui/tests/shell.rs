//! Conexiones guardadas, desde la ventana principal.

mod common;

use std::sync::Arc;

use common::Fixture;
use dbv_app::connections::Connections;
use dbv_core::{
    connector::{
        BoxFuture, Connector, Credentials, DbResult, Session, SessionState, Stage, Target,
        TestReport,
    },
    error::{DbError, ErrorKind},
    profile::ProfileStore as _,
    results::Limits,
};
use dbv_driver_mock::{MockConnector, Profile, memory::MemorySecrets};
use dbv_storage::workspace::Workspace;
use dbv_ui::shell::Shell;
use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

/// Hace de PostgreSQL: solo acepta la contraseña «clave».
struct FakePostgres(MockConnector);

fn rejected() -> DbError {
    let kind = ErrorKind::Connect(Stage::Authentication);
    DbError::new(kind, "Contraseña incorrecta.", SessionState::Lost)
}

impl Connector for FakePostgres {
    fn id(&self) -> &'static str {
        "postgres"
    }

    fn preview(&self, object: &[String]) -> String {
        self.0.preview(object)
    }

    fn test<'a>(&'a self, t: &'a Target, c: &'a Credentials) -> BoxFuture<'a, TestReport> {
        if c.password.expose() == "clave" {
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
        if credentials.password.expose() == "clave" {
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
    let stores = Stores {
        workspace: Arc::new(Workspace::in_memory()),
        secrets: Arc::default(),
    };
    let fixture = common::open(cx, |runtime, _, cx| {
        let engine = FakePostgres(MockConnector::new(Profile::Relational));
        let connections = Connections::new(
            runtime.clone(),
            vec![Arc::new(engine)],
            stores.workspace.clone(),
            stores.secrets.clone(),
            common::results(Limits::default()),
        );
        cx.new(|cx| Shell::new(connections, None, cx))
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
