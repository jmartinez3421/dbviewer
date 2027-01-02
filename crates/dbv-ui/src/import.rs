//! Importación de un archivo: qué trae, a dónde va y cómo avanza.

use std::{fs::File, io::Read, path::PathBuf, sync::Arc};

use dbv_app::import::{
    Destination, End, Import, Importer, Layout, Open, Progress, Rows, Script, Sheet,
};
use dbv_core::{capabilities::Language, edit::FieldKind};
use gpui_kit::{
    AnyElement, Context, EventEmitter, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::style::{self, Tone};

/// Parte de un valor de muestra que cabe en la tabla.
const SAMPLE_CHARS: usize = 60;

const SEPARATORS: [(u8, &str); 4] = [
    (b',', "Coma"),
    (b';', "Punto y coma"),
    (b'\t', "Tabulador"),
    (b'|', "Barra vertical"),
];

const NOTHING: &str = "No importar";

/// Cómo se puede entender una columna de un CSV.
const KINDS: [(FieldKind, &str); 6] = [
    (FieldKind::Text, "Texto"),
    (FieldKind::Number, "Número"),
    (FieldKind::Bool, "true o false"),
    (FieldKind::Date, "Fecha"),
    (FieldKind::Id, "ObjectId"),
    (FieldKind::Json, "JSON"),
];

/// Qué se hace con una columna del archivo.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Nothing,
    /// Va a esa columna de la tabla.
    Column(usize),
    Kind(FieldKind),
}

pub enum ImportEvent {
    /// Ya no hace falta la pantalla.
    Close,
    /// Pudo crear, cambiar o borrar tablas.
    Restructured,
}

impl EventEmitter<ImportEvent> for ImportView {}

/// Lo que se ha leído del archivo.
enum Content {
    Reading,
    Failed(SharedString),
    Rows { sheet: Arc<Sheet>, to: Destination },
    Script(Arc<Script>),
}

pub struct ImportView {
    importer: Importer,
    path: PathBuf,
    /// Tabla o colección que recibe las filas. Un script no la necesita.
    target: Option<Vec<String>>,
    /// Donde se importa, si conviene decirlo.
    database: Option<String>,
    production: bool,
    content: Content,
    progress: Progress,
    /// Mientras dura.
    import: Option<Import>,
    /// Lectura o importación en curso. Una nueva la sustituye.
    _working: Task<()>,
}

