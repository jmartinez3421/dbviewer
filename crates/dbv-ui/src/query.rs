//! Editor, botones, tabla de resultados y estado de una pestaña.

use std::{env, mem, ops::Range, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use dbv_app::{
    arrange::{Arranged, Arrangement},
    complete::Completer,
    export::{self, Export, Format as FileFormat, Progress, full_text},
    panes::Panes,
    tab::{End, Outcome, Phase, ReadAll, Snapshot, Tab},
};
use dbv_core::{
    capabilities::{Language, Syntax},
    connector::SessionState,
    export::Output,
    results::{Cell as Read, Status},
};
use dbv_sql::{
    effect::{Danger, commits_silently, danger, restructures},
    format::format,
    split,
};
use dbv_sql::{source::single_table, split::statement_is};
use dbv_storage::export::ExportFile;
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    KeyBinding, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, WeakEntity, Window, actions,
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Editor, EditorState, Input, InputEvent, InputState, ShowCompletions},
        menu::{DropdownMenu as _, PopupMenuItem},
        resizable::{h_resizable, resizable_panel, v_resizable},
        table::{DataTable, TableEvent, TableState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    assist::{self, Assist},
    explorer::ExplorerView,
    grid::{CellInput as Cell, Grid},
    inspect::{Inspector, InspectorEvent},
    panes::Pane,
    style::{self, Tone},
};

mod edit;

pub use edit::CELL_CONTEXT;
use edit::{Large, Reload, Review, Then};

actions!(query, [Explain, Format, Run, RunAll]);

const CONTEXT: &str = "Query";

/// Espera a que se deje de escribir el filtro.
pub const FILTER_DELAY: Duration = Duration::from_millis(200);

/// Atajo para ejecutar.
pub const RUN_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-enter"
} else {
    "ctrl-enter"
};

/// Atajo para ejecutar todo el script.
pub const RUN_ALL_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-enter"
} else {
    "ctrl-shift-enter"
};

/// Atajo para dar formato.
pub const FORMAT_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-f"
} else {
    "ctrl-shift-f"
};

/// Atajo para ver el plan.
pub const EXPLAIN_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-e"
} else {
    "ctrl-shift-e"
};

/// Atajo para pedir sugerencias sin escribir nada.
pub const SUGGEST_KEYS: &str = "ctrl-space";

/// Registra los atajos. Se llama una vez, después de `gpui_kit::init`.
pub fn init(cx: &mut App) {
    assist::init(cx);
    cx.bind_keys(edit::keys());
    cx.bind_keys([
        KeyBinding::new(RUN_KEYS, Run, Some(CONTEXT)),
        // El editor también usa este atajo cuando tiene el foco.
        KeyBinding::new(RUN_KEYS, Run, Some("Query > Input")),
        KeyBinding::new(SUGGEST_KEYS, ShowCompletions, Some("Query > Input")),
        KeyBinding::new(RUN_ALL_KEYS, RunAll, Some(CONTEXT)),
        KeyBinding::new(EXPLAIN_KEYS, Explain, Some(CONTEXT)),
        KeyBinding::new(EXPLAIN_KEYS, Explain, Some("Query > Input")),
        KeyBinding::new(FORMAT_KEYS, Format, Some(CONTEXT)),
        KeyBinding::new(FORMAT_KEYS, Format, Some("Query > Input")),
        KeyBinding::new(RUN_ALL_KEYS, RunAll, Some("Query > Input")),
    ]);
}

const EDITOR: Pane = Pane {
    name: "editor",
    index: 0,
    default: 160.,
    range: 60.0..2000.,
};

const INSPECTOR: Pane = Pane {
    name: "inspector",
    index: 1,
    default: 380.,
    range: 160.0..1200.,
};

/// Texto ejecutado, para situar un error aunque el editor ya haya cambiado.
#[derive(Default)]
struct Script {
    text: SharedString,
    statements: Vec<Range<usize>>,
    /// Su resultado es un plan, que se lee como texto.
    plan: bool,
}

impl Script {
    /// Línea de una posición dentro de una sentencia. En un texto de una sola línea
    /// no aporta nada.
    fn texts(&self) -> impl Iterator<Item = &str> {
        self.statements
            .iter()
            .map(|range| &self.text[range.clone()])
    }

    fn line(&self, statement: usize, position: Option<usize>) -> Option<usize> {
        let start = self.statements.get(statement)?.start;
        // Sin posición solo sirve para saber qué sentencia falló.
        if position.is_none() && self.statements.len() < 2 || !self.text.contains('\n') {
            return None;
        }
        let before = self.text.as_bytes().get(..start + position.unwrap_or(0))?;
        Some(before.iter().filter(|byte| **byte == b'\n').count() + 1)
    }
}

/// Lo que se pidió ejecutar y espera confirmación.
struct Pending {
    source: Range<usize>,
    script: Script,
    question: SharedString,
}

/// Último resultado que se llevó a un archivo.
struct Exporting {
    path: PathBuf,
    progress: Progress,
    /// La tabla mostraba las filas ordenadas o filtradas.
    arranged: bool,
    /// Al descartarla se abandona.
    export: Option<Export>,
    _changes: Task<()>,
}

fn script(text: SharedString, statements: Vec<Range<usize>>) -> Script {
    Script {
        text,
        statements,
        plan: false,
    }
}

/// Cambios en el editor.
pub enum EditorEvent {
    Edited,
    /// Dejó de tener el foco.
    Blurred,
    /// Lo que se ejecutó pudo crear, cambiar o borrar tablas.
    Restructured,
    /// Se quiere seguir en otra base de datos, que necesita otra conexión.
    Database(String),
}

impl EventEmitter<EditorEvent> for QueryView {}

