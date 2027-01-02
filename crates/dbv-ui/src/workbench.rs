//! Una conexión abierta: su árbol de objetos y sus pestañas.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use dbv_app::{
    connections::Source,
    drafts::Drafts,
    files::{Files, Look, Saved, fingerprint},
    import::{Importer, Kind},
    tab::{End, Outcome, Phase},
};
use dbv_core::{
    connector::{BoxFuture, ObjectKind},
    files::Stamp,
    profile::{Color, StorageError},
    tabs::{SavedFile, SavedTab},
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, PathPromptOptions,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    Window, actions,
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        resizable::{h_resizable, resizable_panel},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    explorer::{ExplorerEvent, ExplorerView},
    favorites::{self, FavoritesView, Opened, SaveBar, SaveBarEvent},
    files::{self, FilesEvent, FilesView},
    history::{Chosen, HistoryView},
    import::{ImportEvent, ImportView},
    panes::Pane,
    query::{self, EditorEvent, QueryView},
    style::{self, Tone},
    themes,
};

actions!(workbench, [ReopenTab, SaveFavorite, SaveFile]);

const CONTEXT: &str = "Workbench";

/// Atajo para recuperar la última pestaña cerrada.
pub const REOPEN_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-t"
} else {
    "ctrl-shift-t"
};

/// Atajo para guardar la pestaña en favoritos.
pub const FAVORITE_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-s"
} else {
    "ctrl-shift-s"
};

/// Atajo para guardar la pestaña en su archivo, o en uno nuevo.
pub const SAVE_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-s"
} else {
    "ctrl-s"
};

/// Cada cuánto se mira si otro programa cambió los archivos.
pub const WATCH_EVERY: Duration = Duration::from_secs(2);

/// Como mucho, lo que se puede perder si la aplicación termina de golpe.
pub const SAVE_DELAY: Duration = Duration::from_millis(500);

/// Registra los atajos. Se llama una vez, después de `gpui_kit::init`.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(REOPEN_KEYS, ReopenTab, Some(CONTEXT)),
        KeyBinding::new(FAVORITE_KEYS, SaveFavorite, Some(CONTEXT)),
        KeyBinding::new(SAVE_KEYS, SaveFile, Some(CONTEXT)),
    ]);
    cx.bind_keys(favorites::keys());
    cx.bind_keys(files::keys());
}

/// Ya se puede dejar la conexión.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Left {
    /// Para volver a la lista.
    Connection,
    /// Para cerrar la ventana.
    Window,
}

/// Título de una pestaña nueva.
const UNTITLED: &str = "Consulta";

