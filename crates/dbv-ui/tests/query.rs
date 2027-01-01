//! Recorrido completo: se pulsa en la interfaz y se comprueba lo que muestra.

mod common;

use std::sync::Arc;

use common::Fixture;
use dbv_app::tab::Tab;
use dbv_core::{
    capabilities::Syntax,
    connector::{Credentials, Target},
    results::Limits,
};
use dbv_driver_mock::{MockConnector, Profile};
use dbv_ui::{
    grid::Grid,
    query::{self, QueryView},
};
use gpui_kit::{
    AppContext as _, Entity, TestAppContext, component::table::TableState, test::TestWindowExt as _,
};
use tokio::runtime::Handle;

fn tab(runtime: &Handle, limits: Limits) -> Tab {
    let connector = MockConnector::new(Profile::Relational);
    tab_of(connector, runtime, limits)
}

fn tab_of(connector: MockConnector, runtime: &Handle, limits: Limits) -> Tab {
    Tab::open(
        runtime,
        Arc::new(connector),
        Target::default(),
        Credentials::default(),
        common::results(limits),
    )
}

fn open<'a>(cx: &'a mut TestAppContext, text: &str, limits: Limits) -> Fixture<'a> {
    common::open(cx, |runtime, window, cx| {
        let tab = tab(runtime, limits);
        cx.new(|cx| QueryView::new(tab, text, window, cx))
    })
}

#[gpui_kit::test]
fn running_a_query_fills_the_table(cx: &mut TestAppContext) {
    let mut f = open(cx, "rows 20", Limits::default());
    f.click("run");
    f.wait_status("20 filas");
    assert!(f.shows("nombre"));
    assert!(f.shows("fila 1"));
    assert!(f.shows("NULL"));
    assert!(f.shows("3.10"));
}

#[gpui_kit::test]
fn scrolling_reads_more_rows_and_recovers_the_first(cx: &mut TestAppContext) {
    // Con tan poca memoria, las primeras filas acaban en disco.
    let limits = Limits {
        per_result: 100_000,
        total: 1_000_000,
    };
    let mut f = open(cx, "rows 100000", limits);
    f.click("run");
    f.wait_status("hay más");
    assert!(f.shows("fila 1"));
    for target in [2_000, 4_000, 6_000] {
        f.wait("más filas", |f| {
            f.scroll(1_000_000.);
            f.received() > target
        });
    }
    f.wait("la última fila", |f| {
        f.scroll(1_000_000.);
        let last = f.received() - 1;
        f.shows(&last.to_string())
    });
    f.scroll(-1_000_000.);
    f.wait("fila 1", |f| f.shows("fila 1"));
}

#[gpui_kit::test]
fn a_query_can_be_cancelled_and_another_one_run(cx: &mut TestAppContext) {
    let mut f = open(cx, "sleep 600000", Limits::default());
    f.click("run");
    f.wait_status("Ejecutando");
    f.click("cancel");
    f.wait_status("Consulta cancelada");

    f.write("editor", "rows 3");
    // El atajo equivale al botón.
    f.update(|window, cx| window.press(query::RUN_KEYS, cx));
    f.wait_status("3 filas");
    assert!(f.shows("fila 2"));
}

#[gpui_kit::test]
fn a_new_result_replaces_the_previous_one(cx: &mut TestAppContext) {
    let mut f = open(cx, "rows 100000", Limits::default());
    f.click("run");
    f.wait_status("hay más");
    f.scroll(300.);
    assert!(!f.shows("fila 1"));
    f.write("editor", "rows 90");
    f.click("run");
    f.wait_status("90 filas");
    assert!(f.shows("fila 1"));
}

#[gpui_kit::test]
fn an_error_is_shown(cx: &mut TestAppContext) {
    let mut f = open(cx, "nada", Limits::default());
    f.click("run");
    f.wait_status("Orden desconocida.");
}

