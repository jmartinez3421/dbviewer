//! Panel con el árbol de objetos.

use std::ops::Range;

use dbv_app::explorer::{Content, Explorer, Path, Row};
use dbv_core::connector::ObjectKind;
use gpui_kit::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::FluentBuilder as _,
    px, relative, uniform_list,
};

const ROW_HEIGHT: f32 = 26.;
const INDENT: f32 = 14.;

/// Se pidió ver las filas de un objeto.
pub struct ShowData(pub Path);

pub struct ExplorerView {
    explorer: Explorer,
    rows: Vec<Row>,
    filter: Entity<InputState>,
    _filtering: Subscription,
    _changes: Task<()>,
}

impl EventEmitter<ShowData> for ExplorerView {}

impl ExplorerView {
    pub fn new(explorer: Explorer, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filtrar"));
        let filtering = cx.subscribe(&filter, |view, filter, event, cx| {
            if matches!(event, InputEvent::Change) {
                view.explorer.filter(&filter.read(cx).value());
            }
        });
        let mut changes = explorer.changes();
        let listen = cx.spawn(async move |view, cx| {
            while changes.changed().await.is_ok() {
                // Varios cambios seguidos se atienden juntos.
                changes.borrow_and_update();
                let synced = view.update(cx, |view, cx| {
                    view.rows = view.explorer.rows();
                    cx.notify();
                });
                if synced.is_err() {
                    break;
                }
            }
        });
        Self {
            rows: explorer.rows(),
            explorer,
            filter,
            _filtering: filtering,
            _changes: listen,
        }
    }

    fn click(&mut self, path: &Path, kind: ObjectKind, clicks: usize, cx: &mut Context<Self>) {
        match clicks {
            // El primer clic de un doble clic ya abrió o cerró el objeto.
            2 if !kind.is_container() => cx.emit(ShowData(path.clone())),
            _ => self.explorer.toggle(path),
        }
    }

    fn render_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        range
            .filter_map(|index| Some(self.render_row(index, self.rows.get(index)?, cx)))
            .collect()
    }

    fn render_row(&self, index: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, danger, hover) = (theme.muted_foreground, theme.danger, theme.list_hover);
        let line = div()
            .id(("node", index))
            .role(Role::TreeItem)
            .aria_level(row.depth + 1)
            .test_support()
            .w_full()
            .h(px(ROW_HEIGHT))
            .pl(px(8. + INDENT * row.depth as f32))
            .pr_1()
            .flex()
            .items_center()
            .gap_1()
            .text_sm();
        // Lo que no se puede abrir se alinea con el nombre de su nivel.
        let note = |text: &str| div().pl(px(18.)).truncate().child(text.to_owned());
        match &row.content {
            Content::Object { name, kind, open } => {
                let (path, kind, open) = (row.path.clone(), *kind, *open);
                let data = path.clone();
                let arrow = if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                };
                line.aria_label(SharedString::from(format!("{name}, {}", describe(kind))))
                    .aria_expanded(open)
                    .cursor_pointer()
                    .hover(|line| line.bg(hover))
                    .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                        view.click(&path, kind, event.click_count(), cx);
                    }))
                    .child(Icon::new(arrow).xsmall().text_color(muted))
                    .child(Icon::new(icon(kind)).xsmall().text_color(muted))
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    .when(!kind.is_container(), |line| {
                        line.child(
                            Button::new(("data", index))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Table2)
                                .tooltip("Ver los datos")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(ShowData(data.clone()));
                                })),
                        )
                    })
                    .into_any_element()
            }
            Content::Field { name, native_type } => line
                .aria_label(SharedString::from(format!("{name}, {native_type}")))
                .child(note(name).flex_shrink_0().max_w(relative(0.7)))
                .child(
                    div()
                        .truncate()
                        .text_color(muted)
                        .child(native_type.clone()),
                )
                .into_any_element(),
            Content::Loading => line
                .aria_label("Cargando")
                .text_color(muted)
                .child(note("Cargando…"))
                .into_any_element(),
            Content::Empty => line
                .aria_label("Vacío")
                .text_color(muted)
                .child(note("Vacío"))
                .into_any_element(),
            Content::Failed(message) => {
                let message = SharedString::from(message.clone());
                line.aria_label(message.clone())
                    .text_color(danger)
                    .child(note(&message))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(message.clone())
                            .build(window, cx)
                    })
                    .into_any_element()
            }
        }
    }
}

fn describe(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Catalog => "base de datos",
        ObjectKind::Schema => "esquema",
        ObjectKind::Table => "tabla",
        ObjectKind::View => "vista",
        ObjectKind::Collection => "colección",
    }
}

fn icon(kind: ObjectKind) -> IconName {
    match kind {
        ObjectKind::Catalog => IconName::Database,
        ObjectKind::Schema => IconName::Folder,
        ObjectKind::Table => IconName::Table,
        ObjectKind::View => IconName::Eye,
        ObjectKind::Collection => IconName::Files,
    }
}

impl Render for ExplorerView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let filtered = !self.filter.read(cx).value().trim().is_empty();
        let muted = cx.theme().muted_foreground;
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p_2()
                    .child(
                        Input::new(&self.filter)
                            .id("filter")
                            .aria_label("Filtrar objetos")
                            .small()
                            .cleanable(true),
                    )
                    .child(
                        Button::new("refresh")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .tooltip("Actualizar")
                            .on_click(cx.listener(|view, _, _, _| view.explorer.refresh())),
                    ),
            )
            .when(filtered && self.rows.is_empty(), |panel| {
                let text = "Nada coincide con el filtro.";
                panel.child(div().px_3().text_sm().text_color(muted).child(text))
            })
            .child(
                uniform_list(
                    "objects",
                    self.rows.len(),
                    cx.processor(|view, range, _, cx| view.render_rows(range, cx)),
                )
                .flex_1(),
            )
    }
}
