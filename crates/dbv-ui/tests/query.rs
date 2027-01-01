//! Recorrido completo: se pulsa en la interfaz y se comprueba lo que muestra.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use dbv_app::tab::Tab;
use dbv_core::{
    connector::{Credentials, Target},
    results::{Limits, ResultStore},
};
use dbv_driver_mock::{MockConnector, Profile};
use dbv_storage::spill::EncryptedSpills;
use dbv_ui::query::{self, QueryView};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ScrollDelta, TestAppContext, Window,
    base::Root,
    point, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use tokio::runtime::Runtime;

const SELECT_ALL: &str = if cfg!(target_os = "macos") {
    "cmd-a"
} else {
    "ctrl-a"
};

/// La interfaz usa el reloj simulado de GPUI; el coordinador, hilos y disco reales.
struct Fixture<'a> {
    cx: &'a mut TestAppContext,
    window: AnyWindowHandle,
    // Se descarta al final, cuando ya no quedan tareas de la pestaña.
    _runtime: Runtime,
}

fn open<'a>(cx: &'a mut TestAppContext, text: &str, limits: Limits) -> Fixture<'a> {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        query::init(cx);
    });
    let runtime = Runtime::new().unwrap();
    let spills = EncryptedSpills::new(std::env::temp_dir(), EncryptedSpills::DEFAULT_LIMIT);
    let tab = Tab::open(
        runtime.handle(),
        Arc::new(MockConnector::new(Profile::Relational)),
        Target::default(),
        Credentials::default(),
        Arc::new(ResultStore::new(limits, Box::new(spills))),
    );
    let window = cx.open_window(size(px(900.), px(600.)), |window, cx| {
        let view = cx.new(|cx| QueryView::new(tab, text, window, cx));
        Root::new(view, window, cx)
    });
    Fixture {
        cx,
        window: window.into(),
        _runtime: runtime,
    }
}

impl Fixture<'_> {
    fn update<R>(&mut self, update: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        self.cx
            .update_window(self.window, |_, window, cx| update(window, cx))
            .unwrap()
    }

    fn click(&mut self, id: &'static str) {
        self.update(|window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        });
    }

    fn status(&mut self) -> String {
        self.update(|window, cx| {
            window.render_frame(cx);
            let status = window.find("status");
            status.label().unwrap_or_default().to_owned()
        })
    }

    #[track_caller]
    fn wait(&mut self, what: &str, mut condition: impl FnMut(&mut Self) -> bool) {
        let limit = Instant::now() + Duration::from_secs(10);
        while !condition(self) {
            let status = self.status();
            assert!(Instant::now() < limit, "no llegó: {what}; estado: {status}");
            std::thread::sleep(Duration::from_millis(2));
            self.cx.run_until_parked();
        }
    }

    #[track_caller]
    fn wait_status(&mut self, text: &str) {
        self.wait(text, |f| f.status().contains(text));
    }

    fn shows(&mut self, cell: &str) -> bool {
        self.update(|window, cx| {
            window.render_frame(cx);
            !window.find_all_by_label(cell).is_empty()
        })
    }

    /// Filas que dice haber recibido.
    fn received(&mut self) -> u64 {
        let status = self.status();
        let mut words = status.split(' ');
        words.find_map(|word| word.parse().ok()).unwrap_or(0)
    }

    fn scroll(&mut self, rows: f32) {
        self.update(|window, cx| {
            let delta = ScrollDelta::Lines(point(0., -rows));
            window.scroll("table-inner", delta, cx);
        });
    }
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

    f.update(|window, cx| {
        window.click("input-state", cx);
        window.press(SELECT_ALL, cx);
        window.input("rows 3", cx);
        // El atajo equivale al botón.
        window.press(query::RUN_KEYS, cx);
    });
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
    f.update(|window, cx| {
        window.click("input-state", cx);
        window.press(SELECT_ALL, cx);
        window.input("rows 90", cx);
    });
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