#[gpui_kit::test]
fn a_script_shows_every_result(cx: &mut TestAppContext) {
    let mut f = open(cx, "write; rows 3;\nrows 20", Limits::default());
    f.click("run-all");
    f.wait_status("3 sentencias en");
    assert!(f.status().contains("3 filas"));
    f.click(("result", 1_usize));
    f.wait_status("20 filas");
    assert!(f.shows("fila 11"));
    // Un resultado largo se lee al mirarlo, aunque no sea el primero.
    f.write("editor", "rows 1; rows 100000");
    f.update(|window, cx| window.press(query::RUN_ALL_KEYS, cx));
    f.wait_status("1 fila. El último resultado tiene más.");
    f.click(("result", 1_usize));
    f.wait("más filas", |f| {
        f.scroll(1_000_000.);
        f.received() > 3_000
    });
}

#[gpui_kit::test]
fn only_the_statement_at_the_cursor_runs(cx: &mut TestAppContext) {
    let mut f = open(cx, "", Limits::default());
    // El cursor queda al final, detrás del último separador.
    f.write("editor", "rows 3; rows 7;");
    f.click("run");
    f.wait_status("7 filas");
    assert!(!f.exists(("result", 0_usize)));
    f.update(|window, cx| {
        window.click("editor", cx);
        window.press(common::SELECT_ALL, cx);
    });
    f.click("run");
    f.wait_status("2 sentencias en");
}

#[gpui_kit::test]
fn an_error_says_its_line(cx: &mut TestAppContext) {
    let mut f = open(cx, "rows 3;\n\nnada;\nrows 1", Limits::default());
    f.click("run-all");
    f.wait_status("Línea 3: Orden desconocida.");
    assert!(f.shows("fila 1"), "se conserva lo anterior al fallo");
}

#[gpui_kit::test]
fn a_query_is_formatted_and_can_be_undone(cx: &mut TestAppContext) {
    let mut view = None;
    let mut f = common::open(cx, |runtime, window, cx| {
        let tab = tab(runtime, Limits::default());
        let query = cx.new(|cx| QueryView::new(tab, "", window, cx));
        view.insert(query).clone()
    });
    let view = view.unwrap();
    let written = |f: &mut Fixture<'_>| f.update(|_, cx| view.read(cx).text(cx));
    let text = "select a,b from t;\ncreate procedure p() begin select   1; end";
    f.write("editor", text);
    f.update(|window, cx| window.press(query::FORMAT_KEYS, cx));
    let formatted = "select\n  a,\n  b\nfrom\n  t;\ncreate procedure p() begin select   1; end";
    f.wait("el formato", |f| written(f) == formatted);
    assert!(f.shows("Alguna sentencia se ha dejado como estaba, para no cambiar lo que hace."));
    f.update(|window, cx| window.press(common::UNDO, cx));
    assert_eq!(written(&mut f), text);
}

#[gpui_kit::test]
fn manual_mode_waits_for_the_user(cx: &mut TestAppContext) {
    let mut f = open(cx, "write", Limits::default());
    assert!(f.shows("Sin conectar"));
    assert!(!f.exists("commit"));
    f.click("manual");
    f.click("run");
    f.wait_status("1 fila afectada");
    assert!(f.shows("Transacción abierta"));
    f.click("commit");
    f.wait_status("Cambios confirmados.");
    assert!(f.shows("Conectada"));

    f.write("editor", "nada");
    f.click("run");
    f.wait_status("Orden desconocida.");
    assert!(f.shows("Transacción fallida: reviértela"));
    // Confirmar no haría nada: el botón está desactivado.
    f.click("commit");
    assert!(f.status().contains("Orden desconocida."));
    f.click("rollback");
    f.wait_status("Cambios revertidos.");
}

#[gpui_kit::test]
fn a_statement_that_commits_silently_asks_first(cx: &mut TestAppContext) {
    let mut f = common::open(cx, |runtime, window, cx| {
        let connector = MockConnector::new(Profile::Relational).with_syntax(Syntax::MYSQL);
        let tab = tab_of(connector, runtime, Limits::default());
        cx.new(|cx| QueryView::new(tab, "create table t", window, cx))
    });
    f.click("run");
    f.wait_status("Orden desconocida.");
    f.write("editor", "write; create table t");
    f.click("manual");
    f.click("run-all");
    assert!(f.exists("run-anyway"));
    f.click("dont-run");
    assert!(!f.exists("run-anyway"));
    assert!(f.status().contains("Orden desconocida."));
    f.click("run-all");
    f.click("run-anyway");
    f.wait_status("Orden desconocida.");
    assert!(f.shows("Transacción fallida: reviértela"));
}

