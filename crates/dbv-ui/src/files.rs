//! Panel con los archivos de consultas de una conexión.

use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use dbv_app::files::{Files, Listing, Place, Row, is_within, split};
use dbv_core::{connector::BoxFuture, profile::StorageError};
use gpui_kit::{
    AnyElement, AppContext as _, Context, DragMoveEvent, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, PathPromptOptions,
    Pixels, Render, Role, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, UniformListScrollHandle, Window, actions,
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
    px, uniform_list,
};

use crate::{
    explorer::{INDENT, ROW, ROW_HEIGHT, hidden},
    favorites::name_input,
    query::QueryView,
    style::{self, Tone},
};

actions!(files, [Dismiss]);

/// Envuelve el campo donde se escribe un nombre.
const NAME_CONTEXT: &str = "FileName";

pub(crate) fn keys() -> [KeyBinding; 1] {
    [KeyBinding::new("escape", Dismiss, Some("FileName > Input"))]
}

pub enum FilesEvent {
    Open(PathBuf),
    /// Un archivo, o una carpeta con todo lo que contiene, está en otra ruta.
    Moved(PathBuf, PathBuf),
    /// Está en la papelera.
    Gone(PathBuf),
    /// El texto de una pestaña está en un archivo nuevo.
    Saved {
        query: Entity<QueryView>,
        path: PathBuf,
        text: SharedString,
    },
}

/// Lo que se arrastra.
struct Dragged {
    path: String,
    name: SharedString,
}

/// Lo que se ve junto al ratón mientras se arrastra.
struct Ghost(SharedString);

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_0p5()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_sm()
            .child(self.0.clone())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Above,
    Below,
    Inside,
}

/// Dónde quedaría lo que se está arrastrando.
#[derive(Clone, PartialEq, Eq)]
struct Drop {
    /// Línea donde se señala. `None` si es debajo de todas.
    line: Option<(usize, Edge)>,
    parent: String,
    place: Place,
}

enum Purpose {
    File,
    Folder,
    /// Un archivo con el texto de una pestaña.
    Save(Entity<QueryView>),
    Rename(Row),
}

/// Nombre que se está escribiendo, en su sitio de la lista.
struct Naming {
    purpose: Purpose,
    /// Carpeta donde está, o estará.
    parent: String,
    input: Entity<InputState>,
    _typing: Subscription,
}

/// Una línea de la lista.
#[derive(Clone, Copy)]
enum Line {
    Row(usize),
    /// El campo del nombre, a esa profundidad.
    Name(usize),
}

pub struct FilesView {
    files: Files,
    /// `None` hasta que se lee.
    listing: Option<Listing>,
    failure: Option<SharedString>,
    naming: Option<Naming>,
    /// Espera confirmación para ir a la papelera.
    discarding: Option<Row>,
    /// Carpeta de lo último que se pulsó: lo nuevo se crea ahí.
    parent: String,
    /// El de la pestaña activa.
    current: Option<PathBuf>,
    drop: Option<Drop>,
    scroll: UniformListScrollHandle,
    /// Operaciones pedidas, y la última que se ha visto: una lista antigua no
    /// sustituye a otra posterior.
    asked: u64,
    seen: u64,
    choosing: Option<Task<()>>,
}

impl EventEmitter<FilesEvent> for FilesView {}

