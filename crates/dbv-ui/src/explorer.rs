//! Panel con el árbol de objetos.

use std::ops::Range;

use dbv_app::{
    complete::Completer,
    explorer::{Content, Explorer, Path, Row},
    redis::type_name,
};
use dbv_core::{
    capabilities::Language,
    connector::{DbResult, KeyKind, ObjectKind, Program, ProgramKind, ValueKind},
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        tooltip::Tooltip,
    },
    div,
    prelude::FluentBuilder as _,
    px, relative, uniform_list,
};

use crate::style;

pub(crate) const ROW_HEIGHT: f32 = 24.;
pub(crate) const INDENT: f32 = 14.;

/// Grupo de una fila, para enseñar sus botones al pasar el ratón.
pub(crate) const ROW: &str = "node";

/// Lo que se pide desde el árbol.
pub enum ExplorerEvent {
    /// Ver las filas de un objeto, o las claves que contiene.
    Data(Path, ObjectKind),
    /// Ver el texto que crea un objeto, ya leído, o por qué no se pudo leer.
    Definition(Path, DbResult<String>),
    /// Escribir una consulta en una base de datos.
    Query(Path),
    /// Añadir a una tabla las filas de un archivo.
    Import(Path),
    /// Ejecutar un archivo con sentencias.
    RunFile,
}

pub struct ExplorerView {
    explorer: Explorer,
    rows: Vec<Row>,
    language: Language,
    filter: Entity<InputState>,
    /// DDL que se está leyendo. Pedir otro lo sustituye.
    defining: Option<Task<()>>,
    /// El motor admite importar archivos.
    importable: bool,
    /// Además, puede ejecutar scripts.
    scripts: bool,
    _filtering: Subscription,
    _changes: Task<()>,
}