#[gpui_kit::test]
fn a_result_is_exported(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let mut f = open(cx, "rows 20000", Limits::default());
    assert!(!f.exists("export-csv"));
    f.click("run");
    f.wait_status("hay más");
    let path = directory.path().join("filas.csv");
    f.click("export-csv");
    f.choose_path(&path);
    let done = format!("Exportado a {}: 20000 filas.", path.display());
    f.wait(&done, |f| f.shows(&done));
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 20_001);
    f.click("close-export");
    assert!(!f.exists("export"));

    f.click("export-json");
    f.choose_path(&directory.path().join("no existe").join("a.json"));
    f.wait("el fallo", |f| f.exists("export"));
    f.wait("el fallo", |f| {
        let label = f.update(|window, cx| {
            window.render_frame(cx);
            window.find("export").label().unwrap_or_default().to_owned()
        });
        label.contains("No se pudo exportar")
    });
}

#[gpui_kit::test]
fn a_cell_is_inspected(cx: &mut TestAppContext) {
    let mut view = None;
    let mut f = common::open(cx, |runtime, window, cx| {
        let tab = tab(runtime, Limits::default());
        let query = cx.new(|cx| QueryView::new(tab, "rows 20", window, cx));
        view.insert(query).clone()
    });
    let table = view
        .unwrap()
        .read_with(f.app(), |view, _| view.table().clone());
    f.click("run");
    f.wait_status("20 filas");
    f.click("inspect");
    assert!(f.shows("Elige una celda."));
    let select = |f: &mut Fixture<'_>, row, column| {
        f.update(|_, cx| {
            table.update(cx, |table, cx| table.set_selected_cell(row, column, cx));
        });
    };
    select(&mut f, 4, 1);
    f.wait("el valor", |f| f.shows("text. 6 caracteres"));
    f.click("copy-value");
    let copied = f.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("fila 4"));
    // Otro resultado deja de mostrar el valor anterior.
    f.write("editor", "rows 3");
    f.click("run");
    f.wait("el cambio", |f| f.shows("Elige una celda."));
    f.click("close-inspector");
    assert!(!f.exists("value-note"));
}

#[gpui_kit::test]
fn a_document_is_inspected_as_a_tree(cx: &mut TestAppContext) {
    let mut view = None;
    let mut f = common::open(cx, |runtime, window, cx| {
        let connector = MockConnector::new(Profile::Document);
        let tab = tab_of(connector, runtime, Limits::default());
        let query = cx.new(|cx| QueryView::new(tab, "rows 3", window, cx));
        view.insert(query).clone()
    });
    let table = view
        .unwrap()
        .read_with(f.app(), |view, _| view.table().clone());
    f.click("run");
    f.wait_status("3 filas");
    f.click("inspect");
    f.update(|_, cx| table.update(cx, |table, cx| table.set_selected_cell(0, 0, cx)));
    f.wait("el árbol", |f| f.exists(("part", 0_usize)));
    f.click("as-text");
    assert!(!f.exists(("part", 0_usize)));
    f.click("as-text");
    assert!(f.exists(("part", 0_usize)));
}

