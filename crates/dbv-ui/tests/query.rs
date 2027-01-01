//! Recorrido completo: se pulsa en la interfaz y se comprueba lo que muestra.

mod common;

use std::sync::Arc;

use common::Fixture;
use dbv_app::tab::Tab;
use dbv_core::{
    connector::{Credentials, Target},
    results::Limits,
};
use dbv_driver_mock::{MockConnector, Profile};
use dbv_ui::query::{self, QueryView};
use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

fn open<'a>(cx: &'a mut TestAppContext, text: &str, limits: Limits) -> Fixture<'a> {
    common::open(cx, |runtime, window, cx| {
        let tab = Tab::open(
            runtime,
            Arc::new(MockConnector::new(Profile::Relational)),
            Target::default(),
            Credentials::default(),
            common::results(limits),
        );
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