const EXPLORER: Pane = Pane {
    name: "explorer",
    index: 0,
    default: 260.,
    range: 160.0..600.,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Closing {
    Tab(usize),
    Everything(Left),
}

/// Resultado de algo que ya está en la cola.
type Written = BoxFuture<'static, Result<(), StorageError>>;

struct Tab {
    /// Con la que se guarda.
    key: String,
    title: SharedString,
    query: Entity<QueryView>,
    /// `None` si es la de la conexión.
    database: Option<String>,
    /// El que se está editando.
    file: Option<OpenFile>,
    /// Tiene cambios sin guardar en el espacio de trabajo.
    unsaved: bool,
    _edits: Subscription,
}

/// Un archivo abierto en una pestaña.
struct OpenFile {
    path: PathBuf,
    /// Huella de lo que había en él la última vez que se leyó o se guardó.
    base: Option<u64>,
    /// `None` si hay que volver a leerlo.
    stamp: Option<Stamp>,
    /// La pestaña tiene cambios que no están en él.
    dirty: bool,
    problem: Option<FileProblem>,
    /// Cuenta lo que se escribe y se guarda. Lo que se leyó antes ya no vale.
    version: u64,
    saving: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileProblem {
    /// Otro programa lo cambió, y en la pestaña hay cambios sin guardar.
    Changed,
    Missing,
}

/// Lo que enseña el panel de la izquierda.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Objects,
    Files,
}

/// Lo que está a la vista en lugar de la pestaña activa.
enum Panel {
    /// Su vista está aparte, porque sigue en marcha al ocultarla.
    Import,
    History(Entity<HistoryView>, #[allow(dead_code)] Subscription),
    Favorites(Entity<FavoritesView>, #[allow(dead_code)] Subscription),
}

pub struct Workbench {
    name: SharedString,
    color: Color,
    source: Source,
    explorer: Entity<ExplorerView>,
    /// `None` si la aplicación no puede usar el disco.
    files: Option<(Entity<FilesView>, Subscription)>,
    side: Side,
    tabs: Vec<Tab>,
    active: usize,
    panel: Option<Panel>,
    /// La última importación. Sigue en marcha aunque se mire otra cosa.
    importing: Option<(Entity<ImportView>, Subscription)>,
    /// Espera a que se elija el archivo que se va a importar.
    choosing: Option<Task<()>>,
    /// Pregunta con qué nombre guardar la pestaña activa.
    naming: Option<(Entity<SaveBar>, Subscription)>,
    /// Cierre que espera confirmación, porque revertiría una transacción.
    closing: Option<Closing>,
    /// Algo que se pidió desde el árbol y no se pudo hacer.
    failure: Option<SharedString>,
    /// Espera antes de guardar los últimos cambios.
    saving: Option<Task<()>>,
    reopening: Option<Task<()>>,
    /// Espera a que se confirmen las transacciones antes de cerrar.
    committing: Option<Task<()>>,
    opening: Option<Task<()>>,
    _watch: Task<()>,
    _activation: Subscription,
    _events: Subscription,
}

impl EventEmitter<Left> for Workbench {}

impl Workbench {
    pub fn new(
        name: String,
        color: Color,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let explorer = source.explorer();
        let importer = source.importer(None);
        let scripts = importer.as_ref().is_some_and(Importer::has_scripts);
        let explorer = cx.new(|cx| {
            let mut view = ExplorerView::new(explorer, window, cx);
            view.set_importable(importer.is_some(), scripts);
            view
        });
        let events = cx.subscribe_in(
            &explorer,
            window,
            |bench, _, event, window, cx| match event {
                ExplorerEvent::Data(path, kind) => bench.show_data(path, *kind, window, cx),
                ExplorerEvent::Query(path) => {
                    let (database, _) = bench.source.locate(path);
                    bench.add(UNTITLED, "", database, window, cx);
                    bench.focus_editor(window, cx);
                }
                ExplorerEvent::Import(path) => {
                    let (database, table) = bench.source.locate(path);
                    bench.choose_file(Some(table.to_vec()), database, cx);
                }
                ExplorerEvent::RunFile => bench.choose_file(None, bench.database(), cx),
                ExplorerEvent::Definition(path, definition) => {
                    let name = bench.source.title(path);
                    bench.failure = None;
                    match definition {
                        Ok(text) => {
                            let (database, _) = bench.source.locate(path);
                            bench.add(&format!("DDL de {name}"), text, database, window, cx);
                        }
                        Err(error) => {
                            let message = format!("No se pudo leer el DDL de {name}. {error}");
                            bench.failure = Some(message.into());
                            cx.notify();
                        }
                    }
                }
            },
        );
        let files = source.files().cloned().map(|files| {
            let view = cx.new(|cx| FilesView::new(files, cx));
            let events = cx.subscribe_in(&view, window, Self::attend_files);
            (view, events)
        });
        let watch = cx.spawn_in(window, async move |bench, cx| {
            loop {
                cx.background_executor().timer(WATCH_EVERY).await;
                let looked = bench.update_in(cx, |bench, window, cx| {
                    if window.is_window_active() {
                        bench.look_at_disk(window, cx);
                    }
                });
                if looked.is_err() {
                    break;
                }
            }
        });
        let activation = cx.observe_window_activation(window, |bench, window, cx| {
            if window.is_window_active() {
                bench.look_at_disk(window, cx);
            }
        });
        let mut bench = Self {
            name: name.into(),
            color,
            source,
            explorer,
            files,
            side: Side::Objects,
            tabs: Vec::new(),
            active: 0,
            panel: None,
            importing: None,
            choosing: None,
            naming: None,
            closing: None,
            failure: None,
            saving: None,
            reopening: None,
            committing: None,
            opening: None,
            _watch: watch,
            _activation: activation,
            _events: events,
        };
        let restored = bench.source.restored();
        let (restored, last, failure) = match restored {
            Ok((tabs, last)) => (tabs.to_vec(), last, None),
            Err(error) => (Vec::new(), 0, Some(SharedString::from(error.0.clone()))),
        };
        if restored.is_empty() {
            let completer = bench.explorer.read(cx).completer(None);
            let text = query::starter(completer.syntax());
            bench.add(UNTITLED, text, None, window, cx);
        }
        for tab in restored {
            bench.restore(tab, window, cx);
        }
        bench.active = last;
        bench.failure = failure;
        cx.on_release(|bench, cx| drop(bench.write(cx))).detach();
        cx.on_app_quit(|bench, cx| {
            let written = bench.write(cx);
            async move {
                for written in written {
                    let _ = written.await;
                }
            }
        })
        .detach();
        bench
    }

    /// Base de datos de la pestaña activa. Lo nuevo se abre en la misma.
    fn database(&self) -> Option<String> {
        self.tabs.get(self.active)?.database.clone()
    }

    /// Una pestaña vacía no se guarda hasta que se escribe en ella.
    fn add(
        &mut self,
        title: &str,
        text: &str,
        database: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = SavedTab {
            key: Drafts::new_key(),
            title: title.to_owned(),
            text: text.to_owned(),
            database,
            file: None,
        };
        self.restore(tab, window, cx);
        if !text.is_empty() {
            self.tabs[self.active].unsaved = true;
            self.save(cx);
        }
    }

    /// Editor y resultados de una pestaña, que conectará a `database`.
    fn query(
        &self,
        text: &str,
        database: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<QueryView>, Subscription) {
        let source = self.source.tab(database);
        let production = self.source.is_production();
        let panes = self.source.panes().clone();
        let tree = self.explorer.read(cx);
        let completer = tree.completer(database);
        // Si solo se ve la de la conexión, no hace falta decir cuál es.
        let named = (tree.shows_databases() || database.is_some())
            .then(|| {
                database
                    .map(str::to_owned)
                    .or_else(|| self.source.database())
            })
            .flatten();
        let explorer = self.explorer.downgrade();
        let query = cx.new(|cx| {
            let mut query = QueryView::new(source, text, window, cx);
            query.suggest(completer, window, cx);
            query.set_production(production);
            query.set_panes(panes);
            if let Some(name) = named {
                query.set_database(name, explorer);
            }
            query
        });
        let edits = cx.subscribe_in(
            &query,
            window,
            |bench, query, event, window, cx| match event {
                EditorEvent::Edited => bench.edited(query, cx),
                EditorEvent::Blurred => bench.save(cx),
                EditorEvent::Restructured => bench.explorer.read(cx).refresh(),
                EditorEvent::Database(name) => bench.move_to(query, name, window, cx),
            },
        );
        (query, edits)
    }

    /// Sigue con una pestaña en otra base de datos. Es otra conexión, así que sus resultados
    /// se descartan.
    fn move_to(
        &mut self,
        query: &Entity<QueryView>,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.tabs.iter().position(|tab| tab.query == *query) else {
            return;
        };
        let (text, manual, problem) = {
            let query = query.read(cx);
            let snapshot = query.tab().snapshot();
            let problem = if !snapshot.phase.is_runnable() {
                Some(
                    "Espera a que termine la consulta, o cancélala, para cambiar de base de datos.",
                )
            } else if snapshot.in_transaction() {
                Some("Confirma o revierte la transacción antes de cambiar de base de datos.")
            } else if query.has_changes(cx) {
                Some("Aplica o descarta los cambios de la tabla antes de cambiar de base de datos.")
            } else {
                None
            };
            (query.text(cx), query.tab().is_manual(), problem)
        };
        self.failure = problem.map(SharedString::from);
        if problem.is_some() {
            return cx.notify();
        }
        let database = (self.source.database().as_deref() != Some(name)).then(|| name.to_owned());
        let (query, edits) = self.query(&text, database.as_deref(), window, cx);
        query.read(cx).tab().set_manual(manual);
        let tab = &mut self.tabs[index];
        (tab.query, tab._edits, tab.database) = (query, edits, database);
        tab.unsaved = true;
        self.remember_database(index, cx);
        // Lo que se estaba nombrando era de la anterior.
        self.naming = None;
        self.save(cx);
        self.focus_editor(window, cx);
        cx.notify();
    }

    /// Abre una pestaña que ya está guardada, sin ejecutarla.
    fn restore(&mut self, tab: SavedTab, window: &mut Window, cx: &mut Context<Self>) {
        // La conexión pudo cambiar a esa misma.
        let own = self.source.database();
        let database = tab.database.filter(|name| own.as_ref() != Some(name));
        let (query, edits) = self.query(&tab.text, database.as_deref(), window, cx);
        self.tabs.push(Tab {
            key: tab.key,
            title: tab.title.into(),
            query,
            database,
            file: tab.file.map(|file| OpenFile {
                path: file.path,
                base: file.base,
                stamp: None,
                dirty: file.dirty,
                problem: None,
                version: 0,
                saving: false,
            }),
            unsaved: false,
            _edits: edits,
        });
        self.look_at(self.tabs.len() - 1, window, cx);
        self.active = self.tabs.len() - 1;
        self.panel = None;
        self.naming = None;
        self.closing = None;
        self.failure = None;
        cx.notify();
    }

    fn edited(&mut self, query: &Entity<QueryView>, cx: &mut Context<Self>) {
        for tab in self.tabs.iter_mut().filter(|tab| tab.query == *query) {
            tab.unsaved = true;
            if let Some(file) = &mut tab.file {
                file.dirty = true;
                file.version += 1;
                cx.notify();
            }
        }
        // Se cuenta desde el primer cambio: escribir sin parar no lo retrasa.
        if self.saving.is_none() {
            self.saving = Some(cx.spawn(async move |bench, cx| {
                cx.background_executor().timer(SAVE_DELAY).await;
                let _ = bench.update(cx, Self::save);
            }));
        }
    }

    /// Guarda los cambios pendientes y avisa si no se puede.
    fn save(&mut self, cx: &mut Context<Self>) {
        let written = self.write(cx);
        for written in written {
            self.report(written, cx);
        }
        cx.notify();
    }

    /// Pone en la cola los cambios pendientes.
    fn write(&mut self, cx: &App) -> Vec<Written> {
        self.saving = None;
        let drafts = self.source.drafts();
        let unsaved = self.tabs.iter_mut().filter(|tab| tab.unsaved);
        let written = unsaved.map(|tab| {
            tab.unsaved = false;
            let text = tab.query.read(cx).text(cx);
            let file = tab.file.as_mut().map(|file| {
                // Puede que se haya deshecho todo.
                file.dirty = file.base != Some(fingerprint(&text));
                SavedFile {
                    path: file.path.clone(),
                    base: file.base,
                    dirty: file.dirty,
                }
            });
            drafts.save(SavedTab {
                key: tab.key.clone(),
                title: tab.title.to_string(),
                text: text.to_string(),
                database: tab.database.clone(),
                file,
            })
        });
        written.collect()
    }

    fn report(&self, written: Written, cx: &mut Context<Self>) {
        cx.spawn(async move |bench, cx| {
            if let Err(error) = written.await {
                let _ = bench.update(cx, |bench, cx| {
                    bench.failure = Some(error.0.into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn files(&self) -> Option<Files> {
        self.source.files().cloned()
    }

    fn position(&self, query: &Entity<QueryView>) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.query == *query)
    }

    fn attend_files(
        &mut self,
        _: &Entity<FilesView>,
        event: &FilesEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FilesEvent::Open(path) => self.open_file(path.clone(), window, cx),
            FilesEvent::Moved(from, to) => {
                for tab in &mut self.tabs {
                    let Some(file) = &mut tab.file else {
                        continue;
                    };
                    let Ok(inside) = file.path.strip_prefix(from) else {
                        continue;
                    };
                    // Unir una ruta vacía le añadiría una barra al final.
                    file.path = match inside.as_os_str().is_empty() {
                        true => to.clone(),
                        false => to.join(inside),
                    };
                    file.version += 1;
                    tab.title = file_title(&file.path);
                    tab.unsaved = true;
                }
                self.save(cx);
            }
            FilesEvent::Gone(path) => {
                // El texto se queda en la pestaña, ya sin archivo.
                for tab in &mut self.tabs {
                    if tab
                        .file
                        .take_if(|file| file.path.starts_with(path))
                        .is_some()
                    {
                        tab.unsaved = true;
                    }
                }
                self.save(cx);
            }
            FilesEvent::Saved { query, path, text } => {
                let Some(index) = self.position(query) else {
                    return;
                };
                let tab = &mut self.tabs[index];
                tab.title = file_title(path);
                tab.file = Some(OpenFile {
                    path: path.clone(),
                    base: Some(fingerprint(text)),
                    stamp: None,
                    dirty: false,
                    problem: None,
                    version: 0,
                    saving: false,
                });
                // También averigua si se ha seguido escribiendo.
                tab.unsaved = true;
                self.remember_database(index, cx);
                self.save(cx);
                self.focus_editor(window, cx);
            }
        }
    }

    /// El archivo de una pestaña se volverá a abrir en la misma base de datos.
    fn remember_database(&self, index: usize, cx: &mut Context<Self>) {
        let (Some(files), Some(tab)) = (self.files(), self.tabs.get(index)) else {
            return;
        };
        // Sin ella, desde cualquier sesión se llega a todas.
        let own = self.source.database();
        if let (Some(file), Some(own)) = (&tab.file, own) {
            let name = tab.database.clone().unwrap_or(own);
            self.report(files.set_database(&file.path, name), cx);
        }
    }

    /// Abre un archivo en una pestaña, sin ejecutarlo, o va a la que ya lo tiene.
    fn open_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let mut files = self.tabs.iter().map(|tab| tab.file.as_ref());
        if let Some(index) = files.position(|file| file.is_some_and(|file| file.path == path)) {
            self.active = index;
            self.panel = None;
            self.naming = None;
            self.closing = None;
            self.failure = None;
            self.focus_editor(window, cx);
            return cx.notify();
        }
        let Some(files) = self.files() else {
            return;
        };
        let read = files.read(&path);
        self.opening = Some(cx.spawn_in(window, async move |bench, cx| {
            let read = read.await;
            let _ = bench.update_in(cx, |bench, window, cx| match read {
                Ok(contents) => {
                    let tab = SavedTab {
                        key: Drafts::new_key(),
                        title: file_title(&path).to_string(),
                        text: contents.text,
                        database: contents.database.or_else(|| bench.database()),
                        file: Some(SavedFile {
                            path,
                            base: Some(contents.print),
                            dirty: false,
                        }),
                    };
                    bench.restore(tab, window, cx);
                    bench.tabs[bench.active].unsaved = true;
                    bench.remember_database(bench.active, cx);
                    bench.save(cx);
                    bench.focus_editor(window, cx);
                }
                Err(error) => {
                    bench.failure = Some(error.0.into());
                    cx.notify();
                }
            });
        }));
    }

    /// Otros programas también cambian los archivos.
    fn look_at_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.side == Side::Files
            && let Some((view, _)) = &self.files
        {
            view.update(cx, |view, cx| view.refresh(cx));
        }
        for index in 0..self.tabs.len() {
            self.look_at(index, window, cx);
        }
    }

    /// Mira si el archivo de una pestaña ha cambiado en el disco.
    fn look_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(files), Some(tab)) = (self.files(), self.tabs.get(index)) else {
            return;
        };
        let Some(file) = tab.file.as_ref().filter(|file| !file.saving) else {
            return;
        };
        let (query, version) = (tab.query.clone(), file.version);
        let look = files.look(&file.path, file.stamp);
        cx.spawn_in(window, async move |bench, cx| {
            // Si no se puede leer, se dirá al guardar.
            let Ok(look) = look.await else {
                return;
            };
            let _ = bench.update_in(cx, |bench, window, cx| {
                bench.looked(&query, version, look, window, cx);
            });
        })
        .detach();
    }

    fn looked(
        &mut self,
        query: &Entity<QueryView>,
        version: u64,
        look: Look,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.position(query) else {
            return;
        };
        let tab = &mut self.tabs[index];
        // Si entretanto se escribió o se guardó, se volverá a mirar.
        let current = |file: &&mut OpenFile| file.version == version && !file.saving;
        let Some(file) = tab.file.as_mut().filter(current) else {
            return;
        };
        let problem = file.problem;
        match look {
            Look::Same => return,
            Look::Missing => {
                file.stamp = None;
                file.problem = Some(FileProblem::Missing);
            }
            Look::Changed(contents) => {
                file.stamp = Some(contents.stamp);
                let same = query.read(cx).text(cx) == contents.text;
                if !same && file.dirty {
                    let known = file.base == Some(contents.print);
                    file.problem = (!known).then_some(FileProblem::Changed);
                } else {
                    file.problem = None;
                    if !same || file.dirty || file.base != Some(contents.print) {
                        file.base = Some(contents.print);
                        file.dirty = false;
                        tab.unsaved = true;
                    }
                    if !same {
                        set_text(query, contents.text, window, cx);
                    }
                }
            }
        }
        if tab.unsaved {
            self.save(cx);
        } else if tab.file.as_ref().map(|file| file.problem) != Some(problem) {
            cx.notify();
        }
    }

    /// Guarda la pestaña activa en su archivo. Si no tiene, pregunta el nombre de uno.
    fn save_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        if tab.file.is_some() {
            return self.save_tab(self.active, false, window, cx);
        }
        let Some((view, _)) = &self.files else {
            return;
        };
        let name = match tab.title.as_ref() {
            UNTITLED => "",
            title => title,
        };
        let query = tab.query.clone();
        view.update(cx, |view, cx| view.ask_save(query, name, window, cx));
        self.side = Side::Files;
        self.panel = None;
        self.naming = None;
        cx.notify();
    }

    /// Con `leave`, cierra la pestaña cuando se haya guardado.
    fn save_tab(&mut self, index: usize, leave: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(files) = self.files() else {
            return;
        };
        let tab = &mut self.tabs[index];
        let Some(file) = tab.file.as_mut().filter(|file| !file.saving) else {
            return;
        };
        let (query, text) = (tab.query.clone(), tab.query.read(cx).text(cx));
        file.saving = true;
        file.version += 1;
        self.failure = None;
        let saved = files.save(&file.path, &text, file.base);
        cx.spawn_in(window, async move |bench, cx| {
            let saved = saved.await;
            let _ = bench.update_in(cx, |bench, window, cx| {
                let Some(index) = bench.position(&query) else {
                    return;
                };
                let tab = &mut bench.tabs[index];
                let Some(file) = &mut tab.file else {
                    return;
                };
                file.saving = false;
                file.version += 1;
                match saved {
                    Ok(Saved::Done(stamp)) => {
                        file.base = Some(fingerprint(&text));
                        file.stamp = Some(stamp);
                        file.problem = None;
                        tab.unsaved = true;
                        bench.save(cx);
                        if let Some((view, _)) = &bench.files {
                            view.update(cx, |view, cx| view.refresh(cx));
                        }
                        if leave {
                            bench.close(Closing::Tab(index), false, window, cx);
                        }
                    }
                    Ok(Saved::Changed) => {
                        file.problem = Some(FileProblem::Changed);
                        bench.active = index;
                        bench.closing = None;
                    }
                    Err(error) => bench.failure = Some(error.0.into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Resuelve que el archivo de la pestaña activa cambiara fuera: con `mine`, lo
    /// sustituye; si no, lo carga.
    fn settle(&mut self, mine: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(files), Some(tab)) = (self.files(), self.tabs.get(self.active)) else {
            return;
        };
        let Some(file) = &tab.file else {
            return;
        };
        let (query, read) = (tab.query.clone(), files.read(&file.path));
        cx.spawn_in(window, async move |bench, cx| {
            let read = read.await;
            let _ = bench.update_in(cx, |bench, window, cx| {
                let Some(index) = bench.position(&query) else {
                    return;
                };
                let tab = &mut bench.tabs[index];
                let Some(file) = &mut tab.file else {
                    return;
                };
                file.version += 1;
                match read {
                    Ok(contents) => {
                        file.base = Some(contents.print);
                        file.stamp = Some(contents.stamp);
                        file.problem = None;
                        tab.unsaved = true;
                        if mine {
                            bench.save_tab(index, false, window, cx);
                        } else {
                            set_text(&query, contents.text, window, cx);
                            bench.save(cx);
                        }
                    }
                    Err(error) => bench.failure = Some(error.0.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_file_problem(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let file = self.tabs.get(self.active)?.file.as_ref()?;
        let problem = file.problem.filter(|_| self.panel.is_none())?;
        let text = match problem {
            FileProblem::Changed => {
                "Otro programa ha cambiado este archivo, y aquí hay cambios sin guardar."
            }
            FileProblem::Missing => "Este archivo ya no está en su carpeta.",
        };
        let notice = style::notice("file-problem", Tone::Warning, text, cx).child(div().flex_1());
        Some(match problem {
            FileProblem::Changed => notice
                .child(
                    Button::new("load-theirs")
                        .small()
                        .label("Cargar el del disco")
                        .on_click(cx.listener(|bench, _, window, cx| {
                            bench.settle(false, window, cx);
                        })),
                )
                .child(
                    Button::new("save-mine")
                        .small()
                        .label("Guardar lo mío")
                        .on_click(cx.listener(|bench, _, window, cx| {
                            bench.settle(true, window, cx);
                        })),
                ),
            FileProblem::Missing => notice.child(
                Button::new("save-again")
                    .small()
                    .label("Volver a crearlo")
                    .on_click(cx.listener(|bench, _, window, cx| bench.save_file(window, cx))),
            ),
        })
    }

    fn render_side(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some((files, _)) = &self.files else {
            return self.explorer.clone().into_any_element();
        };
        let choice = |id, icon, label, side, cx: &mut Context<Self>| {
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .label(label)
                .selected(self.side == side)
                .on_click(cx.listener(move |bench, _, window, cx| {
                    bench.side = side;
                    bench.look_at_disk(window, cx);
                    cx.notify();
                }))
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                style::bar(cx)
                    .child(choice(
                        "side-objects",
                        IconName::Database,
                        "Objetos",
                        Side::Objects,
                        cx,
                    ))
                    .child(choice(
                        "side-files",
                        IconName::FileCode,
                        "Archivos",
                        Side::Files,
                        cx,
                    )),
            )
            .child(div().flex_1().min_h_0().child(match self.side {
                Side::Objects => self.explorer.clone().into_any_element(),
                Side::Files => files.clone().into_any_element(),
            }))
            .into_any_element()
    }

    fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reopened = self.source.drafts().reopen();
        self.reopening = Some(cx.spawn_in(window, async move |bench, cx| {
            let reopened = reopened.await;
            let _ = bench.update_in(cx, |bench, window, cx| match reopened {
                Ok(Some(tab)) => bench.restore(tab, window, cx),
                Ok(None) => {}
                Err(error) => {
                    bench.failure = Some(error.0.into());
                    cx.notify();
                }
            });
        }));
    }

    fn toggle_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.naming = None;
        self.panel = match self.panel.take() {
            Some(Panel::History(..)) => None,
            _ => {
                let history = self.source.history().clone();
                let view = cx.new(|cx| HistoryView::new(history, window, cx));
                let chosen = cx.subscribe_in(&view, window, |bench, _, chosen, window, cx| {
                    let Chosen(text) = chosen;
                    bench.add(UNTITLED, text, bench.database(), window, cx);
                });
                Some(Panel::History(view, chosen))
            }
        };
        cx.notify();
    }

    /// Pregunta qué archivo importar. Sin `table`, es un script.
    fn choose_file(
        &mut self,
        table: Option<Vec<String>>,
        database: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.failure = None;
        if self.is_importing(cx) {
            self.panel = Some(Panel::Import);
            self.naming = None;
            self.failure = Some("Espera a que termine la importación en marcha.".into());
            return cx.notify();
        }
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Importar".into()),
        });
        self.choosing = Some(cx.spawn(async move |bench, cx| {
            let chosen = chosen.await;
            let _ = bench.update(cx, |bench, cx| {
                bench.choosing = None;
                match chosen {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            bench.import(path, table, database, cx);
                        }
                    }
                    Ok(Ok(None)) | Err(_) => {}
                    Ok(Err(error)) => {
                        let message = format!("No se pudo elegir el archivo: {error}");
                        bench.failure = Some(message.into());
                    }
                }
                cx.notify();
            });
        }));
    }

    fn import(
        &mut self,
        path: PathBuf,
        table: Option<Vec<String>>,
        database: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(importer) = self.source.importer(database.as_deref()) else {
            return;
        };
        if Kind::of(&path) == Kind::Script && !importer.has_scripts() {
            let message = "Aquí van archivos JSON o CSV, no de SQL.";
            self.failure = Some(message.into());
            return;
        }
        // Un script dice por sí mismo a qué tablas van sus filas.
        let table = table.filter(|_| Kind::of(&path) == Kind::Rows);
        let production = self.source.is_production();
        let shown = self.explorer.read(cx).shows_databases() || database.is_some();
        let database = database.or_else(|| self.source.database());
        let database = database.filter(|_| shown);
        let view = cx.new(|cx| ImportView::new(importer, path, table, database, production, cx));
        let events = cx.subscribe(&view, |bench, _, event, cx| {
            match event {
                ImportEvent::Close => {
                    bench.importing = None;
                    bench.panel.take_if(|panel| matches!(panel, Panel::Import));
                }
                ImportEvent::Restructured => bench.explorer.read(cx).refresh(),
            }
            cx.notify();
        });
        self.importing = Some((view, events));
        self.panel = Some(Panel::Import);
        self.naming = None;
    }

    fn is_importing(&self, cx: &App) -> bool {
        let importing = self.importing.as_ref();
        importing.is_some_and(|(view, _)| view.read(cx).is_running())
    }

    fn toggle_favorites(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.naming = None;
        self.panel = match self.panel.take() {
            Some(Panel::Favorites(..)) => None,
            _ => {
                let favorites = self.source.favorites().clone();
                let view = cx.new(|cx| FavoritesView::new(favorites, window, cx));
                let opened = cx.subscribe_in(&view, window, |bench, _, opened, window, cx| {
                    let Opened(favorite) = opened;
                    bench.add(&favorite.name, &favorite.text, bench.database(), window, cx);
                    bench.focus_editor(window, cx);
                });
                Some(Panel::Favorites(view, opened))
            }
        };
        cx.notify();
    }

    fn focus_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active) {
            let editor = tab.query.read(cx).editor().clone();
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    /// Pregunta el nombre para guardar la pestaña activa. Propone su título, que es
    /// el del favorito si se abrió desde uno.
    fn name_favorite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let title = match tab.title.as_ref() {
            UNTITLED => "",
            title => title,
        };
        let (favorites, query) = (self.source.favorites().clone(), tab.query.clone());
        let bar = cx.new(|cx| SaveBar::new(favorites, title, query, window, cx));
        let events = cx.subscribe_in(&bar, window, |bench, _, event, window, cx| {
            bench.naming = None;
            if let SaveBarEvent::Saved(name) = event
                && let Some(tab) = bench.tabs.get_mut(bench.active)
            {
                tab.title = name.clone();
                tab.unsaved = true;
            }
            bench.focus_editor(window, cx);
            bench.save(cx);
            cx.notify();
        });
        self.panel = None;
        self.naming = Some((bar, events));
        cx.notify();
    }

    fn show_data(
        &mut self,
        path: &[String],
        kind: ObjectKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = self.source.title(path);
        let (database, inside) = self.source.locate(path);
        let text = self.source.preview(inside, kind);
        self.add(&title, &text, database, window, cx);
        self.tabs[self.active]
            .query
            .update(cx, |query, cx| query.run(cx));
    }

    /// Pide cerrar la ventana. Devuelve `false` si antes hay algo que confirmar.
    pub fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.any_open(Closing::Everything(Left::Window), cx);
        if open {
            self.closing = Some(Closing::Everything(Left::Window));
            cx.notify();
        }
        !open
    }

    fn closed_by(&self, closing: Closing) -> &[Tab] {
        match closing {
            Closing::Tab(index) => self.tabs.get(index..=index).unwrap_or_default(),
            Closing::Everything(_) => &self.tabs,
        }
    }

    /// Cerrar eso cortaría una importación, revertiría alguna transacción o perdería cambios de una tabla.
    fn any_open(&self, closing: Closing, cx: &App) -> bool {
        if matches!(closing, Closing::Everything(_)) && self.is_importing(cx) {
            return true;
        }
        if self.unsaved_file(closing) {
            return true;
        }
        let mut closed = self.closed_by(closing).iter();
        closed.any(|tab| {
            let query = tab.query.read(cx);
            query.in_transaction() || query.has_changes(cx)
        })
    }

    /// Cerrar esa pestaña dejaría cambios fuera de su archivo. Al salir no se pregunta:
    /// la pestaña vuelve como estaba.
    fn unsaved_file(&self, closing: Closing) -> bool {
        let Closing::Tab(index) = closing else {
            return false;
        };
        let file = self.tabs.get(index).and_then(|tab| tab.file.as_ref());
        file.is_some_and(|file| file.dirty)
    }

    /// Confirma las transacciones de lo que se va a cerrar y después lo cierra. Si
    /// alguna no se puede confirmar, no cierra nada.
    fn commit_and_close(&mut self, closing: Closing, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.closed_by(closing).iter().map(|tab| &tab.query);
        let open: Vec<_> = open
            .filter(|query| query.read(cx).in_transaction())
            .cloned()
            .collect();
        self.closing = None;
        self.failure = None;
        self.committing = Some(cx.spawn_in(window, async move |bench, cx| {
            let mut stuck = None;
            for query in open {
                let changes = query.update(cx, |query, cx| {
                    let started = query.end(End::Commit, cx);
                    started.then(|| query.tab().changes())
                });
                let committed = match changes {
                    Some(mut changes) => {
                        let ended = changes.wait_for(|s| !matches!(s.phase, Phase::Ending(_)));
                        let done = Phase::Finished(Outcome::Ended(End::Commit));
                        ended.await.is_ok_and(|s| s.phase == done)
                    }
                    None => false,
                };
                if !committed {
                    stuck = Some(query);
                    break;
                }
            }
            let _ = bench.update_in(cx, |bench, window, cx| {
                let Some(stuck) = stuck else {
                    // Si entretanto se abrió otra transacción, se vuelve a preguntar.
                    return bench.close(closing, false, window, cx);
                };
                let place = bench.tabs.iter().position(|tab| tab.query == stuck);
                bench.active = place.unwrap_or(bench.active);
                bench.panel = None;
                bench.naming = None;
                let message = "No se ha cerrado nada: esta transacción no se pudo confirmar.";
                bench.failure = Some(message.into());
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Cierra lo indicado. Si revertiría una transacción, antes hay que confirmarlo.
    fn close(
        &mut self,
        closing: Closing,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !confirmed && self.any_open(closing, cx) {
            self.closing = Some(closing);
            if let Closing::Tab(index) = closing {
                self.active = index;
                self.panel = None;
                self.naming = None;
            }
            cx.notify();
            return;
        }
        self.closing = None;
        match closing {
            Closing::Tab(index) if index < self.tabs.len() => {
                self.naming = None;
                // Lo último que se escribió también se podrá recuperar.
                self.save(cx);
                let closed = self.tabs.remove(index);
                let database = closed.database;
                let closed = self.source.drafts().close(&closed.key);
                self.report(closed, cx);
                if self.active > index || self.active == self.tabs.len() {
                    self.active = self.active.saturating_sub(1);
                }
                if self.tabs.is_empty() {
                    self.add(UNTITLED, "", database, window, cx);
                }
            }
            Closing::Tab(_) => {}
            Closing::Everything(left) => cx.emit(left),
        }
        cx.notify();
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let warning = self.closing.map(|closing| {
            let closed = self.closed_by(closing).iter().map(|tab| tab.query.read(cx));
            let (mut open, mut changed) = (false, false);
            for query in closed {
                open |= query.in_transaction();
                changed |= query.has_changes(cx);
            }
            let importing = matches!(closing, Closing::Everything(_)) && self.is_importing(cx);
            // Lo del archivo se pregunta cuando no hay nada más grave.
            let file = !open && !changed && self.unsaved_file(closing);
            let question = match (closing, open, changed) {
                _ if file => "El archivo tiene cambios sin guardar.",
                _ if importing => "Hay una importación en marcha, que se cancelaría.",
                (Closing::Tab(_), _, false) => "La pestaña tiene una transacción abierta.",
                (Closing::Everything(_), _, false) => "Hay pestañas con una transacción abierta.",
                (_, false, true) => "Hay cambios en la tabla sin aplicar.",
                (_, true, true) => "Hay una transacción abierta y cambios en la tabla sin aplicar.",
            };
            let leave = match open {
                _ if importing => "Cancelar y cerrar",
                true => "Revertir y cerrar",
                false => "Descartar y cerrar",
            };
            // Confirmar la transacción no aplicaría los cambios de la tabla.
            let commits = open && !changed && !importing;
            let mut open = self.closed_by(closing).iter().map(|tab| tab.query.read(cx));
            let can_commit = open.all(|query| {
                let snapshot = query.tab().snapshot();
                !snapshot.in_transaction() || snapshot.can_end(End::Commit)
            });
            style::notice("closing", Tone::Warning, question, cx)
                .child(div().flex_1())
                .children(file.then(|| {
                    Button::new("save-leave")
                        .small()
                        .label("Guardar y cerrar")
                        .on_click(cx.listener(move |bench, _, window, cx| {
                            if let Closing::Tab(index) = closing {
                                bench.save_tab(index, true, window, cx);
                            }
                        }))
                }))
                .children(commits.then(|| {
                    Button::new("commit-leave")
                        .small()
                        .label("Confirmar y cerrar")
                        .disabled(!can_commit)
                        .on_click(cx.listener(move |bench, _, window, cx| {
                            bench.commit_and_close(closing, window, cx);
                        }))
                }))
                .child(
                    Button::new("leave")
                        .small()
                        .danger()
                        .label(leave)
                        .on_click(cx.listener(move |bench, _, window, cx| {
                            bench.close(closing, true, window, cx);
                        })),
                )
                .child(
                    Button::new("stay")
                        .small()
                        .label("Seguir aquí")
                        .on_click(cx.listener(|bench, _, _, cx| {
                            bench.closing = None;
                            cx.notify();
                        })),
                )
        });
        let production = self.source.is_production();
        let danger = cx.theme().danger;
        let connection = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap_1()
            .child(
                Button::new("back")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowLeft)
                    .label("Conexiones")
                    .on_click(cx.listener(|bench, _, window, cx| {
                        bench.close(Closing::Everything(Left::Connection), false, window, cx);
                    })),
            )
            .child(style::divider(cx))
            .child(
                div()
                    .id("connection-color")
                    .role(Role::Image)
                    .aria_label(format!("Color: {}", style::color_name(self.color)))
                    .test_support()
                    .flex_shrink_0()
                    .ml_1()
                    .size(px(10.))
                    .rounded_full()
                    .bg(style::paint(self.color, cx)),
            )
            .child(
                div()
                    .min_w_0()
                    .px_1()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.name.clone()),
            )
            .children(production.then(|| self::production("production", cx)));
        let bar = style::title_bar(cx)
            .when(production, |bar| {
                bar.border_b_2()
                    .border_color(danger)
                    .bg(cx.theme().title_bar.blend(danger.opacity(0.12)))
            })
            .child(connection)
            .child(themes::picker(cx));
        div().child(bar).children(warning)
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (border, muted, selected) = (theme.border, theme.muted_foreground, theme.tab_active);
        let (accent, hover) = (theme.primary, theme.list_hover);
        div()
            .id("tabs")
            .role(Role::TabList)
            .flex()
            .flex_shrink_0()
            .items_center()
            .overflow_x_scroll()
            .h(px(style::BAR_HEIGHT))
            .pr_2()
            .border_b_1()
            .border_color(border)
            .bg(theme.tab_bar)
            .children(self.tabs.iter().enumerate().map(|(index, tab)| {
                let active = index == self.active && self.panel.is_none();
                let dirty = tab.file.as_ref().is_some_and(|file| file.dirty);
                div()
                    .id(("tab", index))
                    .role(Role::Tab)
                    .aria_label(match dirty {
                        true => format!("{}, sin guardar", tab.title).into(),
                        false => tab.title.clone(),
                    })
                    .aria_selected(active)
                    .test_support()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1p5()
                    .h_full()
                    .max_w(px(220.))
                    .pl_3()
                    .pr_1p5()
                    .border_r_1()
                    .border_color(border)
                    .text_sm()
                    .cursor_pointer()
                    .relative()
                    .when(active, |tab| {
                        let line = div().absolute().bottom_0().left_0().right_0();
                        tab.bg(selected).child(line.h(px(2.)).bg(accent))
                    })
                    .when(!active, |tab| {
                        tab.text_color(muted).hover(|tab| tab.bg(hover))
                    })
                    .on_click(cx.listener(move |bench, _, _, cx| {
                        bench.active = index;
                        bench.panel = None;
                        bench.naming = None;
                        bench.closing = None;
                        bench.failure = None;
                        cx.notify();
                    }))
                    .child(
                        Icon::new(match tab.file {
                            Some(_) => IconName::FileCode,
                            None => IconName::SquareTerminal,
                        })
                        .xsmall()
                        .text_color(if active { accent } else { muted }),
                    )
                    .child(div().min_w_0().truncate().child(tab.title.clone()))
                    .children(dirty.then(|| style::dot(Tone::Warning, cx)))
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
                        bench.add(UNTITLED, "", bench.database(), window, cx);
                    })),
            )
            .child(
                Button::new("reopen-tab")
                    .ghost()
                    .small()
                    .icon(IconName::Undo2)
                    .tooltip("Recuperar la última pestaña cerrada")
                    .on_click(cx.listener(|bench, _, window, cx| bench.reopen(window, cx))),
            )
            .child(div().flex_1())
            .children(self.importing.as_ref().map(|_| {
                Button::new("importing")
                    .ghost()
                    .small()
                    .icon(IconName::Upload)
                    .label("Importación")
                    .selected(matches!(self.panel, Some(Panel::Import)))
                    .on_click(cx.listener(|bench, _, _, cx| {
                        bench.naming = None;
                        bench.panel = match bench.panel.take() {
                            Some(Panel::Import) => None,
                            _ => Some(Panel::Import),
                        };
                        cx.notify();
                    }))
            }))
            .child(
                Button::new("save-favorite")
                    .ghost()
                    .small()
                    .icon(IconName::Star)
                    .tooltip("Guardar esta consulta en favoritos")
                    .on_click(cx.listener(|bench, _, window, cx| {
                        bench.name_favorite(window, cx);
                    })),
            )
            .child(
                Button::new("favorites")
                    .ghost()
                    .small()
                    .label("Favoritos")
                    .selected(matches!(self.panel, Some(Panel::Favorites(..))))
                    .on_click(cx.listener(|bench, _, window, cx| {
                        bench.toggle_favorites(window, cx);
                    })),
            )
            .child(
                Button::new("history")
                    .ghost()
                    .small()
                    .icon(IconName::ScrollText)
                    .label("Historial")
                    .selected(matches!(self.panel, Some(Panel::History(..))))
                    .on_click(cx.listener(|bench, _, window, cx| {
                        bench.toggle_history(window, cx);
                    })),
            )
    }
}

/// El nombre del archivo.
fn file_title(path: &Path) -> SharedString {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned().into()
}

/// Cambia el texto de un editor sin que cuente como escrito.
fn set_text(query: &Entity<QueryView>, text: String, window: &mut Window, cx: &mut App) {
    let editor = query.read(cx).editor().clone();
    editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
}

/// Marca de una conexión de producción.
pub(crate) fn production(id: impl Into<ElementId>, cx: &App) -> gpui_kit::AnyElement {
    style::badge(id, Tone::Danger, "Producción", cx)
}

impl Render for Workbench {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.panel {
            Some(Panel::History(view, _)) => Some(view.clone().into_any_element()),
            Some(Panel::Favorites(view, _)) => Some(view.clone().into_any_element()),
            Some(Panel::Import) => {
                let importing = self.importing.as_ref();
                importing.map(|(view, _)| view.clone().into_any_element())
            }
            None => {
                let tab = self.tabs.get(self.active);
                tab.map(|tab| tab.query.clone().into_any_element())
            }
        };
        if let Some((view, _)) = &self.files {
            let tab = self.tabs.get(self.active);
            let file = tab.and_then(|tab| tab.file.as_ref());
            let path = file.map(|file| file.path.clone());
            view.update(cx, |view, cx| view.set_current(path.as_deref(), cx));
        }
        let panes = Some(self.source.panes());
        div()
            .key_context(CONTEXT)
            .on_action(cx.listener(|bench, _: &ReopenTab, window, cx| bench.reopen(window, cx)))
            .on_action(cx.listener(|bench, _: &SaveFavorite, window, cx| {
                bench.name_favorite(window, cx);
            }))
            .on_action(cx.listener(|bench, _: &SaveFile, window, cx| {
                bench.save_file(window, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_bar(cx))
            .children(
                self.failure
                    .clone()
                    .map(|failure| style::notice("failure", Tone::Danger, failure, cx)),
            )
            .child(
                div().flex_1().min_h_0().child(
                    EXPLORER
                        .remember(h_resizable("workbench"), panes)
                        .child(EXPLORER.panel(panes).child(self.render_side(cx)))
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .child(self.render_tabs(cx))
                                    .children(self.naming.as_ref().map(|(bar, _)| bar.clone()))
                                    .children(self.render_file_problem(cx))
                                    .child(div().flex_1().min_h_0().children(content)),
                            ),
                        ),
                ),
            )
    }
}