#[gpui_kit::test]
fn filtering_says_over_which_rows(cx: &mut TestAppContext) {
    let mut view = None;
    let mut f = common::open(cx, |runtime, window, cx| {
        let tab = tab(runtime, Limits::default());
        let query = cx.new(|cx| QueryView::new(tab, "rows 20000", window, cx));
        view.insert(query).clone()
    });
    let table = view
        .unwrap()
        .read_with(f.app(), |view, _| view.table().clone());
    f.click("run");
    f.wait_status("hay más");
    assert!(!f.exists("scope"));
    f.write("filter-rows", "fila 1999");
    f.advance(query::FILTER_DELAY);
    f.wait("el filtro", |f| f.exists("scope") && !f.shows("fila 1"));
    f.wait("el alcance", |f| {
        f.update(|window, cx| {
            window.render_frame(cx);
            let scope = window.find("scope").label().unwrap_or_default().to_owned();
            scope.contains("leídas. El resultado tiene más.")
        })
    });
    // Sin pedir nada más, la lectura sigue en pausa.
    assert!(f.status().contains("hay más"));
    f.click("read-rest");
    f.wait("el resultado entero", |f| f.shows("9 de 20000 filas"));
    assert!(f.shows("fila 19991"));

    f.update(|window, cx| {
        table.update(cx, |table, cx| {
            let sort = gpui_kit::component::table::ColumnSort::Descending;
            use gpui_kit::component::table::TableDelegate as _;
            table.delegate_mut().perform_sort(0, sort, window, cx);
        });
    });
    f.wait("el orden", |f| {
        f.update(|_, cx| table.read(cx).delegate().place(0) == Some(19_998))
    });
    // Un resultado nuevo empieza sin filtro ni orden.
    f.write("editor", "rows 30");
    f.click("run");
    f.wait_status("30 filas");
    f.wait("todas", |f| f.shows("fila 1") && !f.exists("scope"));
}

#[gpui_kit::test]
fn the_plan_is_read_as_text(cx: &mut TestAppContext) {
    let mut f = common::open(cx, |runtime, window, cx| {
        // El motor simulado no tiene planes: hace de ellos lo que sale de «rows».
        let syntax = Syntax {
            explain: "rows ",
            ..Syntax::default()
        };
        let connector = MockConnector::new(Profile::Document).with_syntax(syntax);
        let tab = tab_of(connector, runtime, Limits::default());
        cx.new(|cx| QueryView::new(tab, "", window, cx))
    });
    f.write("editor", "nada;\n3");
    f.click("explain");
    f.wait("el plan", |f| f.shows("Plan"));
    assert!(f.status().contains("3 filas"));
    f.write("editor", "nada;\nmal");
    f.update(|window, cx| window.press(query::EXPLAIN_KEYS, cx));
    f.wait_status("Línea 2: Orden desconocida.");
    f.write("editor", "rows 2");
    f.click("run");
    f.wait_status("2 filas");
    assert!(!f.shows("Plan"));
}

struct Editing<'a> {
    f: Fixture<'a>,
    table: Entity<TableState<Grid>>,
}

/// Ejecuta una consulta y devuelve su tabla.
fn editing<'a>(cx: &'a mut TestAppContext, text: &str) -> Editing<'a> {
    let mut view = None;
    let f = common::open(cx, |runtime, window, cx| {
        let tab = tab(runtime, Limits::default());
        let query = cx.new(|cx| QueryView::new(tab, text, window, cx));
        view.insert(query).clone()
    });
    let table = view.unwrap();
    let table = table.read_with(f.app(), |view, _| view.table().clone());
    let mut editing = Editing { f, table };
    editing.f.click("run");
    editing.f.wait_status("filas en");
    editing
}

impl Editing<'_> {
    fn select(&mut self, row: usize, column: usize) {
        self.f.update(|window, cx| {
            self.table.update(cx, |table, cx| {
                table.set_selected_cell(row, column, cx);
                gpui_kit::Focusable::focus_handle(table, cx).focus(window, cx);
            });
        });
    }

    fn press(&mut self, keys: &str) {
        self.f.update(|window, cx| {
            window.render_frame(cx);
            window.press(keys, cx);
        });
    }

    /// Escribe en la celda sin aceptarla.
    fn type_in(&mut self, row: usize, column: usize, text: &str) {
        self.select(row, column);
        self.press("enter");
        self.f.wait("la celda abierta", |f| f.exists("cell"));
        self.f.update(|window, cx| window.input(text, cx));
    }

    fn label(&mut self, id: &'static str) -> String {
        self.f.update(|window, cx| {
            window.render_frame(cx);
            let found = window.try_find(id);
            let label = found.and_then(|found| found.label().map(str::to_owned));
            label.unwrap_or_default()
        })
    }
}