impl ImportView {
    pub fn new(
        importer: Importer,
        path: PathBuf,
        target: Option<Vec<String>>,
        database: Option<String>,
        production: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            importer,
            path,
            target,
            database,
            production,
            content: Content::Reading,
            progress: Progress::default(),
            import: None,
            _working: Task::ready(()),
        };
        view.read(None, cx);
        view
    }

    pub fn is_running(&self) -> bool {
        self.import.is_some()
    }

    fn open(&self) -> Open {
        let path = self.path.clone();
        Arc::new(move || Ok(Box::new(File::open(&path)?) as Box<dyn Read + Send>))
    }

    /// Lee el archivo. Sin `layout`, averigua cómo está escrito.
    fn read(&mut self, layout: Option<Layout>, cx: &mut Context<Self>) {
        // La tabla ya se conoce, y también a dónde va cada columna si son las mismas.
        let known = match &self.content {
            Content::Rows { sheet, to } => Some((sheet.clone(), to.clone())),
            _ => None,
        };
        self.content = Content::Reading;
        let (importer, open, target) = (self.importer.clone(), self.open(), self.target.clone());
        self._working = cx.spawn(async move |view, cx| {
            let content = match target {
                None => importer
                    .script(open)
                    .await
                    .map(|script| Content::Script(Arc::new(script))),
                Some(target) => read_rows(&importer, open, layout, known, target).await,
            };
            let _ = view.update(cx, |view, cx| {
                view.content = content.unwrap_or_else(|error| Content::Failed(error.into()));
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Elige a dónde va una columna del archivo, o cómo se entiende.
    fn assign(&mut self, index: usize, choice: Choice, cx: &mut Context<Self>) {
        let Content::Rows { to, .. } = &mut self.content else {
            return;
        };
        match to {
            Destination::Table { places, .. } => {
                let target = match choice {
                    Choice::Column(target) => Some(target),
                    _ => None,
                };
                // Dos columnas no pueden ir a la misma.
                for place in places.iter_mut() {
                    place.take_if(|place| Some(*place) == target);
                }
                places[index] = target;
            }
            Destination::Documents { kinds, .. } => {
                kinds[index] = match choice {
                    Choice::Kind(kind) => Some(kind),
                    _ => None,
                };
            }
        }
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.is_running() || self.progress.end.is_some() {
            return;
        }
        let import = match &self.content {
            Content::Rows { sheet, to } if to.is_ready() => self.importer.load(Rows {
                open: self.open(),
                sheet: sheet.clone(),
                to: to.clone(),
            }),
            Content::Script(script) => self.importer.run(script.clone()),
            _ => return,
        };
        let mut changes = import.progress();
        self.import = Some(import);
        self._working = cx.spawn(async move |view, cx| {
            loop {
                let progress = changes.borrow_and_update().clone();
                let ended = progress.end.is_some();
                let shown = view.update(cx, |view, cx| {
                    view.progress = progress;
                    if ended {
                        view.import = None;
                        if matches!(view.content, Content::Script(_)) {
                            cx.emit(ImportEvent::Restructured);
                        }
                    }
                    cx.notify();
                });
                if ended || shown.is_err() || changes.changed().await.is_err() {
                    break;
                }
            }
        });
        cx.notify();
    }

    /// Vuelve a empezar con el mismo archivo, que quizá se ha corregido.
    fn retry(&mut self, cx: &mut Context<Self>) {
        self.progress = Progress::default();
        let layout = match &self.content {
            Content::Rows { sheet, .. } => Some(sheet.layout),
            _ => None,
        };
        self.read(layout, cx);
    }

    fn title(&self) -> String {
        let file = self.path.file_name().unwrap_or_default().to_string_lossy();
        let title = match &self.target {
            Some(target) if target.is_empty() => format!("Importar {file}"),
            Some(target) if self.importer.syntax().language == Language::Redis => {
                format!("Importar {file} en {}", target.concat())
            }
            Some(target) => format!("Importar {file} en {}", target.join(".")),
            None => format!("Ejecutar {file}"),
        };
        match &self.database {
            Some(database) => format!("{title}, en la base de datos {database}"),
            None => title,
        }
    }

    /// Lo que hay que saber ahora.
    fn message(&self) -> (String, Tone) {
        let (total, one, many) = match &self.content {
            Content::Reading => return ("Leyendo el archivo…".into(), Tone::Quiet),
            Content::Failed(problem) => return (problem.to_string(), Tone::Danger),
            Content::Rows { sheet, to } => match to {
                Destination::Table { .. } => (sheet.rows, "fila", "filas"),
                Destination::Documents { .. } => (sheet.rows, "documento", "documentos"),
            },
            Content::Script(script) => (script.len() as u64, "sentencia", "sentencias"),
        };
        let all = count(total, one, many);
        let done = self.progress.done;
        match &self.progress.end {
            Some(End::Failed(problem)) => return (problem.clone(), Tone::Danger),
            Some(End::Cancelled { partial }) => {
                let (kept, tone) = match partial {
                    true if matches!(self.content, Content::Script(_)) => (
                        "Parte de lo que ya se había ejecutado no se ha revertido.",
                        Tone::Warning,
                    ),
                    true if !self.importer.is_atomic() => {
                        ("Lo que ya se había importado se queda.", Tone::Warning)
                    }
                    true => (
                        "No se ha podido quitar todo lo que ya se había añadido.",
                        Tone::Warning,
                    ),
                    false => ("No se ha guardado nada.", Tone::Quiet),
                };
                return (format!("Cancelado. {kept}"), tone);
            }
            Some(End::Done) => {
                let message = match &self.content {
                    Content::Script(_) => format!("Terminado: {all}."),
                    _ => format!("Importado: {all}."),
                };
                return (message, Tone::Success);
            }
            None => {}
        }
        if self.is_running() {
            let message = match self.progress.committing {
                true => "Confirmando…".into(),
                false => format!("{} de {all}", thousands(done)),
            };
            return (message, Tone::Quiet);
        }
        (format!("El archivo tiene {all}."), Tone::Quiet)
    }

    /// Lo que conviene saber antes de empezar, y su importancia.
    fn warnings(&self) -> (Vec<String>, Tone) {
        let mut warnings = Vec::new();
        let mut tone = Tone::Quiet;
        if self.production {
            warnings.push("Es una conexión de producción.".to_owned());
        }
        if let Content::Script(script) = &self.content {
            if !script.is_revertible() || script.destructive() > 0 {
                tone = Tone::Warning;
            }
            warnings.push(
                match script.is_revertible() {
                    true => "Si algo falla, no se guarda nada.",
                    false => {
                        "Si algo falla, lo anterior se queda hecho: el archivo maneja sus propias \
                         transacciones o cambia la estructura."
                    }
                }
                .to_owned(),
            );
            if script.destructive() > 0 {
                warnings.push(format!(
                    "{} borra tablas o cambia todas las filas de alguna.",
                    count(script.destructive() as u64, "sentencia", "sentencias")
                ));
            }
        } else if let Content::Rows { to, .. } = &self.content {
            warnings.push(match to {
                Destination::Table { .. } if !self.importer.is_atomic() => {
                    "Si algo falla, lo que ya se hubiera importado se queda. Lo que ya existe no \
                     se cambia."
                        .to_owned()
                }
                Destination::Table { .. } => "Se añaden todas las filas o ninguna.".to_owned(),
                Destination::Documents { .. } => {
                    "Si algo falla, se quitan los documentos que ya se hubieran añadido.".to_owned()
                }
            });
        }
        if self.production {
            tone = Tone::Danger;
        }
        (warnings, tone)
    }

    fn render_layout(&self, layout: Layout, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Layout::Csv { separator, header } = layout else {
            return None;
        };
        let current = SEPARATORS.iter().find(|(byte, _)| *byte == separator);
        let view = cx.entity().downgrade();
        let menu = Button::new("separator")
            .ghost()
            .small()
            .dropdown_caret(true)
            .label(format!(
                "Separador: {}",
                current.map_or("otro", |(_, name)| name)
            ))
            .dropdown_menu(move |menu, _, _| {
                SEPARATORS.iter().fold(menu, |menu, (byte, name)| {
                    let (view, separator) = (view.clone(), *byte);
                    menu.item(
                        PopupMenuItem::new(*name)
                            .checked(separator == current.map_or(0, |(byte, _)| *byte))
                            .on_click(move |_, _, cx| {
                                let layout = Layout::Csv { separator, header };
                                let _ = view.update(cx, |view, cx| view.read(Some(layout), cx));
                            }),
                    )
                })
            });
        Some(
            style::bar(cx)
                .gap_4()
                .px_3()
                .text_sm()
                .child(
                    Checkbox::new("header")
                        .label("La primera fila son los nombres de las columnas")
                        .checked(header)
                        .on_change(cx.listener(move |view, header: &bool, _, cx| {
                            let layout = Layout::Csv {
                                separator,
                                header: *header,
                            };
                            view.read(Some(layout), cx);
                        })),
                )
                .child(menu)
                .into_any_element(),
        )
    }

    fn render_columns(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Content::Rows { sheet, to } = &self.content else {
            return None;
        };
        // Cada columna elige entre unas opciones: otra columna o cómo se entiende.
        let (title, options) = match to {
            Destination::Table { table, .. } => {
                let columns = table.columns.iter().enumerate();
                let columns = columns.filter(|(_, column)| column.loadable());
                let options = columns.map(|(target, column)| {
                    let name = format!("{} · {}", column.name, column.native_type);
                    (name, Choice::Column(target))
                });
                ("Columna de la tabla", options.collect::<Vec<_>>())
            }
            Destination::Documents { .. } => {
                let kinds: &[_] = match sheet.layout {
                    Layout::Json => &[(FieldKind::Json, "Importar")],
                    Layout::Csv { .. } => &KINDS,
                };
                let options = kinds.iter();
                let options = options.map(|(kind, name)| ((*name).to_owned(), Choice::Kind(*kind)));
                ("Se importa como", options.collect())
            }
        };
        let options: Arc<[_]> = options.into();
        let (border, muted) = (cx.theme().border, cx.theme().muted_foreground);
        let line = || {
            div()
                .flex()
                .items_center()
                .gap_3()
                .flex_shrink_0()
                .h(px(32.))
                .px_3()
                .border_b_1()
                .border_color(border)
        };
        let cell = || div().flex_1().min_w_0().truncate();
        let heading = line()
            .bg(cx.theme().title_bar)
            .text_xs()
            .text_color(muted)
            .child(cell().child("Columna del archivo"))
            .child(cell().child("Primeros valores"))
            .child(cell().child(title));
        let locked = self.is_running() || self.progress.end.is_some();
        let lines = sheet.columns.iter().enumerate().map(|(index, name)| {
            let sample = sheet.sample.iter().filter_map(|row| row[index].as_deref());
            let sample: Vec<_> = sample.take(3).map(short).collect();
            let (choice, chosen) = match to {
                Destination::Table { table, places } => match places[index] {
                    Some(place) => (Choice::Column(place), table.columns[place].name.clone()),
                    None => (Choice::Nothing, NOTHING.into()),
                },
                Destination::Documents { kinds, .. } => {
                    let choice = kinds[index].map_or(Choice::Nothing, Choice::Kind);
                    let mut all = options.iter();
                    let found = all.find(|(_, other)| *other == choice);
                    (
                        choice,
                        found.map_or(NOTHING.into(), |(name, _)| name.clone()),
                    )
                }
            };
            let current = choice;
            let (view, options) = (cx.entity().downgrade(), options.clone());
            let choice = Button::new(("place", index))
                .ghost()
                .small()
                .dropdown_caret(true)
                .when(current == Choice::Nothing, |choice| {
                    choice.text_color(muted)
                })
                .label(SharedString::from(chosen))
                .disabled(locked)
                .dropdown_menu(move |menu, _, _| {
                    let option = |name: String, choice: Choice| {
                        let view = view.clone();
                        PopupMenuItem::new(name)
                            .checked(choice == current)
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |view, cx| view.assign(index, choice, cx));
                            })
                    };
                    let menu = menu
                        .scrollable(true)
                        .item(option(NOTHING.into(), Choice::Nothing));
                    let options = options.iter();
                    options.fold(menu, |menu, (name, choice)| {
                        menu.item(option(name.clone(), *choice))
                    })
                });
            line()
                .child(cell().child(name.clone()))
                .child(cell().text_color(muted).child(sample.join(" · ")))
                .child(cell().child(choice))
        });
        Some(
            div()
                .id("columns")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .text_sm()
                .child(heading)
                .children(lines)
                .into_any_element(),
        )
    }

    fn render_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ready = match &self.content {
            Content::Rows { sheet, to } => {
                (sheet.rows > 0 && to.is_ready()).then_some(("Importar", IconName::Upload))
            }
            Content::Script(_) => Some(("Ejecutar", IconName::Play)),
            _ => None,
        };
        let danger = cx.theme().danger;
        let (ended, running) = (self.progress.end.is_some(), self.is_running());
        let failed = matches!(self.content, Content::Failed(_))
            || matches!(&self.progress.end, Some(end) if *end != End::Done);
        div()
            .flex()
            .flex_shrink_0()
            .gap_1()
            .children(
                (!running && !ended)
                    .then_some(ready)
                    .flatten()
                    .map(|(label, icon)| {
                        let start = Button::new("start-import").small().icon(icon).label(label);
                        let start = match self.production {
                            true => start.danger(),
                            false => start.primary(),
                        };
                        start.on_click(cx.listener(|view, _, _, cx| view.start(cx)))
                    }),
            )
            .children((failed && !running).then(|| {
                Button::new("retry-import")
                    .small()
                    .icon(IconName::RefreshCw)
                    .label("Leer otra vez el archivo")
                    .on_click(cx.listener(|view, _, _, cx| view.retry(cx)))
            }))
            .child(match &self.import {
                Some(_) => Button::new("cancel-import")
                    .small()
                    .icon(Icon::new(IconName::CircleStop).text_color(danger))
                    .label("Cancelar")
                    .disabled(self.progress.committing)
                    .on_click(cx.listener(|view, _, _, _| {
                        if let Some(import) = &view.import {
                            import.cancel();
                        }
                    })),
                None => Button::new("close-import")
                    .ghost()
                    .small()
                    .icon(IconName::X)
                    .label("Cerrar")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ImportEvent::Close))),
            })
    }
}