pub struct QueryView {
    tab: Rc<Tab>,
    snapshot: Snapshot,
    script: Script,
    /// Sentencias de las que salieron los resultados.
    texts: Vec<SharedString>,
    /// Posición del resultado que se muestra.
    shown: usize,
    /// Filas recibidas que conoce la tabla. El resultado puede tener ya más.
    rows: usize,
    editor: Entity<EditorState>,
    assist: Entity<Assist>,
    /// Lo último que se ejecutó aún no ha terminado.
    awaited: bool,
    /// Hay cambios de estructura que los demás aún no ven.
    restructured: bool,
    table: Entity<TableState<Grid>>,
    /// Texto en el que alguna sentencia se quedó sin formato. Se avisa hasta que cambie.
    unformatted: Option<SharedString>,
    formatting: Option<Task<()>>,
    /// Hay que confirmar lo más destructivo.
    production: bool,
    /// Base de datos en la que se ejecuta, si hay varias, y el árbol que las conoce.
    database: Option<(SharedString, WeakEntity<ExplorerView>)>,
    /// Recuerda el tamaño de los paneles.
    panes: Option<Panes>,
    pending: Option<Pending>,
    exporting: Option<Exporting>,
    /// Espera a que se elija el archivo.
    choosing: Option<Task<()>>,
    failure: Option<SharedString>,
    _changes: Task<()>,
    /// A la vista si existe.
    inspector: Option<(Entity<Inspector>, Subscription)>,
    /// El valor que se inspecciona está en disco.
    awaiting: bool,
    filter: Entity<InputState>,
    /// Llegó otro resultado: el filtro era del anterior.
    forget_filter: bool,
    arranging: Option<Task<()>>,
    /// Se está leyendo lo que quedaba.
    reading: Option<ReadAll>,
    plan: Option<Entity<EditorState>>,
    /// Las filas parecen salir de una sola tabla.
    can_edit: bool,
    /// Se está averiguando si de verdad se pueden editar.
    describing: Option<Task<()>>,
    _cell: Option<Subscription>,
    large: Option<Large>,
    review: Option<Review>,
    /// Los cambios revisados se están aplicando.
    applying: bool,
    reloading: Option<Reload>,
    /// Qué pasó con los últimos cambios, hasta que se ejecute otra cosa.
    saved: Option<&'static str>,
    _filtered: Subscription,
    _edits: Subscription,
    _selection: Subscription,
}

