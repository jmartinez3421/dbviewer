//! Árbol de objetos contra el conector simulado.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use dbv_app::explorer::{Content, Explorer, Row};
use dbv_core::capabilities::Syntax;
use dbv_core::connector::{
    BoxFuture, Connector, Credentials, DbResult, ObjectKind, ProgramKind, Session, Stage, Target,
    TestReport,
};
use dbv_driver_mock::{MockConnector, Profile};
use tokio::{runtime::Handle, time::timeout};

/// Cuenta las conexiones, y puede fallar en las primeras.
struct Counting {
    inner: MockConnector,
    opened: AtomicUsize,
    failures: usize,
    internal: bool,
}

impl Connector for Counting {
    fn id(&self) -> &'static str {
        self.inner.id()
    }

    fn syntax(&self) -> Syntax {
        Syntax::default()
    }

    fn preview(&self, object: &[String], kind: ObjectKind) -> String {
        self.inner.preview(object, kind)
    }

    fn namespace(&self, target: &Target) -> Vec<String> {
        self.inner.namespace(target)
    }

    fn database(&self, target: &Target) -> Option<String> {
        self.inner.database(target)
    }

    fn is_internal(&self, _: &[String]) -> bool {
        self.internal
    }

    fn test<'a>(&'a self, t: &'a Target, c: &'a Credentials) -> BoxFuture<'a, TestReport> {
        self.inner.test(t, c)
    }

    fn open<'a>(
        &'a self,
        target: &'a Target,
        credentials: &'a Credentials,
    ) -> BoxFuture<'a, DbResult<Box<dyn Session>>> {
        if self.opened.fetch_add(1, Ordering::Relaxed) < self.failures {
            let broken = self.inner.clone().failing_at(Stage::Network);
            return Box::pin(async move { broken.open(target, credentials).await });
        }
        self.inner.open(target, credentials)
    }
}

fn mock() -> MockConnector {
    MockConnector::new(Profile::Relational)
}

fn explore(inner: MockConnector, failures: usize) -> (Explorer, Arc<Counting>) {
    explore_as(inner, failures, false)
}

/// Con `internal`, todos los esquemas son internos del motor.
fn explore_as(inner: MockConnector, failures: usize, internal: bool) -> (Explorer, Arc<Counting>) {
    explore_in(inner, failures, internal, Target::default())
}

fn explore_in(
    inner: MockConnector,
    failures: usize,
    internal: bool,
    target: Target,
) -> (Explorer, Arc<Counting>) {
    let connector = Arc::new(Counting {
        inner,
        opened: AtomicUsize::new(0),
        failures,
        internal,
    });
    let credentials = Credentials::default();
    let explorer = Explorer::open(&Handle::current(), connector.clone(), target, credentials);
    (explorer, connector)
}

/// El árbol como texto, con dos espacios por nivel.
fn draw(rows: &[Row]) -> Vec<String> {
    let draw = |row: &Row| {
        let text = match &row.content {
            Content::Object { name, open, .. } => {
                format!("{}{name}", if *open { "-" } else { "+" })
            }
            Content::Field { name, native_type } => format!("{name}: {native_type}"),
            Content::Key {
                name, definition, ..
            } => format!("{name} {definition}"),
            Content::Folder { kind, count, open } => {
                format!("{}{kind:?} {count}", if *open { "-" } else { "+" })
            }
            Content::Program(program) => format!("{} {}", program.name, program.detail),
            Content::Loading => "…".into(),
            Content::Empty => "(vacío)".into(),
            Content::Note(text) => format!("# {text}"),
            Content::Failed(message) => format!("! {message}"),
        };
        format!("{}{text}", "  ".repeat(row.depth))
    };
    rows.iter().map(draw).collect()
}

fn loading(rows: &[Row]) -> bool {
    rows.iter().any(|row| row.content == Content::Loading)
}

async fn settled(explorer: &Explorer) -> Vec<Row> {
    let mut changes = explorer.changes();
    let wait = changes.wait_for(|_| !loading(&explorer.rows()));
    timeout(Duration::from_secs(10), wait)
        .await
        .expect("el árbol no terminó de cargar")
        .unwrap();
    explorer.rows()
}