/// Lo que se sabía del archivo antes de volver a leerlo, con el sitio de cada columna.
type Known = (Arc<Sheet>, Destination);

async fn read_rows(
    importer: &Importer,
    open: Open,
    layout: Option<Layout>,
    known: Option<Known>,
    target: Vec<String>,
) -> Result<Content, String> {
    let sheet = importer.sheet(open, layout).await?;
    let to = match known {
        Some((old, to)) if old.columns == sheet.columns => to,
        Some((_, Destination::Table { table, .. })) => Destination::Table {
            places: sheet.matches(&table.columns),
            table,
        },
        _ => importer.destination(target, &sheet).await?,
    };
    Ok(Content::Rows {
        sheet: Arc::new(sheet),
        to,
    })
}

fn short(text: &str) -> String {
    let line = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut short: String = line.take(SAMPLE_CHARS).collect();
    if text.chars().nth(SAMPLE_CHARS).is_some() {
        short.push('…');
    }
    short
}

fn count(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { one } else { many })
}

/// Con un punto cada tres cifras, a partir de diez mil.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    if n < 10_000 {
        return digits;
    }
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push('.');
        }
        text.push(digit);
    }
    text
}

impl Render for ImportView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (message, tone) = self.message();
        let waiting = !self.is_running() && self.progress.end.is_none();
        let layout = match &self.content {
            Content::Rows { sheet, .. } if waiting => Some(sheet.layout),
            _ => None,
        };
        let (warnings, seriousness) = self.warnings();
        let title = div()
            .flex_1()
            .min_w_0()
            .px_1()
            .truncate()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .child(self.title());
        div()
            .id("import-panel")
            .size_full()
            .flex()
            .flex_col()
            .child(style::bar(cx).child(title).child(self.render_buttons(cx)))
            .child(style::notice("import-status", tone, message, cx))
            .children((waiting && !warnings.is_empty()).then(|| {
                let text = warnings.join(" ");
                style::notice("import-warning", seriousness, text, cx)
            }))
            .children(layout.and_then(|layout| self.render_layout(layout, cx)))
            .children(self.render_columns(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_numbers_are_readable() {
        assert_eq!(thousands(9_999), "9999");
        assert_eq!(thousands(10_000), "10.000");
        assert_eq!(thousands(1_234_567), "1.234.567");
    }
}
