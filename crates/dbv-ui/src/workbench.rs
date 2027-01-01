//! Una conexión abierta: su árbol de objetos y sus pestañas.

use dbv_app::connections::Source;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window,
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        resizable::{h_resizable, resizable_panel},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    explorer::{ExplorerEvent, ExplorerView},
    history::{Chosen, HistoryView},
    query::QueryView,
};

/// Se cerró la conexión.
pub struct Left;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Closing {
    Tab(usize),
    Everything,
}

struct Tab {
    title: SharedString,
    query: Entity<QueryView>,
}

pub struct Workbench {
    name: SharedString,
    source: Source,
    explorer: Entity<ExplorerView>,
    tabs: Vec<Tab>,
    active: usize,
    /// A la vista en lugar de la pestaña activa.
    history: Option<(Entity<HistoryView>, Subscription)>,
    /// Cierre que espera confirmación, porque revertiría una transacción.
    closing: Option<Closing>,
    /// Algo que se pidió desde el árbol y no se pudo hacer.
    failure: Option<SharedString>,
    _events: Subscription,
}

impl EventEmitter<Left> for Workbench {}

impl Workbench {
    pub fn new(name: String, source: Source, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let explorer = source.explorer();
        let explorer = cx.new(|cx| ExplorerView::new(explorer, window, cx));
        let events = cx.subscribe_in(
            &explorer,
            window,
            |bench, _, event, window, cx| match event {
                ExplorerEvent::Data(path) => bench.show_data(path, window, cx),
                ExplorerEvent::Definition(path, definition) => {
                    let name = path.last().map_or("", String::as_str);
                    bench.failure = None;
                    match definition {
                        Ok(text) => bench.add(&format!("DDL de {name}"), text, window, cx),
                        Err(error) => {
                            let message = format!("No se pudo leer el DDL de {name}. {error}");
                            bench.failure = Some(message.into());
                            cx.notify();
                        }
                    }
                }
            },
        );
        let mut bench = Self {
            name: name.into(),
            source,
            explorer,
            tabs: Vec::new(),
            active: 0,
            history: None,
            closing: None,
            failure: None,
            _events: events,
        };
        bench.add("Consulta", "select 1", window, cx);
        bench
    }

    fn add(&mut self, title: &str, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.source.tab();
        self.tabs.push(Tab {
            title: title.to_owned().into(),
            query: cx.new(|cx| QueryView::new(tab, text, window, cx)),
        });
        self.active = self.tabs.len() - 1;
        self.history = None;
        self.closing = None;
        self.failure = None;
        cx.notify();
    }