fn path(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[tokio::test]
async fn levels_load_when_they_are_opened() {
    let (explorer, connector) = explore(mock().with_tables(2), 0);
    assert_eq!(draw(&explorer.rows()), ["…"]);
    assert_eq!(draw(&settled(&explorer).await), ["+principal"]);

    explorer.toggle(&path(&["principal"]));
    assert_eq!(draw(&explorer.rows()), ["-principal", "  …"]);
    let tables = ["-principal", "  +tabla_000", "  +tabla_001"];
    assert_eq!(draw(&settled(&explorer).await), tables);

    explorer.toggle(&path(&["principal", "tabla_000"]));
    let fields = [
        "-principal",
        "  -tabla_000",
        "    id: integer",
        "    nombre: text",
        "    tabla_000_pkey (id)",
        "  +tabla_001",
    ];
    assert_eq!(draw(&settled(&explorer).await), fields);
    assert_eq!(connector.opened.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn closing_a_level_keeps_what_was_loaded() {
    let (explorer, _) = explore(mock().with_tables(1), 0);
    settled(&explorer).await;
    let schema = path(&["principal"]);
    explorer.toggle(&schema);
    settled(&explorer).await;
    explorer.toggle(&schema);
    assert_eq!(draw(&explorer.rows()), ["+principal"]);
    explorer.toggle(&schema);
    assert_eq!(draw(&explorer.rows()), ["-principal", "  +tabla_000"]);
}

#[tokio::test]
async fn an_empty_level_says_so() {
    let (explorer, _) = explore(mock().with_tables(0), 0);
    settled(&explorer).await;
    explorer.toggle(&path(&["principal"]));
    assert_eq!(draw(&settled(&explorer).await), ["-principal", "  (vacío)"]);
}

#[tokio::test]
async fn every_page_of_a_long_level_arrives() {
    let (explorer, _) = explore(mock(), 0);
    settled(&explorer).await;
    explorer.toggle(&path(&["principal"]));
    assert_eq!(settled(&explorer).await.len(), 251);
}

#[tokio::test]
async fn a_long_level_does_not_hold_up_the_others() {
    let slow = mock()
        .with_tables(10_000)
        .with_latency(Duration::from_millis(20));
    let (explorer, _) = explore(slow, 0);
    settled(&explorer).await;
    explorer.toggle(&path(&["principal"]));
    let mut changes = explorer.changes();
    changes
        .wait_for(|_| explorer.rows().len() > 3)
        .await
        .unwrap();
    explorer.toggle(&path(&["principal", "tabla_000"]));
    let has_fields = |rows: &[Row]| {
        rows.iter()
            .any(|row| matches!(row.content, Content::Field { .. }))
    };
    changes
        .wait_for(|_| has_fields(&explorer.rows()))
        .await
        .unwrap();
    assert!(loading(&explorer.rows()), "la lista larga no ha terminado");
}

#[tokio::test]
async fn the_filter_keeps_matching_objects_and_their_parents() {
    let (explorer, _) = explore(mock(), 0);
    settled(&explorer).await;
    let schema = path(&["principal"]);
    explorer.toggle(&schema);
    settled(&explorer).await;
    explorer.filter("TABLA_01");
    assert_eq!(explorer.rows().len(), 11);
    explorer.filter("nada");
    assert_eq!(draw(&explorer.rows()), Vec::<String>::new());
    explorer.filter(" ");
    assert_eq!(explorer.rows().len(), 251);
    // Un nivel cerrado, pero ya cargado, también se busca.
    explorer.toggle(&schema);
    explorer.filter("tabla_249");
    assert_eq!(draw(&explorer.rows()), ["-principal", "  +tabla_249"]);
}

#[tokio::test]
async fn the_filter_reads_levels_that_were_never_opened() {
    let (explorer, _) = explore(mock(), 0);
    settled(&explorer).await;
    explorer.filter("tabla_249");
    assert_eq!(draw(&explorer.rows()), ["-principal", "  …"]);
    let found = ["-principal", "  +tabla_249"];
    assert_eq!(draw(&settled(&explorer).await), found);

    // También después de actualizar, y no los deja abiertos.
    explorer.refresh();
    assert_eq!(draw(&settled(&explorer).await), found);
    explorer.filter("");
    assert_eq!(draw(&explorer.rows()), ["+principal"]);
}

#[tokio::test]
async fn the_filter_does_not_read_internal_levels_nor_hide_them() {
    let (explorer, _) = explore_as(mock(), 0, true);
    settled(&explorer).await;
    explorer.filter("tabla_249");
    assert_eq!(draw(&explorer.rows()), ["+principal"]);
    explorer.toggle(&path(&["principal"]));
    let found = ["-principal", "  +tabla_249"];
    assert_eq!(draw(&settled(&explorer).await), found);
}

#[tokio::test]
async fn clearing_the_filter_abandons_the_search() {
    let slow = mock()
        .with_tables(10_000)
        .with_latency(Duration::from_millis(20));
    let (explorer, _) = explore(slow, 0);
    settled(&explorer).await;
    explorer.filter("tabla_9999");
    let mut changes = explorer.changes();
    changes.changed().await.unwrap();
    explorer.filter("");
    // Al abrirlo se lee desde el principio, sin repetir ni perder nada.
    tokio::time::sleep(Duration::from_millis(100)).await;
    explorer.toggle(&path(&["principal"]));
    assert_eq!(draw(&explorer.rows()), ["-principal", "  …"]);
    assert_eq!(settled(&explorer).await.len(), 10_001);
}

#[tokio::test]
async fn refreshing_reads_the_open_levels_again() {
    let (explorer, connector) = explore(mock().with_tables(1), 0);
    settled(&explorer).await;
    explorer.toggle(&path(&["principal"]));
    settled(&explorer).await;
    explorer.refresh();
    assert_eq!(draw(&explorer.rows()), ["…"]);
    let rows = settled(&explorer).await;
    assert_eq!(draw(&rows), ["-principal", "  +tabla_000"]);
    assert_eq!(connector.opened.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_failure_is_shown_and_refreshing_tries_again() {
    let (explorer, _) = explore(mock(), 1);
    let rows = settled(&explorer).await;
    assert_eq!(draw(&rows), ["! Fallo simulado al conectar."]);
    explorer.refresh();
    assert_eq!(draw(&settled(&explorer).await), ["+principal"]);
}

#[tokio::test]
async fn a_connection_closed_while_idle_is_opened_again() {
    let (explorer, connector) = explore(mock().with_tables(1).dropping_after(1), 0);
    settled(&explorer).await;
    explorer.toggle(&path(&["principal"]));
    let rows = settled(&explorer).await;
    assert_eq!(draw(&rows), ["-principal", "  +tabla_000"]);
    assert_eq!(connector.opened.load(Ordering::Relaxed), 2);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_stops_answering_does_not_load_forever() {
    let (explorer, _) = explore(mock().with_latency(Duration::from_secs(10)), 0);
    let mut changes = explorer.changes();
    changes
        .wait_for(|_| !loading(&explorer.rows()))
        .await
        .unwrap();
    let rows = draw(&explorer.rows());
    assert_eq!(rows, ["! El servidor no respondió en 15 segundos."]);
}

#[tokio::test]
async fn the_definition_is_read_while_a_long_level_loads() {
    let slow = mock()
        .with_tables(10_000)
        .with_latency(Duration::from_millis(20));
    let (explorer, _) = explore(slow, 0);
    settled(&explorer).await;
    explorer.toggle(&path(&["principal"]));
    let definition = explorer.definition(&path(&["principal", "tabla_000"]));
    let definition = definition.await.unwrap();
    assert_eq!(definition, "create table principal.tabla_000");
    assert!(loading(&explorer.rows()));
}

#[tokio::test]
async fn a_definition_that_cannot_be_read_is_an_error() {
    let (explorer, _) = explore(MockConnector::new(Profile::Document), 0);
    let definition = explorer.definition(&path(&["principal", "coleccion_000"]));
    assert!(definition.await.is_err());
    // Y no espera para siempre si el árbol se cierra.
    let definition = explorer.definition(&path(&["principal", "coleccion_000"]));
    drop(explorer);
    assert!(definition.await.is_err());
}

/// Una función, un procedimiento y un disparador, además de una tabla.
fn programs() -> MockConnector {
    mock()
        .with_tables(1)
        .with_program(ProgramKind::Function, "total(integer)", "numeric")
        .with_program(ProgramKind::Function, "total(text)", "numeric")
        .with_program(ProgramKind::Procedure, "cerrar()", "")
        .with_program(ProgramKind::Trigger, "avisar", "after insert")
}

#[tokio::test]
async fn routines_are_grouped_after_the_tables() {
    let (explorer, _) = explore(programs(), 0);
    settled(&explorer).await;
    explorer.toggle(&path(&["principal"]));
    let rows = settled(&explorer).await;
    let closed = [
        "-principal",
        "  +tabla_000",
        "  +Function 2",
        "  +Procedure 1",
    ];
    assert_eq!(draw(&rows), closed);

    explorer.toggle(&rows[2].path);
    let opened = [
        "-principal",
        "  +tabla_000",
        "  -Function 2",
        "    total(integer) numeric",
        "    total(text) numeric",
        "  +Procedure 1",
    ];
    let rows = explorer.rows();
    assert_eq!(draw(&rows), opened);
    assert_eq!(rows[4].path, path(&["principal", "total(text)"]));
    let source = explorer.source(&rows[4].path, ProgramKind::Function);
    assert_eq!(
        source.await.unwrap(),
        "create function principal.total(text)"
    );

    // La carpeta sigue abierta después de actualizar.
    explorer.refresh();
    assert_eq!(draw(&settled(&explorer).await), opened);
}

#[tokio::test]
async fn triggers_are_part_of_their_table() {
    let (explorer, _) = explore(programs(), 0);
    settled(&explorer).await;
    explorer.toggle(&path(&["principal"]));
    settled(&explorer).await;
    explorer.toggle(&path(&["principal", "tabla_000"]));
    let rows = settled(&explorer).await;
    assert_eq!(draw(&rows)[5], "    avisar after insert");
    assert_eq!(rows[5].path, path(&["principal", "tabla_000", "avisar"]));
}

#[tokio::test]
async fn the_filter_finds_routines_in_closed_folders() {
    let (explorer, _) = explore(programs(), 0);
    settled(&explorer).await;
    explorer.toggle(&path(&["principal"]));
    settled(&explorer).await;
    explorer.filter("TOTAL(T");
    let found = ["-principal", "  -Function 2", "    total(text) numeric"];
    assert_eq!(draw(&explorer.rows()), found);
}

/// Cada sesión solo ve su base de datos. La de la conexión es «tienda».
fn databases(names: &[&str], all: bool) -> (Explorer, Arc<Counting>) {
    let option = (Target::ALL_DATABASES.to_owned(), all.to_string());
    let target = Target {
        database: "tienda".into(),
        options: [option].into(),
        ..Target::default()
    };
    explore_in(
        mock().with_tables(0).with_databases(names),
        0,
        false,
        target,
    )
}

#[tokio::test]
async fn only_the_own_database_is_shown_unless_asked() {
    let (explorer, connector) = databases(&["archivo", "tienda"], false);
    let rows = settled(&explorer).await;
    assert_eq!(draw(&rows), ["+principal"]);
    assert_eq!(rows[0].path, path(&["tienda", "principal"]));
    explorer.toggle(&rows[0].path);
    let own = ["-principal", "  +solo_tienda"];
    assert_eq!(draw(&settled(&explorer).await), own);
    assert!(!explorer.shows_databases());

    // Una pestaña puede seguir en otra: se sugieren sus tablas, sin enseñarlas aquí.
    let completer = explorer.completer_in(Some("archivo"));
    let text = "select * from solo_";
    let found = completer.suggest(text.into(), text.len()).await;
    assert_eq!(found.items[0].label, "solo_archivo");
    explorer.filter("solo");
    assert_eq!(draw(&settled(&explorer).await), own);
    assert_eq!(connector.opened.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn every_database_is_read_with_its_own_connection() {
    let (explorer, connector) = databases(&["archivo", "tienda"], true);
    // La de la conexión ya está abierta.
    let rows = settled(&explorer).await;
    assert_eq!(draw(&rows), ["+archivo", "-tienda", "  +principal"]);
    assert_eq!(explorer.databases(), ["archivo", "tienda"]);
    assert_eq!(connector.opened.load(Ordering::Relaxed), 1);

    explorer.toggle(&path(&["archivo"]));
    settled(&explorer).await;
    explorer.toggle(&path(&["archivo", "principal"]));
    settled(&explorer).await;
    explorer.toggle(&path(&["archivo", "principal", "solo_archivo"]));
    let rows = settled(&explorer).await;
    let opened = [
        "-archivo",
        "  -principal",
        "    -solo_archivo",
        "      id: text",
        "      solo_archivo_pkey (id)",
        "+tienda",
    ];
    assert_eq!(draw(&rows)[..4], opened[..4]);
    let definition = explorer.definition(&rows[2].path).await.unwrap();
    assert_eq!(definition, "create table principal.solo_archivo");
    assert_eq!(connector.opened.load(Ordering::Relaxed), 2);

    explorer.refresh();
    assert_eq!(settled(&explorer).await, rows);
}

#[tokio::test]
async fn the_filter_visits_each_database_once() {
    let names = ["a", "b", "c", "d", "e", "tienda"];
    let (explorer, connector) = databases(&names, true);
    settled(&explorer).await;
    explorer.filter("solo_d");
    let found = ["-d", "  -principal", "    +solo_d"];
    assert_eq!(draw(&settled(&explorer).await), found);
    assert_eq!(connector.opened.load(Ordering::Relaxed), names.len());
}