impl FilesView {
    pub fn new(files: Files, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            files,
            listing: None,
            failure: None,
            naming: None,
            discarding: None,
            parent: String::new(),
            current: None,
            drop: None,
            scroll: UniformListScrollHandle::new(),
            asked: 0,
            seen: 0,
            choosing: None,
        };
        view.refresh(cx);
        view
    }

    /// Vuelve a leer la carpeta: otros programas también la cambian.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let listed = self.files.list();
        self.run(
            Box::pin(async move { Ok((listed.await?, ())) }),
            cx,
            |_, (), _| {},
        );
    }

    /// Señala el archivo de la pestaña activa.
    pub fn set_current(&mut self, path: Option<&Path>, cx: &mut Context<Self>) {
        if self.current.as_deref() != path {
            self.current = path.map(Path::to_owned);
            cx.notify();
        }
    }

    /// Pregunta con qué nombre se guarda el texto de una pestaña.
    pub fn ask_save(
        &mut self,
        query: Entity<QueryView>,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ask_name(Purpose::Save(query), self.parent.clone(), name, window, cx);
    }

    /// Atiende el resultado de una operación.
    fn run<T: 'static>(
        &mut self,
        done: BoxFuture<'static, Result<(Listing, T), StorageError>>,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        self.asked += 1;
        let turn = self.asked;
        cx.spawn(async move |view, cx| {
            let done = done.await;
            let _ = view.update(cx, |view, cx| match done {
                Ok((listing, value)) => {
                    if turn > view.seen && view.listing.as_ref() != Some(&listing) {
                        view.listing = Some(listing);
                        cx.notify();
                    }
                    view.seen = view.seen.max(turn);
                    then(view, value, cx);
                }
                Err(error) => {
                    view.failure = Some(error.0.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn rows(&self) -> &[Row] {
        self.listing.as_ref().map_or(&[], |listing| &listing.rows)
    }

    /// Las filas, con el nombre que se está escribiendo en su sitio.
    fn lines(&self) -> Vec<Line> {
        let rows = self.rows();
        let mut lines: Vec<_> = (0..rows.len()).map(Line::Row).collect();
        let Some(naming) = &self.naming else {
            return lines;
        };
        let find = |path: &str| rows.iter().position(|row| row.path == path);
        match &naming.purpose {
            Purpose::Rename(row) => {
                if let Some(index) = find(&row.path) {
                    lines[index] = Line::Name(row.depth);
                }
            }
            _ => match find(&naming.parent) {
                Some(index) => lines.insert(index + 1, Line::Name(rows[index].depth + 1)),
                None => lines.insert(0, Line::Name(0)),
            },
        }
        lines
    }

    fn click(&mut self, row: &Row, cx: &mut Context<Self>) {
        self.failure = None;
        if !row.folder {
            self.parent = split(&row.path).0.to_owned();
            if let Some(listing) = &self.listing {
                cx.emit(FilesEvent::Open(on_disk(listing, &row.path)));
            }
            return cx.notify();
        }
        // Cerrarla no es elegirla.
        self.parent = match row.open {
            true => split(&row.path).0.to_owned(),
            false => row.path.clone(),
        };
        let listed = self.files.toggle(&row.path);
        self.run(
            Box::pin(async move { Ok((listed.await?, ())) }),
            cx,
            |_, (), _| {},
        );
    }

    fn ask_name(
        &mut self,
        purpose: Purpose,
        parent: String,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Otro programa pudo borrarla.
        let parent = match self.rows().iter().any(|row| row.path == parent) {
            true => parent,
            false => String::new(),
        };
        let input = name_input(name, window, cx);
        let typing = cx.subscribe(&input, |view, _, event, cx| match event {
            InputEvent::Change => {
                view.failure = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => view.accept_name(cx),
            _ => {}
        });
        self.failure = None;
        self.discarding = None;
        self.naming = Some(Naming {
            purpose,
            parent,
            input,
            _typing: typing,
        });
        let mut lines = self.lines().into_iter();
        if let Some(index) = lines.position(|line| matches!(line, Line::Name(_))) {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn accept_name(&mut self, cx: &mut Context<Self>) {
        let Some(naming) = &self.naming else {
            return;
        };
        let (name, parent) = (naming.input.read(cx).value(), &naming.parent);
        match &naming.purpose {
            Purpose::File => {
                let created = self.files.create(parent, &name, "");
                self.run(created, cx, |view, path, cx| {
                    view.stop_naming(cx);
                    cx.emit(FilesEvent::Open(path));
                });
            }
            Purpose::Save(query) => {
                let query = query.clone();
                let text = query.read(cx).text(cx);
                let created = self.files.create(parent, &name, &text);
                self.run(created, cx, |view, path, cx| {
                    view.stop_naming(cx);
                    cx.emit(FilesEvent::Saved { query, path, text });
                });
            }
            Purpose::Folder => {
                let created = self.files.create_folder(parent, &name);
                self.run(
                    Box::pin(async move { Ok((created.await?, ())) }),
                    cx,
                    |view, (), cx| view.stop_naming(cx),
                );
            }
            Purpose::Rename(row) => {
                let renamed = self.files.rename(&row.path, row.folder, &name);
                self.run(renamed, cx, |view, (from, to), cx| {
                    view.stop_naming(cx);
                    cx.emit(FilesEvent::Moved(from, to));
                });
            }
        }
    }

    fn stop_naming(&mut self, cx: &mut Context<Self>) {
        self.naming = None;
        self.failure = None;
        cx.notify();
    }

    fn discard(&mut self, row: &Row, cx: &mut Context<Self>) {
        self.discarding = None;
        let discarded = self.files.discard(&row.path);
        self.run(discarded, cx, |_, path, cx| cx.emit(FilesEvent::Gone(path)));
        cx.notify();
    }

    /// Pregunta qué carpeta usar.
    fn choose(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Usar esta carpeta".into()),
        });
        self.choosing = Some(cx.spawn(async move |view, cx| {
            let chosen = chosen.await;
            let _ = view.update(cx, |view, cx| {
                view.choosing = None;
                match chosen {
                    Ok(Ok(Some(paths))) => {
                        let Some(path) = paths.into_iter().next() else {
                            return;
                        };
                        view.parent.clear();
                        view.stop_naming(cx);
                        let listed = view.files.choose(path);
                        view.run(
                            Box::pin(async move { Ok((listed.await?, ())) }),
                            cx,
                            |_, (), _| {},
                        );
                    }
                    Ok(Ok(None)) | Err(_) => {}
                    Ok(Err(error)) => {
                        let message = format!("No se pudo elegir la carpeta: {error}");
                        view.failure = Some(message.into());
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// Dónde quedaría `dragged` si se soltara a esa altura de la lista.
    fn drop_at(&self, dragged: &str, y: Pixels) -> Option<Drop> {
        let y = f32::from(y) / ROW_HEIGHT;
        if y < 0. {
            return None;
        }
        let (index, part) = (y as usize, y.fract());
        let rows = self.rows();
        let Some(line) = self.lines().get(index).copied() else {
            return Some(Drop {
                line: None,
                parent: String::new(),
                place: Place::Last,
            });
        };
        let Line::Row(at) = line else {
            return None;
        };
        let row = &rows[at];
        let edge = match (row.folder, part) {
            (true, 0.25..0.75) => Edge::Inside,
            (_, ..0.5) => Edge::Above,
            _ => Edge::Below,
        };
        let sibling = |path: &str| split(path).0.to_owned();
        let (parent, place) = match edge {
            Edge::Above => (sibling(&row.path), Place::Before(row.name.clone())),
            Edge::Inside => (row.path.clone(), Place::Any),
            // Debajo de una carpeta abierta empieza lo que contiene.
            Edge::Below if row.open => match rows.get(at + 1) {
                Some(next) if next.depth > row.depth => {
                    (row.path.clone(), Place::Before(next.name.clone()))
                }
                _ => (row.path.clone(), Place::Any),
            },
            Edge::Below => match rows.get(at + 1) {
                Some(next) if next.depth == row.depth => {
                    (sibling(&row.path), Place::Before(next.name.clone()))
                }
                _ => (sibling(&row.path), Place::Last),
            },
        };
        // Una carpeta no cabe en sí misma.
        (!is_within(&parent, dragged)).then_some(Drop {
            line: Some((index, edge)),
            parent,
            place,
        })
    }

    fn drag(&mut self, event: &DragMoveEvent<Dragged>, cx: &mut Context<Self>) {
        let offset = self.scroll.0.borrow().base_handle.offset().y;
        let position = event.event.position;
        let drop = match event.bounds.contains(&position) {
            true => {
                let y = position.y - event.bounds.top() - offset;
                self.drop_at(&event.drag(cx).path, y)
            }
            false => None,
        };
        if self.drop != drop {
            self.drop = drop;
            cx.notify();
        }
    }

    fn drop(&mut self, dragged: &Dragged, cx: &mut Context<Self>) {
        let Some(Drop { parent, place, .. }) = self.drop.take() else {
            return;
        };
        self.failure = None;
        let moved = self.files.relocate(&dragged.path, &parent, place);
        self.run(moved, cx, |_, (from, to), cx| {
            if from != to {
                cx.emit(FilesEvent::Moved(from, to));
            }
        });
        cx.notify();
    }

    fn render_lines(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let lines = self.lines();
        range
            .filter_map(|index| match lines.get(index)? {
                Line::Row(row) => Some(self.render_row(index, *row, cx)),
                Line::Name(depth) => self.render_name(*depth, cx),
            })
            .collect()
    }

    fn render_name(&self, depth: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let naming = self.naming.as_ref()?;
        let folder = match &naming.purpose {
            Purpose::Folder => true,
            Purpose::Rename(row) => row.folder,
            Purpose::File | Purpose::Save(_) => false,
        };
        let line = div()
            .key_context(NAME_CONTEXT)
            .on_action(cx.listener(|view, _: &Dismiss, _, cx| view.stop_naming(cx)))
            .w_full()
            .h(px(ROW_HEIGHT))
            .pl(px(8. + INDENT * depth as f32 + 18.))
            .pr_1()
            .flex()
            .items_center()
            .gap_1()
            .child(icon(folder, false, cx))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&naming.input)
                        .id("file-name")
                        .aria_label(match folder {
                            true => "Nombre de la carpeta",
                            false => "Nombre del archivo",
                        })
                        .xsmall(),
                ),
            );
        Some(line.into_any_element())
    }

    fn render_row(&self, index: usize, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, hover, active) = (theme.muted_foreground, theme.list_hover, theme.list_active);
        let (mark, target) = (theme.drag_border, theme.drop_target);
        let row = &self.rows()[row];
        let listing = self.listing.as_ref();
        let current = !row.folder
            && listing.map(|listing| on_disk(listing, &row.path)).as_ref() == self.current.as_ref();
        let edge = self.drop.as_ref().filter(|_| cx.has_active_drag());
        let edge = edge.and_then(|drop| drop.line);
        let edge = edge.and_then(|(line, edge)| (line == index).then_some(edge));
        let indent = 8. + INDENT * row.depth as f32;
        let (clicked, inside) = (row.clone(), row.path.clone());
        let (renamed, discarded) = (row.clone(), row.clone());
        let dragged = Dragged {
            path: row.path.clone(),
            name: row.name.clone().into(),
        };
        let kind = if row.folder { "carpeta" } else { "archivo" };
        div()
            .id(("file", index))
            .group(ROW)
            .role(Role::TreeItem)
            .aria_level(row.depth + 1)
            .aria_label(SharedString::from(format!("{}, {kind}", row.name)))
            .aria_selected(current)
            .when(row.folder, |line| line.aria_expanded(row.open))
            .test_support()
            .relative()
            .w_full()
            .h(px(ROW_HEIGHT))
            .pl(px(indent))
            .pr_1()
            .flex()
            .items_center()
            .gap_1()
            .text_sm()
            .cursor_pointer()
            .when(current, |line| line.bg(active))
            .when(!current, |line| line.hover(|line| line.bg(hover)))
            .when(edge == Some(Edge::Inside), |line| line.bg(target))
            .on_click(cx.listener(move |view, _, _, cx| view.click(&clicked, cx)))
            .on_drag(dragged, |dragged, _, _, cx| {
                cx.new(|_| Ghost(dragged.name.clone()))
            })
            .child(div().w(px(14.)).flex_shrink_0().when(row.folder, |arrow| {
                let name = match row.open {
                    true => IconName::ChevronDown,
                    false => IconName::ChevronRight,
                };
                arrow.child(Icon::new(name).xsmall().text_color(muted))
            }))
            .child(icon(row.folder, row.open, cx))
            .child(div().flex_1().min_w_0().truncate().child(row.name.clone()))
            .when(row.folder, |line| {
                line.child(
                    hidden(Button::new(("file-inside", index)))
                        .ghost()
                        .xsmall()
                        .icon(IconName::FilePlus)
                        .tooltip("Nuevo archivo en esta carpeta")
                        .on_click(cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            view.ask_name(Purpose::File, inside.clone(), "", window, cx);
                        })),
                )
            })
            .child(
                hidden(Button::new(("rename-file", index)))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Pencil)
                    .tooltip("Renombrar")
                    .on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        let parent = split(&renamed.path).0.to_owned();
                        let purpose = Purpose::Rename(renamed.clone());
                        view.ask_name(purpose, parent, &renamed.name, window, cx);
                    })),
            )
            .child(
                hidden(Button::new(("discard-file", index)))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Trash)
                    .tooltip("Mover a la papelera")
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.naming = None;
                        view.discarding = Some(discarded.clone());
                        cx.notify();
                    })),
            )
            .children(match edge {
                Some(edge @ (Edge::Above | Edge::Below)) => {
                    let line = div().absolute().left(px(indent)).right_0().h(px(2.));
                    let line = match edge {
                        Edge::Above => line.top_0(),
                        _ => line.bottom_0(),
                    };
                    Some(line.bg(mark))
                }
                _ => None,
            })
            .into_any_element()
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let create = |id, icon, tooltip, purpose: fn() -> Purpose, cx: &mut Context<Self>| {
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .tooltip(tooltip)
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.ask_name(purpose(), view.parent.clone(), "", window, cx);
                }))
        };
        let root = self.listing.as_ref().map(|listing| listing.root.clone());
        let exists = self.listing.as_ref().is_some_and(|listing| listing.exists);
        let name = root.as_deref().and_then(Path::file_name);
        let name = name.map(|name| SharedString::from(name.to_string_lossy().into_owned()));
        let full = root.as_deref().map(|root| root.display().to_string());
        let muted = cx.theme().muted_foreground;
        style::bar(cx)
            .child(create(
                "new-file",
                IconName::FilePlus,
                "Nuevo archivo",
                || Purpose::File,
                cx,
            ))
            .child(create(
                "new-folder",
                IconName::FolderPlus,
                "Nueva carpeta",
                || Purpose::Folder,
                cx,
            ))
            .child(
                div()
                    .id("files-root")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_right()
                    .text_color(muted)
                    .children(name)
                    .when_some(full, |name, full| {
                        name.tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                    }),
            )
            .children(root.filter(|_| exists).map(|root| {
                Button::new("reveal")
                    .ghost()
                    .small()
                    .icon(IconName::FolderOpen)
                    .tooltip("Mostrar en el Finder")
                    .on_click(move |_, _, cx| cx.reveal_path(&root))
            }))
            .child(
                Button::new("choose-folder")
                    .ghost()
                    .small()
                    .icon(IconName::FolderInput)
                    .tooltip("Usar otra carpeta")
                    .on_click(cx.listener(|view, _, _, cx| view.choose(cx))),
            )
    }

    fn render_discarding(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let row = self.discarding.clone()?;
        let question = match row.folder {
            true => format!("¿Mover «{}» y lo que contiene a la papelera?", row.name),
            false => format!("¿Mover «{}» a la papelera?", row.name),
        };
        let buttons = div()
            .flex()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("confirm-discard")
                    .danger()
                    .small()
                    .label("Mover")
                    .on_click(cx.listener(move |view, _, _, cx| view.discard(&row, cx))),
            )
            .child(
                Button::new("keep-file")
                    .small()
                    .label("Conservar")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.discarding = None;
                        cx.notify();
                    })),
            );
        let notice = style::notice("discarding", Tone::Warning, question, cx);
        Some(div().flex_shrink_0().child(notice).child(buttons))
    }
}

