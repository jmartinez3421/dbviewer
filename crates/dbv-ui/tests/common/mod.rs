//! Una ventana de prueba y cómo manejarla.
//!
//! La interfaz usa el reloj simulado de GPUI; el coordinador, hilos y disco reales.
#![allow(dead_code, reason = "cada archivo de pruebas usa una parte")]

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use dbv_core::results::{Limits, ResultStore};
use dbv_storage::spill::EncryptedSpills;
use dbv_ui::{query, workbench};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, Modifiers, MouseButton, Pixels,
    Render, ScrollDelta, TestAppContext, VisualTestContext, Window,
    base::Root,
    point, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use tokio::runtime::{Handle, Runtime};

pub const SELECT_ALL: &str = if cfg!(target_os = "macos") {
    "cmd-a"
} else {
    "ctrl-a"
};

pub const UNDO: &str = if cfg!(target_os = "macos") {
    "cmd-z"
} else {
    "ctrl-z"
};

pub struct Fixture<'a> {
    cx: &'a mut TestAppContext,
    window: AnyWindowHandle,
    // Se descarta al final, cuando ya no quedan tareas de la ventana.
    _runtime: Runtime,
}

pub fn results(limits: Limits) -> Arc<ResultStore> {
    let spills = EncryptedSpills::new(std::env::temp_dir(), EncryptedSpills::DEFAULT_LIMIT);
    Arc::new(ResultStore::new(limits, Box::new(spills)))
}

pub fn open<'a, V: Render>(
    cx: &'a mut TestAppContext,
    build: impl FnOnce(&Handle, &mut Window, &mut Context<Root>) -> Entity<V>,
) -> Fixture<'a> {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        query::init(cx);
        workbench::init(cx);
    });
    let runtime = Runtime::new().unwrap();
    let window = cx.open_window(size(px(900.), px(800.)), |window, cx| {
        let view = build(runtime.handle(), window, cx);
        Root::new(view, window, cx)
    });
    Fixture {
        cx,
        window: window.into(),
        _runtime: runtime,
    }
}

impl Fixture<'_> {
    pub fn update<R>(&mut self, update: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        self.cx
            .update_window(self.window, |_, window, cx| update(window, cx))
            .unwrap()
    }

    pub fn app(&self) -> &TestAppContext {
        self.cx
    }

    /// Adelanta el reloj de la interfaz.
    pub fn advance(&mut self, time: Duration) {
        self.cx.executor().advance_clock(time);
        self.cx.run_until_parked();
    }

    pub fn click(&mut self, id: impl Into<gpui_kit::ElementId>) {
        self.update(|window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        });
    }

    /// Mueve el separador que hay debajo de un elemento.
    pub fn drag_bottom(&mut self, id: &'static str, by: f32) {
        let bounds = self.bounds(id);
        let edge = point(bounds.center().x, bounds.bottom());
        let mut cx = VisualTestContext::from_window(self.window, self.cx);
        let (left, none) = (MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_down(edge, left, none);
        for step in [by / 2., by] {
            cx.simulate_mouse_move(edge + point(px(0.), px(step)), Some(left), none);
        }
        cx.simulate_mouse_up(edge + point(px(0.), px(by)), left, none);
    }

    pub fn bounds(&mut self, id: &'static str) -> Bounds<Pixels> {
        self.update(|window, cx| {
            window.render_frame(cx);
            window.find(id).bounds()
        })
    }

    pub fn status(&mut self) -> String {
        self.update(|window, cx| {
            window.render_frame(cx);
            let status = window.find("status");
            status.label().unwrap_or_default().to_owned()
        })
    }

    #[track_caller]
    pub fn wait(&mut self, what: &str, mut condition: impl FnMut(&mut Self) -> bool) {
        let limit = Instant::now() + Duration::from_secs(10);
        while !condition(self) {
            assert!(Instant::now() < limit, "no llegó: {what}");
            std::thread::sleep(Duration::from_millis(2));
            self.cx.run_until_parked();
        }
    }

    #[track_caller]
    pub fn wait_status(&mut self, text: &str) {
        self.wait(text, |f| f.status().contains(text));
    }

    /// Cierra la ventana como lo haría el usuario. Devuelve `false` si no se cerró.
    pub fn close_window(&mut self) -> bool {
        VisualTestContext::from_window(self.window, self.cx).simulate_close()
    }

    /// Responde al diálogo que pregunta dónde guardar.
    pub fn choose_path(&mut self, path: &Path) {
        let path = path.to_owned();
        self.cx
            .simulate_new_path_selection(move |_| Some(path.clone()));
        self.cx.run_until_parked();
    }

    /// Responde al diálogo que pregunta qué archivo abrir.
    pub fn choose_file(&mut self, path: &Path) {
        let path = path.to_owned();
        self.cx
            .simulate_path_prompt_response(move |_| Some(vec![path]));
        self.cx.run_until_parked();
    }

    pub fn label(&mut self, id: &'static str) -> String {
        self.update(|window, cx| {
            window.render_frame(cx);
            let found = window.try_find(id);
            let label = found.and_then(|found| found.label().map(|label| label.to_string()));
            label.unwrap_or_default()
        })
    }

    /// Está elegido, entre varios.
    pub fn checked(&mut self, id: impl Into<gpui_kit::ElementId>) -> bool {
        self.update(|window, cx| {
            window.render_frame(cx);
            window.find(id).checked() == Some(true)
        })
    }

    pub fn is_open(&mut self) -> bool {
        self.cx.run_until_parked();
        let window = self.window;
        self.cx.update(|cx| cx.windows().contains(&window))
    }

    pub fn shows(&mut self, cell: &str) -> bool {
        self.update(|window, cx| {
            window.render_frame(cx);
            !window.find_all_by_label(cell).is_empty()
        })
    }

    /// Filas que dice haber recibido.
    pub fn received(&mut self) -> u64 {
        let status = self.status();
        let mut words = status.split(' ');
        words.find_map(|word| word.parse().ok()).unwrap_or(0)
    }

    pub fn scroll(&mut self, rows: f32) {
        self.update(|window, cx| {
            let delta = ScrollDelta::Lines(point(0., -rows));
            window.scroll("table-inner", delta, cx);
        });
    }

    /// Sustituye lo que haya en un campo.
    pub fn write(&mut self, field: &'static str, text: &str) {
        self.update(|window, cx| {
            window.render_frame(cx);
            window.click(field, cx);
            window.press(SELECT_ALL, cx);
            window.input(text, cx);
        });
    }

    /// Con el foco donde esté.
    pub fn press(&mut self, key: &str) {
        self.update(|window, cx| {
            window.render_frame(cx);
            window.press(key, cx);
        });
    }

    pub fn exists(&mut self, id: impl Into<gpui_kit::ElementId>) -> bool {
        self.update(|window, cx| {
            window.render_frame(cx);
            window.try_find(id).is_some()
        })
    }
}