impl EventEmitter<ExplorerEvent> for ExplorerView {}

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
            language: explorer.completer().syntax().language,
            explorer,
            filter,
            defining: None,
            importable: false,
            scripts: false,
            _filtering: filtering,
            _changes: listen,
        }
    }

    /// Ofrece importar archivos.
    pub fn set_importable(&mut self, importable: bool, scripts: bool) {
        (self.importable, self.scripts) = (importable, scripts);
    }

    /// Vuelve a leer los objetos, sin cerrar los que están abiertos.
    pub fn refresh(&self) {
        self.explorer.refresh();
    }

    /// Sin `database`, la de la conexión.
    pub fn completer(&self, database: Option<&str>) -> Completer {
        self.explorer.completer_in(database)
    }

    /// El árbol enseña varias bases de datos, y cada una necesita su conexión.
    pub fn shows_databases(&self) -> bool {
        self.explorer.shows_databases()
    }

    /// Las que se conocen, si [`Self::shows_databases`].
    pub fn databases(&self) -> Vec<String> {
        self.explorer.databases()
    }

    fn click(&mut self, path: &Path, kind: ObjectKind, clicks: usize, cx: &mut Context<Self>) {
        match clicks {
            // El primer clic de un doble clic ya abrió o cerró el objeto.
            2 if !kind.is_container() => cx.emit(ExplorerEvent::Data(path.clone(), kind)),
            _ => self.explorer.toggle(path),
        }
    }

    /// Lee el DDL de un objeto o, si se indica su clase, de un programa.
    fn define(&mut self, path: Path, program: Option<ProgramKind>, cx: &mut Context<Self>) {
        let definition = match program {
            Some(kind) => self.explorer.source(&path, kind),
            None => self.explorer.definition(&path),
        };
        self.defining = Some(cx.spawn(async move |view, cx| {
            let definition = definition.await;
            let _ = view.update(cx, |_, cx| {
                cx.emit(ExplorerEvent::Definition(path, definition));
            });
        }));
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
            .group(ROW)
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
        let keys = self.language == Language::Redis;
        let note = |text: &str| div().pl(px(18.)).truncate().child(text.to_owned());
        match &row.content {
            Content::Object { name, kind, open } => {
                let (path, kind, open) = (row.path.clone(), *kind, *open);
                let (data, definition) = (path.clone(), path.clone());
                let (target, database) = (path.clone(), path.clone());
                let separate = kind == ObjectKind::Catalog && self.explorer.shows_databases();
                // Las claves de Redis se leen y se añaden desde lo que las contiene.
                let holds = keys && kind.is_container();
                let receives = self.importable
                    && match kind {
                        ObjectKind::Table | ObjectKind::Collection => true,
                        ObjectKind::Key(kind) => is_list(kind),
                        _ => holds,
                    };
                let arrow = if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                };
                let what = match kind {
                    ObjectKind::Schema if keys => "carpeta",
                    kind => describe(kind),
                };
                line.aria_label(SharedString::from(format!("{name}, {what}")))
                    .aria_expanded(open)
                    .cursor_pointer()
                    .hover(|line| line.bg(hover))
                    .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                        view.click(&path, kind, event.click_count(), cx);
                    }))
                    .child(Icon::new(arrow).xsmall().text_color(muted))
                    .child(Icon::new(icon(kind)).xsmall().text_color(color(kind, cx)))
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    .when(separate, |line| {
                        line.child(
                            hidden(Button::new(("query", index)))
                                .ghost()
                                .xsmall()
                                .icon(IconName::SquareTerminal)
                                .tooltip("Nueva consulta en esta base de datos")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(ExplorerEvent::Query(database.clone()));
                                })),
                        )
                    })
                    .when(!kind.is_container(), |line| {
                        line.child(
                            hidden(Button::new(("definition", index)))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Code)
                                .tooltip(match keys {
                                    true => "Ver cómo se crea",
                                    false => "Ver el DDL",
                                })
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    cx.stop_propagation();
                                    view.define(definition.clone(), None, cx);
                                })),
                        )
                    })
                    .when(receives, |line| {
                        line.child(
                            hidden(Button::new(("import", index)))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Upload)
                                .tooltip(match kind {
                                    ObjectKind::Collection => "Importar documentos de un archivo",
                                    _ if holds => "Importar claves de un archivo",
                                    _ => "Importar filas de un archivo",
                                })
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(ExplorerEvent::Import(target.clone()));
                                })),
                        )
                    })
                    .when(holds || !kind.is_container(), |line| {
                        line.child(
                            hidden(Button::new(("data", index)))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Table2)
                                .tooltip(if holds {
                                    "Ver sus claves"
                                } else {
                                    "Ver los datos"
                                })
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(ExplorerEvent::Data(data.clone(), kind));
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
                        .text_xs()
                        .text_color(muted)
                        .child(native_type.clone()),
                )
                // Los campos no están declarados: se deducen de lo que hay.
                .when(self.language == Language::MongoDb, |line| {
                    line.tooltip(|window, cx| {
                        Tooltip::new("Deducido de una muestra de documentos").build(window, cx)
                    })
                })
                .into_any_element(),
            Content::Key {
                name,
                kind,
                definition,
            } => {
                let text = format!("{name}, {} {definition}", describe_key(*kind));
                let text = SharedString::from(text);
                line.aria_label(text.clone())
                    .child(
                        div().w(px(14.)).flex_shrink_0().child(
                            Icon::new(key_icon(*kind))
                                .xsmall()
                                .text_color(key_color(*kind, cx)),
                        ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(relative(0.7))
                            .truncate()
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(muted)
                            .child(definition.clone()),
                    )
                    .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
                    .into_any_element()
            }
            Content::Folder { kind, count, open } => {
                let (path, open) = (row.path.clone(), *open);
                let name = match kind {
                    ProgramKind::Function => "Funciones",
                    ProgramKind::Procedure => "Procedimientos",
                    ProgramKind::Trigger => "Disparadores",
                };
                let arrow = match open {
                    true => IconName::ChevronDown,
                    false => IconName::ChevronRight,
                };
                line.aria_label(SharedString::from(format!("{name}, {count}")))
                    .aria_expanded(open)
                    .cursor_pointer()
                    .hover(|line| line.bg(hover))
                    .on_click(cx.listener(move |view, _, _, _| view.explorer.toggle(&path)))
                    .child(Icon::new(arrow).xsmall().text_color(muted))
                    .child(Icon::new(program_icon(*kind)).xsmall().text_color(muted))
                    .child(name)
                    .child(div().text_xs().text_color(muted).child(count.to_string()))
                    .into_any_element()
            }
            Content::Program(program) => {
                let Program { name, kind, .. } = program;
                let (kind, text) = (*kind, SharedString::from(describe_program(program)));
                let (path, same) = (row.path.clone(), row.path.clone());
                line.aria_label(text.clone())
                    .hover(|line| line.bg(hover))
                    .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                        if event.click_count() == 2 {
                            view.define(path.clone(), Some(kind), cx);
                        }
                    }))
                    .child(
                        div()
                            .w(px(14.))
                            .flex_shrink_0()
                            .child(Icon::new(program_icon(kind)).xsmall().text_color(muted)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(relative(0.7))
                            .truncate()
                            .when(!program.enabled, |name| name.text_color(muted))
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(program_detail(program)),
                    )
                    .child(
                        hidden(Button::new(("source", index)))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Code)
                            .tooltip("Ver el DDL")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                cx.stop_propagation();
                                view.define(same.clone(), Some(kind), cx);
                            })),
                    )
                    .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
                    .into_any_element()
            }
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
            Content::Note(text) => {
                let text = SharedString::from(text.clone());
                line.aria_label(text.clone())
                    .text_color(muted)
                    .child(note(&text))
                    .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
                    .into_any_element()
            }
            Content::Failed(message) => {
                let message = SharedString::from(message.clone());
                line.aria_label(message.clone())
                    .text_color(danger)
                    .child(note(&message))
                    .tooltip(move |window, cx| Tooltip::new(message.clone()).build(window, cx))
                    .into_any_element()
            }
        }
    }
}

