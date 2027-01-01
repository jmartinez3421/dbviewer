//! Lo que hace el editor mientras se escribe.

mod common;

use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

use common::{Fixture, UNDO};
use dbv_app::{explorer::Explorer, tab::Tab};
use dbv_core::{
    capabilities::Syntax,
    connector::{Credentials, Target},
    results::Limits,
};
use dbv_driver_mock::{MockConnector, Profile};
use dbv_ui::{
    assist::CHECK_DELAY,
    query::{QueryView, RUN_KEYS, SUGGEST_KEYS},
    themes,
};
use gpui_kit::{
    AppContext as _, Entity, TestAppContext,
    component::{ActiveTheme as _, Theme},
    test::TestWindowExt as _,
};

struct Editor<'a> {
    f: Fixture<'a>,
    view: Entity<QueryView>,
    // Al descartarlo se cerraría su sesión.
    _explorer: Explorer,
}

fn open<'a>(cx: &'a mut TestAppContext, syntax: Syntax, text: &str) -> Editor<'a> {
    let mut made = None;
    let f = common::open(cx, |runtime, window, cx| {
        let connector = MockConnector::new(Profile::Relational)
            .with_syntax(syntax)
            .with_tables(3)
            .with_table("Clientes", &["Id", "Nombre", "email"], &[])
            .with_table(
                "pedidos",
                &["id", "cliente_id", "total"],
                &["(cliente_id) REFERENCES \"Clientes\" (\"Id\")"],
            );
        let connector = Arc::new(connector);
        let (target, secrets) = (Target::default(), Credentials::default());
        let explorer = Explorer::open(runtime, connector.clone(), target.clone(), secrets.clone());
        let results = common::results(Limits::default());
        let tab = Tab::open(runtime, connector, target, secrets, results);
        let view = cx.new(|cx| {
            let mut view = QueryView::new(tab, text, window, cx);
            view.suggest(explorer.completer(), window, cx);
            view
        });
        made = Some((view.clone(), explorer));
        view
    });
    let (view, _explorer) = made.unwrap();
    Editor { f, view, _explorer }
}