impl QueryView {
    pub fn new(tab: Tab, text: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tab = Rc::new(tab);
        let text = SharedString::from(text.to_owned());
        let syntax = *tab.syntax();
        let editor = cx.new(|cx| assist::editor(text, syntax, window, cx));
        let assist = cx.new(|cx| Assist::new(editor.clone(), window, cx));
        let edits = cx.subscribe(&editor, |view: &mut Self, editor, event, cx| match event {
            InputEvent::Change => {
                let text = editor.read(cx).value();
                view.unformatted.take_if(|noted| *noted != text);
                view.pending = None;
                // El error que explicaba ya no es de este texto.
                editor.update(cx, |editor, cx| editor.clear_diagnostic_popover(cx));
                cx.emit(EditorEvent::Edited);
            }
            InputEvent::Blur => cx.emit(EditorEvent::Blurred),
            _ => {}
        });
        let view = cx.entity().downgrade();
        let sorted = move |_: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |view, cx| view.rearrange(Duration::ZERO, cx));
        };
        let grid = Grid::new(tab.clone(), sorted);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filtrar filas"));
        let filtered = cx.subscribe(&filter, |view: &mut Self, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                view.rearrange(FILTER_DELAY, cx);
            }
        });
        let table = cx.new(|cx| {
            TableState::new(grid, window, cx)
                .cell_selectable(true)
                .multiple(true)
        });
        let selection = cx.subscribe_in(&table, window, |view, _, event, window, cx| match event {
            TableEvent::DoubleClickedCell(row, column) => {
                view.edit(Then::Edit(*row, *column), window, cx);
            }
            TableEvent::SelectCell(..) | TableEvent::ClearSelection => view.inspect(window, cx),
            _ => {}
        });
        let mut changes = tab.changes();
        let listen = cx.spawn_in(window, async move |view, cx| {
            while changes.changed().await.is_ok() {
                // Varios cambios seguidos se atienden juntos.
                changes.borrow_and_update();
                let synced = view.update_in(cx, |view, window, cx| {
                    view.sync(cx);
                    if mem::take(&mut view.forget_filter) {
                        view.filter
                            .update(cx, |filter, cx| filter.set_value("", window, cx));
                    }
                    view.show_plan(window, cx);
                    if view.awaiting {
                        view.inspect(window, cx);
                    }
                });
                if synced.is_err() {
                    break;
                }
            }
        });
        Self {
            snapshot: tab.snapshot(),
            script: Script::default(),
            texts: Vec::new(),
            shown: 0,
            rows: 0,
            tab,
            editor,
            assist,
            awaited: false,
            restructured: false,
            table,
            unformatted: None,
            formatting: None,
            production: false,
            database: None,
            panes: None,
            pending: None,
            exporting: None,
            choosing: None,
            failure: None,
            _changes: listen,
            inspector: None,
            awaiting: false,
            filter,
            forget_filter: false,
            arranging: None,
            reading: None,
            plan: None,
            can_edit: false,
            describing: None,
            _cell: None,
            large: None,
            review: None,
            applying: false,
            reloading: None,
            saved: None,
            _filtered: filtered,
            _edits: edits,
            _selection: selection,
        }
    }

    /// Ayuda a escribir con los objetos de la conexión.
    pub fn suggest(&mut self, completer: Completer, window: &mut Window, cx: &mut Context<Self>) {
        self.assist
            .update(cx, |assist, cx| assist.connect(completer, window, cx));
    }

    /// Pone las comillas que falten en lo que se acaba de escribir y lo ejecuta.
    fn finish_and(
        &mut self,
        run: fn(&mut Self, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.assist
            .update(cx, |assist, cx| assist.settle(window, cx));
        run(self, cx);
    }

    /// Pide confirmación antes de lo más destructivo.
    pub fn set_production(&mut self, production: bool) {
        self.production = production;
    }

    /// Enseña en qué base de datos se ejecuta y deja elegir entre las del árbol.
    pub fn set_database(&mut self, name: String, explorer: WeakEntity<ExplorerView>) {
        self.database = Some((name.into(), explorer));
    }

    /// Recuerda ahí el tamaño de los paneles.
    pub fn set_panes(&mut self, panes: Panes) {
        self.panes = Some(panes);
    }

    pub fn tab(&self) -> &Tab {
        &self.tab
    }

    /// Lo que hay escrito.
    pub fn text(&self, cx: &App) -> SharedString {
        self.editor.read(cx).value()
    }

    pub fn editor(&self) -> &Entity<EditorState> {
        &self.editor
    }

    pub fn table(&self) -> &Entity<TableState<Grid>> {
        &self.table
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        self.snapshot = self.tab.snapshot();
        self.rows = self.table.update(cx, |table, cx| {
            let visible = table.visible_range().rows().clone();
            if table
                .delegate_mut()
                .sync(&self.snapshot, self.shown, visible)
            {
                self.arranging = None;
                // Al releer las mismas filas, el filtro sigue valiendo.
                self.forget_filter = self.reloading.is_none();
                (self.describing, self._cell) = (None, None);
                (self.large, self.review) = (None, None);
                table.clear_selection(cx);
                table.refresh(cx);
                if !self.snapshot.results.is_empty() {
                    table.scroll_to_row(0, cx);
                }
            }
            cx.notify();
            table.delegate().received()
        });
        if matches!(self.snapshot.phase, Phase::Finished(_)) {
            self.finished(cx);
            self.reading = None;
            // Lo que se ordenó o filtró pudo quedarse corto.
            let table = self.table.read(cx).delegate();
            let arranged = table.arranged();
            if arranged.is_some_and(|arranged| (arranged.scanned as usize) < self.rows) {
                self.rearrange(Duration::ZERO, cx);
            }
        }
        self.can_edit = self.is_candidate();
        self.restore(cx);
        self.applied(cx);
        cx.notify();
    }

    /// Señala en el editor dónde falló y avisa si pueden haber cambiado las tablas.
    fn finished(&mut self, cx: &mut Context<Self>) {
        if self.restructured && !self.snapshot.in_transaction() {
            self.restructured = false;
            cx.emit(EditorEvent::Restructured);
        }
        let Phase::Finished(Outcome::Failed(error)) = &self.snapshot.phase else {
            return;
        };
        // El plan se pide con otro texto, y el del editor pudo cambiar mientras tanto.
        let same = !self.script.plan && self.editor.read(cx).value() == self.script.text;
        if !mem::take(&mut self.awaited) || !same {
            return;
        }
        let statement = self.script.statements.get(self.snapshot.statement);
        let place = statement.zip(error.position);
        let place = place.map(|(range, at)| (range.start + at, error.to_string()));
        self.assist.update(cx, |assist, cx| assist.fail(place, cx));
    }

    /// Ordena y filtra las filas leídas, en segundo plano.
    fn rearrange(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let arrangement = Arrangement {
            sort: self.table.read(cx).delegate().sort,
            filter: self.filter.read(cx).value().trim().to_owned(),
        };
        let result = self.snapshot.results.get(self.shown);
        let Some(set) = result.filter(|_| !arrangement.is_empty()).cloned() else {
            self.arranging = None;
            self.failure = None;
            return self.show_arranged(None, cx);
        };
        let tab = self.tab.clone();
        self.arranging = Some(cx.spawn(async move |view, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let arranged = tab.arrange(set, arrangement).await;
            let _ = view.update(cx, |view, cx| {
                view.arranging = None;
                match arranged {
                    Ok(arranged) => {
                        view.failure = None;
                        view.show_arranged(Some(arranged), cx);
                    }
                    Err(problem) => {
                        view.failure = Some(problem.into());
                        view.table
                            .update(cx, |table, _| table.delegate_mut().sort = None);
                        view.show_arranged(None, cx);
                    }
                }
            });
        }));
        cx.notify();
    }

    fn show_arranged(&mut self, arranged: Option<Arranged>, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            let before = table.delegate().arranged();
            if before.is_none() && arranged.is_none() {
                return;
            }
            table.delegate_mut().arrange(arranged);
            table.clear_selection(cx);
            table.refresh(cx);
            table.scroll_to_row(0, cx);
            // Las filas que se ven son otras, aunque estén en el mismo sitio.
            let visible = table.visible_range().rows().clone();
            table.delegate().show(&visible);
            cx.notify();
        });
        cx.notify();
    }

    fn read_rest(&mut self, cx: &mut Context<Self>) {
        self.reading = Some(self.tab.read_all());
        cx.notify();
    }

    /// Sobre qué filas se ordenó o filtró.
    fn scope(&self, cx: &App) -> Option<String> {
        let arranged = self.table.read(cx).delegate().arranged()?;
        let set = self.snapshot.results.get(self.shown)?;
        let scanned = count(arranged.scanned, "fila", "filas");
        let now = set.view(0..0);
        let whole = now.status == Status::Complete && now.total_rows == arranged.scanned;
        let filtered = !self.filter.read(cx).value().trim().is_empty();
        let rest = match now.status {
            Status::Partial(_) | Status::Failed(_) => "El resultado está incompleto.",
            _ => "El resultado tiene más.",
        };
        Some(match (filtered, whole) {
            (true, true) => format!("{} de {scanned}", arranged.rows.len()),
            (true, false) => {
                let found = arranged.rows.len();
                format!("{found} de las {scanned} leídas. {rest}")
            }
            (false, true) => format!("Ordenado entero: {scanned}"),
            (false, false) => format!("Ordenadas solo las {scanned} leídas. {rest}"),
        })
    }

    /// Ejecuta lo seleccionado o, si no hay nada, la sentencia del cursor.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let (text, selected) = (editor.value(), editor.selected_range());
        let (source, statements) = match text.get(selected.clone()) {
            Some(part) if !part.trim().is_empty() => {
                let found = split::statements(part, self.tab.syntax()).into_iter();
                let moved =
                    |range: Range<_>| range.start + selected.start..range.end + selected.start;
                (selected.clone(), found.map(moved).collect())
            }
            _ => {
                let all = split::statements(&text, self.tab.syntax());
                let chosen = split::at(&all, editor.cursor());
                let Some(chosen) = chosen.map(|index| all[index].clone()) else {
                    return;
                };
                (chosen.clone(), vec![chosen])
            }
        };
        self.ask(source, script(text, statements), cx);
    }

    /// Pide el plan de la sentencia del cursor, sin ejecutarla.
    pub fn explain(&mut self, cx: &mut Context<Self>) {
        let (syntax, editor) = (self.tab.syntax(), self.editor.read(cx));
        let text = editor.value();
        let all = split::statements(&text, syntax);
        let chosen = split::at(&all, editor.cursor()).map(|index| all[index].clone());
        let Some(chosen) = chosen.filter(|_| !syntax.explain.is_empty()) else {
            return;
        };
        let asked = statement_is(&text[chosen.clone()], "explain", syntax);
        let prefix = if asked { "" } else { syntax.explain };
        // Se añade en su sitio para que las líneas de los errores sigan siendo las mismas.
        let text = [&text[..chosen.start], prefix, &text[chosen.start..]].concat();
        let range = chosen.start..chosen.end + prefix.len();
        let script = Script {
            text: text.into(),
            statements: vec![range.clone()],
            plan: true,
        };
        self.ask(range, script, cx);
    }

    /// Al terminar, reúne las líneas del plan.
    fn show_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let done = matches!(self.snapshot.phase, Phase::Finished(Outcome::Done { .. }));
        if !self.script.plan || !done || self.plan.is_some() {
            return;
        }
        // Con varias columnas se entiende mejor como tabla.
        let result = self.snapshot.results.first();
        let Some(set) = result.filter(|set| set.columns().len() == 1) else {
            return;
        };
        let window_of_rows = set.view(0..u64::MAX);
        let lines = window_of_rows
            .rows()
            .map(|row| match window_of_rows.get(row, 0) {
                Some(Read::Loaded(value)) => full_text(value).unwrap_or_default(),
                _ => "…".into(),
            });
        let text = lines.collect::<Vec<_>>().join("\n");
        self.plan = Some(cx.new(|cx| EditorState::new(window, cx).default_value(text)));
        cx.notify();
    }

    /// Da formato a lo seleccionado o a todo el texto. Se puede deshacer.
    fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let (text, selected) = (editor.value(), editor.selected_range());
        let range = match text.get(selected.clone()) {
            Some(part) if !part.trim().is_empty() => selected,
            _ => 0..text.len(),
        };
        let (original, syntax) = (text.clone(), *self.tab.syntax());
        let part = range.clone();
        let formatted = cx
            .background_executor()
            .spawn(async move { format(&original[part], &syntax) });
        self.formatting = Some(cx.spawn_in(window, async move |view, cx| {
            let formatted = formatted.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.formatting = None;
                // Si mientras tanto se escribió algo, manda lo escrito.
                let editor = view.editor.read(cx);
                if editor.value() != text {
                    return;
                }
                let new = [&text[..range.start], &formatted.text, &text[range.end..]].concat();
                if new != *text {
                    let cursor = same_place(&text, editor.cursor(), &new);
                    view.editor.update(cx, |editor, cx| {
                        editor.replace_all(new, window, cx);
                        editor.set_selected_range(cursor..cursor, cx);
                    });
                    // El aviso del cambio llega al terminar esta actualización.
                    let assist = view.assist.clone();
                    cx.defer(move |cx| assist.update(cx, |assist, _| assist.forget()));
                }
                let skipped = formatted.skipped > 0;
                view.unformatted = skipped.then(|| view.editor.read(cx).value());
                cx.notify();
            });
        }));
    }

    fn run_all(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        let statements = split::statements(&text, self.tab.syntax());
        self.ask(0..text.len(), script(text, statements), cx);
    }

    /// Ejecuta, salvo que antes haya algo que confirmar. `source` es la parte del texto
    /// que se pidió ejecutar.
    fn ask(&mut self, source: Range<usize>, script: Script, cx: &mut Context<Self>) {
        let snapshot = self.tab.snapshot();
        if !snapshot.phase.is_runnable() {
            return;
        }
        if self.applying {
            return;
        }
        let (open, manual) = (snapshot.in_transaction(), self.tab.is_manual());
        let syntax = self.tab.syntax();
        let mut reasons = Vec::new();
        if self.has_changes(cx) {
            reasons.push("Los cambios de la tabla no están aplicados y se perderán.".to_owned());
        }
        if self.production {
            reasons.extend(warn_production(&script, syntax));
        }
        if commits_silently(script.texts(), open, manual, syntax) {
            let reason = "Cambiar la estructura o empezar otra transacción confirma la que está \
                          abierta: sus cambios ya no se podrán revertir.";
            reasons.push(reason.to_owned());
        }
        if reasons.is_empty() {
            return self.start(source, script, cx);
        }
        self.pending = Some(Pending {
            source,
            script,
            question: reasons.join(" ").into(),
        });
        cx.notify();
    }

    fn start(&mut self, source: Range<usize>, script: Script, cx: &mut Context<Self>) {
        self.pending = None;
        self.plan = None;
        let statements: Vec<_> = script.texts().map(str::to_owned).collect();
        if !statements.is_empty() && self.tab.run_script(&script.text[source], statements) {
            let syntax = self.tab.syntax();
            self.restructured |= script.texts().any(|text| restructures(text, syntax));
            self.awaited = true;
            self.texts = script.texts().map(|text| text.to_owned().into()).collect();
            self.script = script;
            self.shown = 0;
            self.saved = None;
            self.assist.update(cx, |assist, cx| assist.fail(None, cx));
            self.sync(cx);
        }
    }

    fn open_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inspector.is_none() {
            let inspector = cx.new(|cx| Inspector::new(window, cx));
            let closed = cx.subscribe_in(&inspector, window, |view, _, event, window, cx| {
                match event {
                    InspectorEvent::Close => view.inspector = None,
                    InspectorEvent::Edit => view.edit_large(window, cx),
                }
                cx.notify();
            });
            self.inspector = Some((inspector, closed));
        }
        self.inspect(window, cx);
    }

    fn toggle_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.inspector.take() {
            Some(_) => cx.notify(),
            None => self.open_inspector(window, cx),
        }
    }

    /// Lleva al inspector la celda elegida.
    fn inspect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.awaiting = false;
        let Some((inspector, _)) = &self.inspector else {
            return;
        };
        let table = self.table.clone();
        let can_edit = self.can_edit;
        self.awaiting = inspector.update(cx, |inspector, cx| {
            inspector.editable = can_edit;
            // Se copia la referencia al resultado para no retener la tabla.
            let (cell, grid) = {
                let table = table.read(cx);
                (table.selected_cell(), table.delegate().clone())
            };
            let found = cell.and_then(|(row, column)| {
                let shown = grid.column_at(column)?;
                Some((row, column, shown, row_name(&grid, row)))
            });
            let Some((row, index, column, place)) = found else {
                inspector.clear("Elige una celda.", window, cx);
                return false;
            };
            grid.read(row, index, |cell| match cell {
                Some(Read::Loaded(value)) => {
                    inspector.show(column, place, value, window, cx);
                    false
                }
                Some(Read::Pending) => {
                    inspector.clear("Leyendo el valor del disco…", window, cx);
                    true
                }
                None => {
                    inspector.clear("Elige una celda.", window, cx);
                    false
                }
            })
        });
        cx.notify();
    }

    /// Pregunta dónde guardar el resultado que se ve.
    fn export(&mut self, format: FileFormat, cx: &mut Context<Self>) {
        let Some(chosen) = self.snapshot.results.get(self.shown).cloned() else {
            return;
        };
        let home = env::home_dir().unwrap_or_default();
        let name = format!("{}.{}", self.source_name(), format.extension());
        let path = cx.prompt_for_new_path(&home, Some(&name));
        self.failure = None;
        self.choosing = Some(cx.spawn(async move |view, cx| {
            let path = path.await;
            let _ = view.update(cx, |view, cx| {
                view.choosing = None;
                match path {
                    Ok(Ok(Some(path))) => {
                        // Con el diálogo abierto se pudo ejecutar otra cosa.
                        let mut results = view.snapshot.results.iter();
                        let index = results.position(|set| Arc::ptr_eq(set, &chosen));
                        let started = index.is_some_and(|i| view.write(i, format, path, cx));
                        if !started {
                            let note = "No se ha exportado: el resultado ya no está a la vista.";
                            view.failure = Some(note.into());
                        }
                    }
                    Ok(Ok(None)) | Err(_) => {}
                    Ok(Err(error)) => {
                        let note = format!("No se pudo elegir el archivo: {error}");
                        view.failure = Some(note.into());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Nombre para un archivo con el resultado que se ve: el de su tabla, si es una.
    fn source_name(&self) -> String {
        let source = self.snapshot.sources.get(self.shown);
        let text = source.and_then(|statement| self.texts.get(*statement));
        let table = text.and_then(|text| single_table(text, self.tab.syntax()));
        let named = table.map(|table| table.replace(['/', ':'], "_"));
        named.unwrap_or_else(|| "resultado".into())
    }

    fn write(
        &mut self,
        result: usize,
        mut format: FileFormat,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> bool {
        if let (FileFormat::Sql { table }, Some(name)) = (&mut format, path.file_stem()) {
            *table = name.to_string_lossy().into_owned();
        }
        let target = path.clone();
        let open = move || Ok(Box::new(ExportFile::create(&target)?) as Box<dyn Output>);
        let Some(export) = self.tab.export(result, format, open) else {
            return false;
        };
        let mut changes = export.progress();
        let listen = cx.spawn(async move |view, cx| {
            loop {
                let progress = changes.borrow_and_update().clone();
                let ended = progress.end.is_some();
                let shown = view.update(cx, |view, cx| {
                    if let Some(exporting) = &mut view.exporting {
                        exporting.progress = progress;
                        if ended {
                            exporting.export = None;
                        }
                    }
                    cx.notify();
                });
                if ended || shown.is_err() || changes.changed().await.is_err() {
                    break;
                }
            }
        });
        self.exporting = Some(Exporting {
            path,
            progress: Progress::default(),
            arranged: self.table.read(cx).delegate().arranged().is_some(),
            export: Some(export),
            _changes: listen,
        });
        true
    }

    fn show(&mut self, result: usize, cx: &mut Context<Self>) {
        if result != self.shown && self.has_changes(cx) {
            let note = "Aplica o descarta antes los cambios de este resultado.";
            self.failure = Some(note.into());
            return cx.notify();
        }
        self.shown = result;
        self.sync(cx);
    }

    /// Hay una transacción que se revertiría al cerrar.
    pub fn in_transaction(&self) -> bool {
        self.tab.snapshot().in_transaction()
    }

    /// Cierra la transacción. Devuelve `false` si ahora no se puede.
    pub fn end(&mut self, end: End, cx: &mut Context<Self>) -> bool {
        let ended = self.tab.end(end);
        if ended {
            self.pending = None;
            self.script = Script::default();
            self.saved = None;
            self.sync(cx);
        }
        ended
    }

    fn toggle_manual(&mut self, cx: &mut Context<Self>) {
        self.tab.set_manual(!self.tab.is_manual());
        cx.notify();
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.tab.cancel();
        self.sync(cx);
    }

    /// Los cambios que se quedaron hechos aunque otro fallara.
    fn kept(&self) -> Option<String> {
        let kept = self.snapshot.kept as u64;
        (kept > 0).then(|| {
            let many = count(kept, "cambio", "cambios");
            format!("Lo anterior se ha quedado hecho ({many}) y el resto no.")
        })
    }

    fn status(&self) -> String {
        let status = self.phase_status();
        match self.saved {
            Some(saved) => join(saved, &status),
            None => status,
        }
    }

    fn phase_status(&self) -> String {
        let statements = self.script.statements.len();
        let current = self.snapshot.statement;
        let has_rows = self.snapshot.results.get(self.shown).is_some();
        let rows = has_rows.then(|| count(self.rows as u64, "fila", "filas"));
        let received = rows.clone().unwrap_or_default();
        match &self.snapshot.phase {
            Phase::Idle => "Sin ejecutar".into(),
            Phase::Connecting => "Conectando…".into(),
            Phase::Running if statements > 1 => {
                let running = format!("Ejecutando la sentencia {} de {statements}…", current + 1);
                join(&running, &received)
            }
            Phase::Running => join("Ejecutando…", &received),
            Phase::Paused if self.shown + 1 < self.snapshot.results.len() => {
                format!("{received}. El último resultado tiene más.")
            }
            Phase::Paused => format!("{received}, hay más"),
            Phase::Cancelling => "Cancelando…".into(),
            Phase::Ending(End::Commit) => join("Confirmando los cambios…", &received),
            Phase::Ending(End::Rollback) => join("Revirtiendo los cambios…", &received),
            Phase::Finished(Outcome::Ended(End::Commit)) => join("Cambios confirmados.", &received),
            Phase::Finished(Outcome::Ended(End::Rollback)) => {
                join("Cambios revertidos.", &received)
            }
            Phase::Finished(Outcome::Done { duration, .. }) if statements > 1 => {
                let ms = duration.as_millis();
                join(&format!("{statements} sentencias en {ms} ms."), &received)
            }
            Phase::Finished(Outcome::Done { affected, duration }) => {
                let result =
                    rows.or_else(|| affected.map(|n| count(n, "fila afectada", "filas afectadas")));
                let result = result.unwrap_or_else(|| "Hecho".into());
                format!("{result} en {} ms", duration.as_millis())
            }
            Phase::Finished(Outcome::Applied { .. }) => "Cambios guardados.".into(),
            Phase::Finished(Outcome::Conflict { statement }) => {
                let which = match statements {
                    0 | 1 => "La sentencia".to_owned(),
                    _ => format!("La sentencia {}", statement + 1),
                };
                let what = match self.tab.has_documents() {
                    true => "su documento como se leyó: alguien lo cambió",
                    false => "su fila como se leyó: alguien la cambió",
                };
                let done = match self.kept() {
                    Some(kept) => kept,
                    None => "No se ha aplicado ningún cambio.".into(),
                };
                format!(
                    "{done} {which} no encontró {what}, o no tienes permiso. Puedes descartar y \
                     releer."
                )
            }
            Phase::Finished(Outcome::Cancelled) => match self.kept() {
                Some(kept) => format!("Cancelado. {kept}"),
                None => join("Consulta cancelada.", &received),
            },
            Phase::Finished(Outcome::Stopped(reason)) => join(reason, &received),
            Phase::Finished(Outcome::Failed(error)) => {
                let message = match self.script.line(current, error.position) {
                    Some(line) => format!("Línea {line}: {error}"),
                    None => error.to_string(),
                };
                match self.kept() {
                    Some(kept) => format!("{kept} {message}"),
                    None => join(&message, &received),
                }
            }
        }
    }
}

fn describe(exporting: &Exporting) -> String {
    let rows = count(exporting.progress.rows, "fila", "filas");
    let rows = match &exporting.progress.table {
        Some(table) => format!("{rows} para la tabla «{table}»"),
        None => rows,
    };
    let path = exporting.path.display();
    let whole = match exporting.arranged {
        true => " Es el resultado entero, sin el filtro ni el orden.",
        false => "",
    };
    match &exporting.progress.end {
        None => format!("Exportando… {rows}"),
        Some(export::End::Done { missing: None }) => format!("Exportado a {path}: {rows}.{whole}"),
        Some(export::End::Done {
            missing: Some(reason),
        }) => format!("Exportado incompleto a {path}: {rows}. {reason}{whole}"),
        Some(export::End::Failed(reason)) => reason.clone(),
    }
}

/// Lo que el script haría de peligroso, con la línea de cada sentencia.
fn warn_production(script: &Script, syntax: &Syntax) -> Option<String> {
    let found = script.texts().enumerate().filter_map(|(index, text)| {
        let what = match (danger(text, syntax)?, syntax.language) {
            (Danger::UpdatesAll, Language::Sql) => "un UPDATE sin WHERE cambia todas las filas",
            (Danger::DeletesAll, Language::Sql) => "un DELETE sin WHERE borra todas las filas",
            (Danger::Drops, Language::Sql) => "un DROP no se puede deshacer una vez confirmado",
            (Danger::UpdatesAll, Language::MongoDb) => {
                "con el filtro vacío cambia todos los documentos"
            }
            (Danger::DeletesAll, Language::MongoDb) => {
                "con el filtro vacío borra todos los documentos"
            }
            (Danger::Drops, Language::MongoDb) => "lo que se borra así no se puede recuperar",
            (Danger::DeletesAll, Language::Redis) => "borra todas las claves",
            (Danger::UpdatesAll | Danger::Drops, Language::Redis) => {
                "detiene el servidor o cambia de quién copia los datos"
            }
            (Danger::Truncates, _) => "un TRUNCATE vacía la tabla",
            (Danger::Replaces, _) => "sustituye la colección de destino si ya existe",
        };
        Some(match script.line(index, None) {
            Some(line) => format!("línea {line}, {what}"),
            None => what.to_owned(),
        })
    });
    let found: Vec<_> = found.collect();
    let shown = found.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
    let more = match found.len().saturating_sub(3) {
        0 => String::new(),
        more => format!("; y {more} más"),
    };
    (!found.is_empty()).then(|| format!("Es una conexión de producción: {shown}{more}."))
}

/// Lo que trae escrito la primera pestaña de una conexión.
pub fn starter(syntax: &Syntax) -> &'static str {
    match syntax.language {
        Language::Sql => "select 1",
        Language::MongoDb => "show collections",
        Language::Redis => "KEYS *",
    }
}

/// Posición de `new` que tiene delante los mismos caracteres, sin contar espacios.
fn same_place(old: &str, cursor: usize, new: &str) -> usize {
    let visible = |text: &str| text.chars().filter(|c| !c.is_whitespace()).count();
    let before = old.get(..cursor).map_or(0, visible);
    let Some(last) = before.checked_sub(1) else {
        return 0;
    };
    let mut places = new.char_indices().filter(|(_, c)| !c.is_whitespace());
    places
        .nth(last)
        .map_or(new.len(), |(at, c)| at + c.len_utf8())
}

/// Cómo se llama una fila de la tabla al hablar de ella.
fn row_name(grid: &Grid, row: usize) -> String {
    match grid.place(row) {
        Some(place) => format!("fila {}", place + 1),
        None => "fila nueva".into(),
    }
}

fn join(message: &str, rows: &str) -> String {
    format!("{message} {rows}").trim_end().to_owned()
}

fn count(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl QueryView {
    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let phase = &self.snapshot.phase;
        let (runnable, cancellable) = (phase.is_runnable(), phase.is_cancellable());
        let explains = !self.tab.syntax().explain.is_empty();
        let danger = cx.theme().danger;
        let button = |id: &'static str, icon: IconName, name: &'static str| {
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .accessibility_label(name)
        };
        let stop = Icon::new(IconName::CircleStop);
        let stop = match cancellable {
            true => stop.text_color(danger),
            false => stop,
        };
        style::bar(cx)
            .child(
                Button::new("run")
                    .primary()
                    .small()
                    .icon(IconName::Play)
                    .label("Ejecutar")
                    .tooltip_with_action("La sentencia del cursor", &Run, Some(CONTEXT))
                    .disabled(!runnable)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.finish_and(Self::run, window, cx);
                    })),
            )
            .child(
                button("run-all", IconName::ListChecks, "Ejecutar todo")
                    .label("Ejecutar todo")
                    .tooltip_with_action("Todas las sentencias", &RunAll, Some(CONTEXT))
                    .disabled(!runnable)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.finish_and(Self::run_all, window, cx);
                    })),
            )
            .child(
                button("cancel", IconName::CircleStop, "Cancelar")
                    .icon(stop)
                    .tooltip("Cancelar la consulta")
                    .disabled(!cancellable)
                    .on_click(cx.listener(|view, _, _, cx| view.cancel(cx))),
            )
            .child(style::divider(cx))
            .child(
                button("format", IconName::TextAlignStart, "Formatear")
                    .tooltip_with_action("Formatear", &Format, Some(CONTEXT))
                    .on_click(cx.listener(|view, _, window, cx| view.format(window, cx))),
            )
            .children(explains.then(|| {
                let tip = "Explicar: ver el plan sin ejecutar la sentencia";
                button("explain", IconName::Route, "Explicar")
                    .tooltip_with_action(tip, &Explain, Some(CONTEXT))
                    .disabled(!runnable)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.finish_and(Self::explain, window, cx);
                    }))
            }))
            .child(div().flex_1())
            .children(self.render_database(cx))
            .child(self.render_transaction(cx))
    }

    /// En qué base de datos se ejecuta, y las demás a las que se puede pasar.
    fn render_database(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (current, explorer) = self.database.clone()?;
        let view = cx.entity().downgrade();
        let menu = Button::new("database")
            .ghost()
            .small()
            .icon(IconName::Database)
            .label(current.clone())
            .accessibility_label(SharedString::from(format!("Base de datos: {current}")))
            .tooltip("Base de datos en la que se ejecuta")
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, cx| {
                let names = explorer.upgrade().map(|tree| tree.read(cx).databases());
                let mut names = names.unwrap_or_default();
                if !names.iter().any(|name| *name == current) {
                    names.insert(0, current.to_string());
                }
                names.into_iter().fold(menu.scrollable(true), |menu, name| {
                    let (view, same) = (view.clone(), name == current);
                    let item = PopupMenuItem::new(name.clone()).checked(same);
                    menu.item(item.on_click(move |_, _, cx| {
                        if !same {
                            let chosen = EditorEvent::Database(name.clone());
                            let _ = view.update(cx, |_, cx| cx.emit(chosen));
                        }
                    }))
                })
            });
        Some(div().flex_shrink_0().max_w(px(240.)).child(menu))
    }

    /// Modo de la pestaña y, si hay una transacción abierta, cómo cerrarla.
    fn render_transaction(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let manual = self.tab.is_manual();
        let end = |id: &'static str, label: &'static str, end: End| {
            Button::new(id)
                .small()
                .label(label)
                .disabled(!self.snapshot.can_end(end))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.end(end, cx);
                }))
        };
        let open = self.snapshot.in_transaction();
        let buttons = (open || manual).then(|| {
            [
                end("commit", "Confirmar", End::Commit),
                end("rollback", "Revertir", End::Rollback),
            ]
        });
        div()
            .flex()
            .flex_shrink_0()
            .gap_1()
            .children(buttons.into_iter().flatten())
            // En Redis, las órdenes de una transacción no se hacen hasta el final.
            .children((self.tab.syntax().language != Language::Redis).then(|| {
                Button::new("manual")
                    .ghost()
                    .small()
                    .icon(IconName::Lock)
                    .label("Modo manual")
                    .tooltip("Los cambios no se guardan hasta que los confirmes")
                    .selected(manual)
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_manual(cx)))
            }))
    }

    /// Aviso de que lo pedido tiene una consecuencia que quizá no se espera.
    fn render_pending(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let question = self.pending.as_ref()?.question.clone();
        Some(
            style::notice("question", Tone::Warning, question, cx)
                .child(div().flex_1())
                .child(
                    Button::new("run-anyway")
                        .small()
                        .danger()
                        .label("Ejecutar de todos modos")
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(pending) = view.pending.take() {
                                view.start(pending.source, pending.script, cx);
                            }
                        })),
                )
                .child(
                    Button::new("dont-run")
                        .small()
                        .label("No ejecutar")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.pending = None;
                            cx.notify();
                        })),
                ),
        )
    }

    /// Filtro, su alcance y cómo ampliarlo.
    fn render_scope(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.snapshot.results.get(self.shown)?;
        if self.plan.is_some() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let scope = match &self.arranging {
            Some(_) => Some("Mirando las filas…".into()),
            None => self.scope(cx),
        };
        let last = self.shown + 1 == self.snapshot.results.len();
        let more = last && self.snapshot.phase == Phase::Paused && self.reading.is_none();
        Some(
            style::bar(cx)
                .gap_3()
                .text_sm()
                .child(
                    div().w(px(220.)).child(
                        Input::new(&self.filter)
                            .id("filter-rows")
                            .aria_label("Filtrar filas")
                            .prefix(Icon::new(IconName::Search).xsmall().text_color(muted))
                            .small(),
                    ),
                )
                .children(scope.map(SharedString::from).map(|scope| {
                    div()
                        .id("scope")
                        .role(Role::Status)
                        .aria_label(scope.clone())
                        .test_support()
                        .min_w_0()
                        .text_color(muted)
                        .child(scope)
                }))
                .children(more.then(|| {
                    Button::new("read-rest")
                        .ghost()
                        .xsmall()
                        .label("Leer el resto")
                        .on_click(cx.listener(|view, _, _, cx| view.read_rest(cx)))
                }))
                .children(self.render_row_buttons(cx)),
        )
    }

    /// Lo que se ve mientras no hay filas.
    fn render_nothing(&self, cx: &App) -> gpui_kit::AnyElement {
        let (icon, title, hint) = match &self.snapshot.phase {
            Phase::Idle => (
                IconName::Table2,
                "Aquí aparecerán las filas",
                "Ejecuta la consulta en la que está el cursor.",
            ),
            Phase::Finished(Outcome::Failed(_)) => (
                IconName::CircleX,
                "La consulta ha fallado",
                "Debajo se explica por qué.",
            ),
            Phase::Finished(_) => (
                IconName::CircleCheck,
                "No hay filas que enseñar",
                "La sentencia no ha devuelto ningún resultado.",
            ),
            _ => return div().into_any_element(),
        };
        style::empty(icon, title, hint, cx)
    }

    fn render_rows(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        if let Some(review) = self.render_review() {
            return review;
        }
        if let Some(plan) = &self.plan {
            let plan = Editor::new(plan)
                .aria_label("Plan")
                .bordered(false)
                .readonly(true);
            return plan.h_full().into_any_element();
        }
        if self.snapshot.results.is_empty() {
            return self.render_nothing(cx);
        }
        let panes = self.panes.as_ref();
        // Las filas heredan el tamaño de la letra.
        let table = DataTable::new(&self.table)
            .bordered(false)
            .with_size(px(28.));
        let table = div().size_full().text_sm().child(table);
        let inspector = self.inspector.as_ref();
        let inspector = inspector.map(|(inspector, _)| inspector.clone().into_any_element());
        match self.render_large(cx).or(inspector) {
            None => table.into_any_element(),
            Some(inspector) => INSPECTOR
                .remember(h_resizable("inspected"), panes)
                .child(resizable_panel().child(table))
                .child(INSPECTOR.panel(panes).child(inspector))
                .into_any_element(),
        }
    }

    /// Avance o final de la última exportación.
    fn render_export(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let exporting = self.exporting.as_ref();
        let text = exporting.map(describe).map(SharedString::from);
        let text = self.failure.clone().or(text)?;
        let running = exporting.is_some_and(|exporting| exporting.export.is_some());
        let stop = if running { "Cancelar" } else { "Cerrar" };
        Some(
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().title_bar)
                .text_sm()
                .child(
                    div()
                        .id("export")
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .test_support()
                        .min_w_0()
                        .child(text),
                )
                .child(
                    Button::new("close-export")
                        .ghost()
                        .xsmall()
                        .label(stop)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.exporting = None;
                            view.failure = None;
                            cx.notify();
                        })),
                ),
        )
    }

    /// Un botón por resultado, si hay varios.
    fn render_results(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let count = self.snapshot.results.len();
        (count > 1).then(|| {
            div()
                .id("results")
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .h(px(style::BAR_HEIGHT))
                .px_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().title_bar)
                .overflow_x_scroll()
                .children((0..count).map(|index| {
                    Button::new(("result", index))
                        .small()
                        .ghost()
                        .selected(index == self.shown)
                        .label(format!("Resultado {}", index + 1))
                        .on_click(cx.listener(move |view, _, _, cx| view.show(index, cx)))
                }))
        })
    }
}