/// Un botón que solo se ve con el ratón en su fila. Sigue estando: se puede pulsar y
/// lo encuentra un lector de pantalla.
pub(crate) fn hidden(button: Button) -> Button {
    button
        // Con un cero exacto no se dibuja y nada lo encuentra.
        .opacity(0.001)
        .group_hover(ROW, |button| button.opacity(1.))
}

fn describe(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Catalog => "base de datos",
        ObjectKind::Schema => "esquema",
        ObjectKind::Table => "tabla",
        ObjectKind::View => "vista",
        ObjectKind::Collection => "colección",
        ObjectKind::Key(kind) => type_name(kind),
    }
}

/// Guarda varias cosas del mismo tipo, a las que se pueden añadir otras.
fn is_list(kind: ValueKind) -> bool {
    !matches!(kind, ValueKind::Text | ValueKind::Json | ValueKind::Other)
}

fn describe_key(kind: KeyKind) -> &'static str {
    match kind {
        KeyKind::Primary => "clave primaria",
        KeyKind::Unique => "clave única",
        KeyKind::Foreign => "clave ajena",
        KeyKind::Index => "índice",
    }
}

fn program_detail(program: &Program) -> String {
    match program.enabled {
        true => program.detail.clone(),
        false => format!("desactivado, {}", program.detail),
    }
}

fn describe_program(program: &Program) -> String {
    let kind = match program.kind {
        ProgramKind::Function => "función",
        ProgramKind::Procedure => "procedimiento",
        ProgramKind::Trigger => "disparador",
    };
    let text = format!("{}, {kind} {}", program.name, program_detail(program));
    text.trim_end().to_owned()
}

fn program_icon(kind: ProgramKind) -> IconName {
    match kind {
        ProgramKind::Function => IconName::SquareFunction,
        ProgramKind::Procedure => IconName::SquareTerminal,
        ProgramKind::Trigger => IconName::Zap,
    }
}

fn key_icon(kind: KeyKind) -> IconName {
    match kind {
        KeyKind::Primary | KeyKind::Unique => IconName::KeyRound,
        KeyKind::Foreign => IconName::Link,
        KeyKind::Index => IconName::ListTree,
    }
}

fn key_color(kind: KeyKind, cx: &App) -> Hsla {
    match kind {
        KeyKind::Primary | KeyKind::Unique => cx.theme().yellow,
        KeyKind::Foreign => cx.theme().cyan,
        KeyKind::Index => cx.theme().muted_foreground,
    }
}

/// El mismo color que tiene en el editor.
fn color(kind: ObjectKind, cx: &App) -> Hsla {
    match kind {
        ObjectKind::Catalog | ObjectKind::Schema => cx.theme().muted_foreground,
        ObjectKind::Table | ObjectKind::Collection | ObjectKind::Key(_) => cx.theme().blue,
        ObjectKind::View => cx.theme().cyan,
    }
}

fn icon(kind: ObjectKind) -> IconName {
    match kind {
        ObjectKind::Catalog => IconName::Database,
        ObjectKind::Schema => IconName::Folder,
        ObjectKind::Table => IconName::Table,
        ObjectKind::View => IconName::Eye,
        ObjectKind::Collection => IconName::Files,
        ObjectKind::Key(kind) => match kind {
            ValueKind::Text => IconName::Type,
            ValueKind::Hash => IconName::Hash,
            ValueKind::List => IconName::List,
            ValueKind::Set => IconName::Layers,
            ValueKind::SortedSet => IconName::ListOrdered,
            ValueKind::Stream => IconName::Activity,
            ValueKind::Json => IconName::Braces,
            ValueKind::Other => IconName::Box,
        },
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
            .bg(cx.theme().sidebar)
            .child(
                style::bar(cx)
                    .child(
                        Input::new(&self.filter)
                            .id("filter")
                            .aria_label("Filtrar objetos")
                            .small()
                            .prefix(Icon::new(IconName::Search).xsmall().text_color(muted))
                            .cleanable(true),
                    )
                    .child(
                        Button::new("refresh")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .tooltip("Actualizar")
                            .on_click(cx.listener(|view, _, _, _| view.explorer.refresh())),
                    )
                    .children(self.scripts.then(|| {
                        Button::new("run-file")
                            .ghost()
                            .small()
                            .icon(IconName::FileUp)
                            .tooltip("Ejecutar un archivo SQL")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ExplorerEvent::RunFile)))
                    })),
            )
            .when(filtered && self.rows.is_empty(), |panel| {
                let text = "Nada coincide con el filtro.";
                panel.child(div().px_3().pt_2().text_sm().text_color(muted).child(text))
            })
            .child(
                uniform_list(
                    "objects",
                    self.rows.len(),
                    cx.processor(|view, range, _, cx| view.render_rows(range, cx)),
                )
                .pt_1()
                .flex_1(),
            )
    }
}