impl Editor<'_> {
    fn text(&mut self) -> String {
        let view = self.view.clone();
        self.f.update(|_, cx| view.read(cx).text(cx).to_string())
    }

    /// Escribe letra a letra, como en el teclado.
    fn type_text(&mut self, text: &str) {
        for letter in text.chars() {
            self.f
                .update(|window, cx| window.input(&letter.to_string(), cx));
        }
    }

    fn press(&mut self, keys: &str) {
        self.f.update(|window, cx| window.press(keys, cx));
    }

    /// El error que se explica debajo del editor.
    fn problem(&mut self) -> Option<String> {
        self.f.advance(CHECK_DELAY);
        self.f.update(|window, cx| {
            window.render_frame(cx);
            let found = window.try_find("problem")?;
            Some(found.label().unwrap_or_default().to_owned())
        })
    }

    #[track_caller]
    fn wait_problem(&mut self, text: &str) {
        let last = Rc::new(RefCell::new(None));
        let seen = last.clone();
        let limit = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < limit {
            let found = self.problem();
            if found.as_deref().is_some_and(|found| found.contains(text)) {
                return;
            }
            *seen.borrow_mut() = found;
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("no llegó «{text}», sino {:?}", last.borrow());
    }

    #[track_caller]
    fn wait_text(&mut self, text: &str) {
        let limit = std::time::Instant::now() + Duration::from_secs(5);
        while self.text() != text {
            let now = self.text();
            assert!(std::time::Instant::now() < limit, "quedó {now}");
            self.f.advance(CHECK_DELAY);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[gpui_kit::test]
fn quotes_are_added_while_writing(cx: &mut TestAppContext) {
    let mut e = open(cx, Syntax::POSTGRES, "");
    e.f.click("editor");
    e.type_text("select * from Clientes");
    e.press("escape");
    // Mientras el cursor siga en la palabra puede que falten letras.
    assert_eq!(e.problem(), None);
    assert_eq!(e.text(), "select * from Clientes");
    e.type_text(" w");
    e.press("escape");
    e.wait_text("select * from \"Clientes\" w");
    // El cursor sigue donde estaba.
    e.type_text("here 1 = 1");
    assert_eq!(e.text(), "select * from \"Clientes\" where 1 = 1");

    // Deshacer las quita, y no vuelven solas.
    for _ in 0..30 {
        if !e.text().contains('"') {
            break;
        }
        e.press(UNDO);
    }
    assert!(e.text().starts_with("select * from Clientes"));
    e.wait_problem("Hay que escribirlo entre comillas: \"Clientes\"");
    assert!(!e.text().contains('"'));
}

#[gpui_kit::test]
fn quotes_are_added_before_running(cx: &mut TestAppContext) {
    let mut e = open(cx, Syntax::POSTGRES, "");
    e.f.click("editor");
    e.type_text("select * from Clientes");
    e.press("escape");
    for _ in 0..50 {
        e.f.advance(CHECK_DELAY);
        std::thread::sleep(Duration::from_millis(2));
    }
    e.press(RUN_KEYS);
    assert_eq!(e.text(), "select * from \"Clientes\"");
}

#[gpui_kit::test]
fn what_was_already_written_is_only_marked(cx: &mut TestAppContext) {
    let text = "select nombre, totla\nfrom Clientes, pedidos";
    let mut e = open(cx, Syntax::POSTGRES, text);
    e.wait_problem("Línea 1");
    assert_eq!(e.text(), text);
    e.f.click("fix-quotes");
    let quoted = "select \"Nombre\", totla\nfrom \"Clientes\", pedidos";
    assert_eq!(e.text(), quoted);
    e.wait_problem("Línea 1: No se encuentra la columna «totla». ¿Querías decir «total»?");
    e.f.click("fix");
    assert_eq!(e.text(), quoted.replace("totla", "total"));
    for _ in 0..50 {
        if e.problem().is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("{:?}", e.problem());
}

#[gpui_kit::test]
fn the_place_of_a_failure_is_marked(cx: &mut TestAppContext) {
    let mut e = open(cx, Syntax::default(), "rows 3;\nnada");
    e.f.click("run-all");
    e.f.wait_status("Orden desconocida.");
    let view = e.view.clone();
    let marked = e.f.update(|_, cx| {
        let editor = view.read(cx).editor().read(cx);
        let marks = editor.diagnostics().unwrap().iter();
        marks
            .map(|mark| (mark.range.start, mark.range.end))
            .collect::<Vec<_>>()
    });
    assert_eq!(marked, [(8, 12)]);
    // Al cambiar el texto deja de tener sentido.
    e.f.write("editor", "rows 1");
    assert_eq!(e.problem(), None);
}

#[gpui_kit::test]
fn a_suggestion_writes_the_whole_join(cx: &mut TestAppContext) {
    let mut e = open(cx, Syntax::POSTGRES, "");
    e.f.click("editor");
    e.type_text("select * from pedidos p join ");
    e.press(SUGGEST_KEYS);
    let label = "\"Clientes\" c on c.\"Id\" = p.cliente_id";
    e.f.wait("el menú", |f| f.shows(label));
    e.press("enter");
    let expected = "select * from pedidos p join \"Clientes\" c on c.\"Id\" = p.cliente_id";
    e.wait_text(expected);
}

#[gpui_kit::test]
fn a_star_is_expanded_from_the_menu(cx: &mut TestAppContext) {
    let mut e = open(cx, Syntax::POSTGRES, "");
    e.f.click("editor");
    e.type_text("select *");
    let keys = if cfg!(target_os = "macos") {
        "cmd-."
    } else {
        "ctrl-."
    };
    e.type_text(" from pedidos");
    for _ in 0.." from pedidos".len() {
        e.press("left");
    }
    e.press(keys);
    let view = e.view.clone();
    e.f.wait("el menú", |f| {
        f.update(|window, cx| {
            window.render_frame(cx);
            let editor = view.read(cx).editor().read(cx);
            editor.code_action_menu_state().open
        })
    });
    e.f.update(|window, cx| window.render_frame(cx));
    e.press("enter");
    e.wait_text("select id, cliente_id, total from pedidos");
}

#[gpui_kit::test]
fn a_theme_changes_every_color_and_is_remembered(cx: &mut TestAppContext) {
    let saved = Rc::new(RefCell::new(String::new()));
    let mut e = open(cx, Syntax::POSTGRES, "select id from pedidos");
    let store = saved.clone();
    e.f.update(|_, cx| {
        let save = move |id: &str| store.replace(id.to_owned());
        themes::init(Some("no existe"), move |id| drop(save(id)), cx);
        assert_eq!(themes::current(cx), themes::THEMES[0].0);
        let mut seen = Vec::new();
        for (id, _) in &themes::THEMES[1..] {
            themes::choose(id, cx);
            assert_eq!(*saved.borrow(), *id);
            let styles = &Theme::global(cx).highlight_theme;
            let color = |name| styles.style(name).and_then(|style| style.color);
            let parts = ["property", "title", "variable.special", "keyword", "label"];
            let colors = parts.map(|name| color(name).unwrap().to_rgb());
            for (i, one) in colors.iter().enumerate() {
                assert!(!colors[..i].contains(one), "{id}: {}", parts[i]);
            }
            assert!(!seen.contains(&colors), "{id}");
            seen.push(colors);
            let _ = cx.theme();
        }
    });
}
