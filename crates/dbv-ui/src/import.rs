//! Importación de un archivo: qué trae, a dónde va y cómo avanza.

use std::{fs::File, io::Read, path::PathBuf, sync::Arc};

use dbv_app::import::{End, Import, Importer, Layout, Open, Progress, Rows, Script, Sheet};
use dbv_core::edit::Table;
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
    Rows {
        sheet: Arc<Sheet>,
        table: Arc<Table>,
        /// Columna de la tabla a la que va cada columna del archivo.
        places: Vec<Option<usize>>,
    },
    Script(Arc<Script>),
}

pub struct ImportView {
    importer: Importer,
    path: PathBuf,
    /// Tabla que recibe las filas. Un script no la necesita.
    target: Option<Vec<String>>,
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
        production: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            importer,
            path,
            target,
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
            Content::Rows {
                sheet,
                table,
                places,
            } => Some((sheet.clone(), table.clone(), places.clone())),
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

    /// Manda una columna del archivo a otra de la tabla, o a ninguna.
    fn assign(&mut self, index: usize, target: Option<usize>, cx: &mut Context<Self>) {
        if let Content::Rows { places, .. } = &mut self.content {
            // Dos columnas no pueden ir a la misma.
            for place in places.iter_mut() {
                place.take_if(|place| Some(*place) == target);
            }
            places[index] = target;
            cx.notify();
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.is_running() || self.progress.end.is_some() {
            return;
        }
        let import = match &self.content {
            Content::Rows {
                sheet,
                table,
                places,
            } if places.iter().any(Option::is_some) => self.importer.load(Rows {
                open: self.open(),
                sheet: sheet.clone(),
                table: table.clone(),
                places: places.clone(),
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
        match &self.target {
            Some(target) => format!("Importar {file} en {}", target.join(".")),
            None => format!("Ejecutar {file}"),
        }
    }

    /// Lo que hay que saber ahora.
    fn message(&self) -> (String, Tone) {
        let (total, one, many) = match &self.content {
            Content::Reading => return ("Leyendo el archivo…".into(), Tone::Quiet),
            Content::Failed(problem) => return (problem.to_string(), Tone::Danger),
            Content::Rows { sheet, .. } => (sheet.rows, "fila", "filas"),
            Content::Script(script) => (script.len() as u64, "sentencia", "sentencias"),
        };
        let all = count(total, one, many);
        let done = self.progress.done;
        match &self.progress.end {
            Some(End::Failed(problem)) => return (problem.clone(), Tone::Danger),
            Some(End::Cancelled { partial }) => {
                let (kept, tone) = match partial {
                    true => (
                        "Parte de lo que ya se había ejecutado no se ha revertido.",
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
        } else if let Content::Rows { .. } = &self.content {
            warnings.push("Se añaden todas las filas o ninguna.".to_owned());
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
        let Content::Rows {
            sheet,
            table,
            places,
        } = &self.content
        else {
            return None;
        };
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
            .child(cell().child("Columna de la tabla"));
        let locked = self.is_running() || self.progress.end.is_some();
        let lines = sheet.columns.iter().enumerate().map(|(index, name)| {
            let sample = sheet.sample.iter().filter_map(|row| row[index].as_deref());
            let sample: Vec<_> = sample.take(3).map(short).collect();
            let place = places[index];
            let chosen = place.map_or("No importar", |place| &table.columns[place].name);
            let (view, options) = (cx.entity().downgrade(), table.clone());
            let choice = Button::new(("place", index))
                .ghost()
                .small()
                .dropdown_caret(true)
                .when(place.is_none(), |choice| choice.text_color(muted))
                .label(SharedString::from(chosen.to_owned()))
                .disabled(locked)
                .dropdown_menu(move |menu, _, _| {
                    let option = |name: String, target: Option<usize>| {
                        let view = view.clone();
                        PopupMenuItem::new(name).checked(target == place).on_click(
                            move |_, _, cx| {
                                let _ = view.update(cx, |view, cx| view.assign(index, target, cx));
                            },
                        )
                    };
                    let menu = menu
                        .scrollable(true)
                        .item(option("No importar".into(), None));
                    let columns = options.columns.iter().enumerate();
                    columns.filter(|(_, column)| column.loadable()).fold(
                        menu,
                        |menu, (target, column)| {
                            let name = format!("{} · {}", column.name, column.native_type);
                            menu.item(option(name, Some(target)))
                        },
                    )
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
            Content::Rows { sheet, places, .. } => {
                let any = places.iter().any(Option::is_some);
                (sheet.rows > 0 && any).then_some(("Importar", IconName::Upload))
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
type Known = (Arc<Sheet>, Arc<Table>, Vec<Option<usize>>);

async fn read_rows(
    importer: &Importer,
    open: Open,
    layout: Option<Layout>,
    known: Option<Known>,
    target: Vec<String>,
) -> Result<Content, String> {
    let sheet = importer.sheet(open, layout).await?;
    let (table, places) = match known {
        Some((old, table, places)) if old.columns == sheet.columns => (table, places),
        Some((_, table, _)) => {
            let places = sheet.matches(&table.columns);
            (table, places)
        }
        None => {
            let table = importer.table(target).await;
            let table = table.map_err(|error| error.to_string())?;
            let places = sheet.matches(&table.columns);
            (Arc::new(table), places)
        }
    };
    Ok(Content::Rows {
        places,
        sheet: Arc::new(sheet),
        table,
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