impl Render for QueryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let phase = &self.snapshot.phase;
        let failed = matches!(phase, Phase::Finished(Outcome::Failed(_)));
        let status = SharedString::from(self.status());
        let panes = self.panes.as_ref();
        let exportable = self.snapshot.results.get(self.shown).is_some();
        let inserts = self.tab.has_inserts();
        let theme = cx.theme();
        let (border, danger, muted) = (theme.border, theme.danger, theme.muted_foreground);
        let status_bar = theme.status_bar;
        let (session, tone) = match self.snapshot.session {
            None => ("Sin conectar", Tone::Quiet),
            Some(SessionState::Ready) => ("Conectada", Tone::Success),
            Some(SessionState::InTransaction) => ("Transacción abierta", Tone::Warning),
            Some(SessionState::FailedTransaction) => {
                ("Transacción fallida: reviértela", Tone::Danger)
            }
            Some(SessionState::Lost) => ("Conexión perdida", Tone::Danger),
        };
        let session_color = match tone {
            Tone::Success => muted,
            tone => tone.color(cx),
        };
        Self::listen(div(), cx)
            .key_context(CONTEXT)
            .on_action(cx.listener(|view, _: &Run, window, cx| {
                view.finish_and(Self::run, window, cx);
            }))
            .on_action(cx.listener(|view, _: &Format, window, cx| view.format(window, cx)))
            .on_action(cx.listener(|view, _: &Explain, window, cx| {
                view.finish_and(Self::explain, window, cx);
            }))
            .on_action(cx.listener(|view, _: &RunAll, window, cx| {
                view.finish_and(Self::run_all, window, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_toolbar(cx))
            .children(self.render_pending(cx))
            .child(
                div().flex_1().min_h_0().child(
                    EDITOR
                        .remember(v_resizable("query"), panes)
                        .child(
                            EDITOR.panel(panes).child(
                                div()
                                    .id("editor")
                                    .test_support()
                                    // El aviso de un error puede tapar los botones.
                                    .on_hover(cx.listener(|view, inside: &bool, _, cx| {
                                        if !inside {
                                            view.editor.update(cx, |editor, cx| {
                                                editor.clear_diagnostic_popover(cx);
                                            });
                                        }
                                    }))
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div().flex_1().min_h_0().child(
                                            Editor::new(&self.editor)
                                                .aria_label("Consulta")
                                                .bordered(false)
                                                .h_full(),
                                        ),
                                    )
                                    .child(self.assist.clone()),
                            ),
                        )
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .children(self.render_results(cx))
                                    .children(self.render_scope(cx))
                                    .child(div().flex_1().min_h_0().child(self.render_rows(cx)))
                                    // Debajo, para que las filas no se muevan al empezar a escribir.
                                    .children(self.render_changes(cx)),
                            ),
                        ),
                ),
            )
            .children(self.unformatted.as_ref().map(|_| {
                let note =
                    "Alguna sentencia se ha dejado como estaba, para no cambiar lo que hace.";
                div()
                    .id("format-note")
                    .role(Role::Status)
                    .aria_label(note)
                    .test_support()
                    .px_2()
                    .text_sm()
                    .text_color(muted)
                    .child(note)
            }))
            .children(self.render_export(cx))
            .children(self.snapshot.notices.iter().take(3).map(|notice| {
                let notice = SharedString::from(notice.clone());
                div().px_2().text_sm().text_color(muted).child(notice)
            }))
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_3()
                    .min_h(px(28.))
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(border)
                    .bg(status_bar)
                    .text_xs()
                    .child(
                        div()
                            .id("status")
                            .role(Role::Status)
                            .test_support()
                            .aria_label(status.clone())
                            .flex_1()
                            .min_w_0()
                            .when(failed, |status| status.text_color(danger))
                            .child(status),
                    )
                    .children(exportable.then(|| {
                        let export = |id: &'static str, label, format: FileFormat| {
                            Button::new(id)
                                .ghost()
                                .xsmall()
                                .icon(IconName::Download)
                                .label(label)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.export(format.clone(), cx);
                                }))
                        };
                        div()
                            .flex()
                            .flex_shrink_0()
                            .child(
                                Button::new("inspect")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::PanelRight)
                                    .label("Inspector")
                                    .tooltip("Ver entera la celda elegida")
                                    .selected(self.inspector.is_some())
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.toggle_inspector(window, cx);
                                    })),
                            )
                            .child(export("export-csv", "Exportar CSV", FileFormat::Csv))
                            .child(export("export-json", "Exportar JSON", FileFormat::Json))
                            .children(inserts.then(|| {
                                let format = FileFormat::Sql {
                                    table: String::new(),
                                };
                                export("export-sql", "Exportar SQL", format)
                            }))
                    }))
                    .child(
                        div()
                            .id("session")
                            .role(Role::Status)
                            .test_support()
                            .aria_label(session)
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_color(session_color)
                            .child(style::dot(tone, cx))
                            .child(session),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_stays_in_its_place() {
        let (old, new) = ("select ñ,b from t", "select\n  ñ,\n  b\nfrom\n  t");
        let after = |text: &str, part: &str| text.find(part).unwrap() + part.len();
        for part in ["ñ", "b", "fro", "t"] {
            let moved = same_place(old, after(old, part), new);
            assert_eq!(moved, after(new, part), "{part}");
        }
        assert_eq!(same_place(old, 0, new), 0);
        assert_eq!(same_place(old, old.len(), new), new.len());
    }
}