#[gpui_kit::test]
fn a_cell_is_changed_reviewed_and_applied(cx: &mut TestAppContext) {
    let mut e = editing(cx, "select * from tabla 20");
    e.type_in(1, 1, "nuevo");
    e.press("enter");
    assert!(!e.f.exists("cell"));
    assert!(e.f.shows("nuevo") && !e.f.shows("fila 1"));
    assert_eq!(e.label("changes"), "1 fila con cambios");
    // El tabulador pasa a la celda siguiente.
    e.type_in(2, 1, "otro");
    e.press("tab");
    assert!(e.f.exists("cell"));
    e.f.update(|window, cx| window.input("9.5", cx));
    e.f.click("review-changes");
    assert_eq!(
        e.label("changes"),
        "2 sentencias. Se aplican todas o ninguna."
    );
    assert!(!e.f.exists("insert-row"));
    e.f.click("apply-changes");
    e.f.wait_status("Cambios guardados. 20 filas en");
    // Se releen las filas: el motor simulado no guarda nada.
    assert!(e.f.shows("fila 1") && !e.f.exists("changes"));
}

#[gpui_kit::test]
fn a_conflict_keeps_the_changes(cx: &mut TestAppContext) {
    let mut e = editing(cx, "select * from tabla 20");
    e.type_in(3, 1, "conflicto");
    e.f.click("review-changes");
    e.f.click("apply-changes");
    e.f.wait_status("No se ha aplicado ningún cambio.");
    assert!(e.f.shows("conflicto"));
    assert_eq!(e.label("changes"), "1 fila con cambios");
    // Ejecutar otra cosa los perdería.
    e.f.click("run");
    assert!(e.f.exists("run-anyway"));
    e.f.click("dont-run");
    e.f.click("reload-rows");
    e.f.wait("las filas", |f| f.shows("fila 3"));
    assert!(!e.f.exists("changes"));
}

#[gpui_kit::test]
fn rows_are_added_and_deleted(cx: &mut TestAppContext) {
    let mut e = editing(cx, "select * from tabla 20");
    e.f.click("insert-row");
    e.f.wait("la fila nueva", |f| f.shows("por defecto"));
    e.type_in(0, 1, "añadida");
    e.press("enter");
    e.select(2, 0);
    e.f.click("delete-row");
    assert_eq!(e.label("changes"), "2 filas con cambios");
    // Una fila borrada no se edita.
    e.press("enter");
    assert!(!e.f.exists("cell"));
    assert!(e.label("export").contains("marcada para borrar"));
    e.f.click("undo-change");
    assert_eq!(e.label("changes"), "1 fila con cambios");
    e.select(5, 1);
    e.f.click("set-null");
    assert_eq!(e.label("changes"), "2 filas con cambios");
    e.f.click("discard-changes");
    assert!(!e.f.shows("añadida") && e.f.shows("fila 4"));
}

#[gpui_kit::test]
fn a_wrong_value_stays_open_and_escape_forgets_it(cx: &mut TestAppContext) {
    let mut e = editing(cx, "select * from tabla 20");
    e.type_in(1, 0, "uno");
    e.press("enter");
    assert!(e.f.exists("cell"));
    assert_eq!(e.label("export"), "«id» necesita un número entero.");
    e.press("escape");
    assert!(!e.f.exists("cell") && !e.f.exists("changes") && !e.f.exists("export"));
}

#[gpui_kit::test]
fn what_cannot_be_edited_says_why(cx: &mut TestAppContext) {
    let mut e = editing(cx, "rows 20");
    assert!(!e.f.exists("insert-row"));
    e.select(1, 1);
    e.press("enter");
    assert!(e.label("export").contains("una única tabla"));
    // Se puede ver igualmente.
    assert!(e.f.exists("value-note"));
}

#[gpui_kit::test]
fn long_values_are_edited_apart(cx: &mut TestAppContext) {
    let mut e = editing(cx, "select * from tabla 20");
    e.select(1, 1);
    e.f.click("inspect");
    e.f.click("edit-value");
    e.f.wait("el editor", |f| f.exists("large"));
    e.f.write("large", "una\ndos");
    e.f.click("accept-large");
    assert!(!e.f.exists("large"));
    assert!(e.f.shows("una dos"));
    assert_eq!(e.label("changes"), "1 fila con cambios");
}