fn on_disk(listing: &Listing, path: &str) -> PathBuf {
    let mut full = listing.root.clone();
    full.extend(path.split('/'));
    full
}

fn icon(folder: bool, open: bool, cx: &gpui_kit::App) -> Icon {
    let (icon, color) = match (folder, open) {
        (true, true) => (IconName::FolderOpen, cx.theme().muted_foreground),
        (true, false) => (IconName::Folder, cx.theme().muted_foreground),
        (false, _) => (IconName::FileCode, cx.theme().blue),
    };
    Icon::new(icon).xsmall().text_color(color)
}

impl Render for FilesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lines = self.lines().len();
        let listing = self.listing.as_ref();
        let failure = self.failure.clone().or_else(|| {
            let failure = listing.and_then(|listing| listing.failure.clone());
            failure.map(SharedString::from)
        });
        let empty = listing.filter(|_| lines == 0 && failure.is_none());
        let empty = empty.map(|listing| match listing.lost {
            true => style::empty(
                IconName::FolderOpen,
                "No se encuentra la carpeta",
                format!(
                    "{} se ha movido, se ha borrado o está en un disco sin conectar. Arriba puedes elegir otra.",
                    listing.root.display()
                ),
                cx,
            ),
            false => style::empty(
                IconName::FileCode,
                "Todavía no hay archivos",
                "Crea uno con el primer botón, o guarda la consulta que tengas abierta.",
                cx,
            ),
        });
        let below = self.drop.as_ref().is_some_and(|drop| drop.line.is_none());
        let below = (below && cx.has_active_drag()).then(|| {
            let top = px(ROW_HEIGHT * lines as f32);
            let line = div().absolute().top(top).left(px(8.)).right_0().h(px(2.));
            line.bg(cx.theme().drag_border)
        });
        div()
            .id("files-panel")
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().sidebar)
            .child(self.render_bar(cx))
            .children(self.render_discarding(cx))
            .children(failure.map(|text| style::notice("files-failure", Tone::Danger, text, cx)))
            .child(match empty {
                Some(empty) => div().flex_1().min_h_0().child(empty).into_any_element(),
                // Las alturas se miden desde el borde de esta caja: no lleva márgenes.
                None => div()
                    .id("files")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .mt_1()
                    .on_drag_move(cx.listener(|view, event, _, cx| view.drag(event, cx)))
                    .on_drop(cx.listener(|view, dragged: &Dragged, _, cx| view.drop(dragged, cx)))
                    .child(
                        uniform_list(
                            "files-list",
                            lines,
                            cx.processor(|view, range, _, cx| view.render_lines(range, cx)),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .children(below)
                    .into_any_element(),
            })
    }
}