    fn toggle_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history = match self.history.take() {
            Some(_) => None,
            None => {
                let history = self.source.history().clone();
                let view = cx.new(|cx| HistoryView::new(history, window, cx));
                let chosen = cx.subscribe_in(&view, window, |bench, _, chosen, window, cx| {
                    let Chosen(text) = chosen;
                    bench.add("Consulta", text, window, cx);
                });
                Some((view, chosen))
            }
        };
        cx.notify();
    }

    fn show_data(&mut self, path: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let title = path.last().map_or("Datos", String::as_str);
        self.add(title, &self.source.preview(path), window, cx);
        self.tabs[self.active]
            .query
            .update(cx, |query, cx| query.run(cx));
    }

    /// Cierra lo indicado. Si revertiría una transacción, antes hay que confirmarlo.
    fn close(
        &mut self,
        closing: Closing,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closed = match closing {
            Closing::Tab(index) => self.tabs.get(index..=index).unwrap_or_default(),
            Closing::Everything => &self.tabs,
        };
        if !confirmed && closed.iter().any(|tab| tab.query.read(cx).in_transaction()) {
            self.closing = Some(closing);
            if let Closing::Tab(index) = closing {
                self.active = index;
                self.history = None;
            }
            cx.notify();
            return;
        }
        self.closing = None;
        match closing {
            Closing::Tab(index) if index < self.tabs.len() => {
                self.tabs.remove(index);
                if self.active > index || self.active == self.tabs.len() {
                    self.active = self.active.saturating_sub(1);
                }
                if self.tabs.is_empty() {
                    self.add("Consulta", "", window, cx);
                }
            }
            Closing::Tab(_) => {}
            Closing::Everything => cx.emit(Left),
        }
        cx.notify();
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let warning = self.closing.map(|closing| {
            let (question, action) = match closing {
                Closing::Tab(_) => (
                    "La pestaña tiene una transacción abierta. Si la cierras, se revertirá.",
                    "Revertir y cerrar",
                ),
                Closing::Everything => (
                    "Hay una transacción abierta. Si sales, se revertirá.",
                    "Revertir y salir",
                ),
            };
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .pb_2()
                .child(div().min_w_0().child(question))
                .child(Button::new("leave").danger().label(action).on_click(
                    cx.listener(move |bench, _, window, cx| bench.close(closing, true, window, cx)),
                ))
                .child(
                    Button::new("stay")
                        .label("Seguir aquí")
                        .on_click(cx.listener(|bench, _, _, cx| {
                            bench.closing = None;
                            cx.notify();
                        })),
                )
        });
        let bar = div()
            .flex()
            .items_center()
            .gap_3()
            .p_2()
            .child(
                Button::new("back")
                    .ghost()
                    .label("‹ Conexiones")
                    .on_click(cx.listener(|bench, _, window, cx| {
                        bench.close(Closing::Everything, false, window, cx);
                    })),
            )
            .child(self.name.clone());
        div().child(bar).children(warning)
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (border, muted, selected) = (theme.border, theme.muted_foreground, theme.tab_active);
        div()
            .id("tabs")
            .role(Role::TabList)
            .flex()
            .flex_shrink_0()
            .items_center()
            .overflow_x_scroll()
            .border_b_1()
            .border_color(border)
            .children(self.tabs.iter().enumerate().map(|(index, tab)| {
                let active = index == self.active && self.history.is_none();
                div()
                    .id(("tab", index))
                    .role(Role::Tab)
                    .aria_label(tab.title.clone())
                    .aria_selected(active)
                    .test_support()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .max_w(px(220.))
                    .pl_3()
                    .pr_1()
                    .py_1()
                    .border_r_1()
                    .border_color(border)
                    .text_sm()
                    .cursor_pointer()
                    .when(active, |tab| tab.bg(selected))
                    .when(!active, |tab| tab.text_color(muted))
                    .on_click(cx.listener(move |bench, _, _, cx| {
                        bench.active = index;
                        bench.history = None;
                        bench.closing = None;
                        bench.failure = None;
                        cx.notify();
                    }))
                    .child(div().min_w_0().truncate().child(tab.title.clone()))
                    .child(
                        Button::new(("close-tab", index))
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .tooltip("Cerrar la pestaña")
                            .on_click(cx.listener(move |bench, _, window, cx| {
                                cx.stop_propagation();
                                bench.close(Closing::Tab(index), false, window, cx);
                            })),
                    )
            }))
            .child(
                Button::new("new-tab")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .tooltip("Nueva consulta")
                    .on_click(cx.listener(|bench, _, window, cx| {
                        bench.add("Consulta", "", window, cx);
                    })),
            )
            .child(div().flex_1())
            .child(
                Button::new("history")
                    .ghost()
                    .small()
                    .label("Historial")
                    .selected(self.history.is_some())
                    .on_click(cx.listener(|bench, _, window, cx| {
                        bench.toggle_history(window, cx);
                    })),
            )
    }
}

impl Render for Workbench {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let danger = cx.theme().danger;
        let content = match &self.history {
            Some((history, _)) => Some(history.clone().into_any_element()),
            None => {
                let tab = self.tabs.get(self.active);
                tab.map(|tab| tab.query.clone().into_any_element())
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_bar(cx))
            .children(self.failure.clone().map(|failure| {
                div()
                    .id("failure")
                    .role(Role::Status)
                    .aria_label(failure.clone())
                    .test_support()
                    .px_3()
                    .pb_2()
                    .text_sm()
                    .text_color(danger)
                    .child(failure)
            }))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("workbench")
                        .child(
                            resizable_panel()
                                .size(px(260.))
                                .size_range(px(160.)..px(600.))
                                .child(self.explorer.clone()),
                        )
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .child(self.render_tabs(cx))
                                    .child(div().flex_1().min_h_0().children(content)),
                            ),
                        ),
                ),
            )
    }
}
