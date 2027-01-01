//! Editor, botones, tabla de resultados y estado de una pestaña.

use std::{ops::Range, rc::Rc};

use dbv_app::tab::{Outcome, Phase, Snapshot, Tab};
use dbv_core::connector::SessionState;
use dbv_sql::split;
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    KeyBinding, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, actions,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Editor, EditorState, InputEvent},
        resizable::{resizable_panel, v_resizable},
        table::{DataTable, TableState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::grid::Grid;

actions!(query, [Run, RunAll]);

const CONTEXT: &str = "Query";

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

/// Registra los atajos. Se llama una vez, después de `gpui_kit::init`.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(RUN_KEYS, Run, Some(CONTEXT)),
        // El editor también usa este atajo cuando tiene el foco.
        KeyBinding::new(RUN_KEYS, Run, Some("Query > Input")),
        KeyBinding::new(RUN_ALL_KEYS, RunAll, Some(CONTEXT)),
        KeyBinding::new(RUN_ALL_KEYS, RunAll, Some("Query > Input")),
    ]);
}

/// Texto ejecutado, para situar un error aunque el editor ya haya cambiado.
#[derive(Default)]
struct Script {
    text: SharedString,
    statements: Vec<Range<usize>>,
}

impl Script {
    /// Línea de una posición dentro de una sentencia. En un texto de una sola línea
    /// no aporta nada.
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

/// Cambios en el editor.
pub enum EditorEvent {
    Edited,
    /// Dejó de tener el foco.
    Blurred,
}

impl EventEmitter<EditorEvent> for QueryView {}

pub struct QueryView {
    tab: Rc<Tab>,
    snapshot: Snapshot,
    script: Script,
    /// Posición del resultado que se muestra.
    shown: usize,
    /// Filas que muestra la tabla. El resultado puede haber recibido ya más.
    rows: usize,
    editor: Entity<EditorState>,
    table: Entity<TableState<Grid>>,
    _changes: Task<()>,
    _edits: Subscription,
}

impl QueryView {
    pub fn new(tab: Tab, text: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tab = Rc::new(tab);
        let text = SharedString::from(text.to_owned());
        let editor = cx.new(|cx| EditorState::new(window, cx).default_value(text));
        let edits = cx.subscribe(&editor, |_, _, event, cx| match event {
            InputEvent::Change => cx.emit(EditorEvent::Edited),
            InputEvent::Blur => cx.emit(EditorEvent::Blurred),
            _ => {}
        });
        let table = cx.new(|cx| TableState::new(Grid::new(tab.clone()), window, cx));
        let mut changes = tab.changes();
        let listen = cx.spawn(async move |view, cx| {
            while changes.changed().await.is_ok() {
                // Varios cambios seguidos se atienden juntos.
                changes.borrow_and_update();
                if view.update(cx, Self::sync).is_err() {
                    break;
                }
            }
        });
        Self {
            snapshot: tab.snapshot(),
            script: Script::default(),
            shown: 0,
            rows: 0,
            tab,
            editor,
            table,
            _changes: listen,
            _edits: edits,
        }
    }

    pub fn tab(&self) -> &Tab {
        &self.tab
    }

    /// Lo que hay escrito.
    pub fn text(&self, cx: &App) -> SharedString {
        self.editor.read(cx).value()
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
                table.clear_selection(cx);
                table.refresh(cx);
                if !self.snapshot.results.is_empty() {
                    table.scroll_to_row(0, cx);
                }
            }
            cx.notify();
            table.delegate().rows()
        });
        cx.notify();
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
        self.start(source, Script { text, statements }, cx);
    }

    fn run_all(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        let statements = split::statements(&text, self.tab.syntax());
        self.start(0..text.len(), Script { text, statements }, cx);
    }

    /// `source` es la parte del texto que se pidió ejecutar.
    fn start(&mut self, source: Range<usize>, script: Script, cx: &mut Context<Self>) {
        let statements = script.statements.iter();
        let statements: Vec<_> = statements
            .map(|range| script.text[range.clone()].to_owned())
            .collect();
        if !statements.is_empty() && self.tab.run_script(&script.text[source], statements) {
            self.script = script;
            self.shown = 0;
            self.sync(cx);
        }
    }

    fn show(&mut self, result: usize, cx: &mut Context<Self>) {
        self.shown = result;
        self.sync(cx);
    }

    /// Hay una transacción que se revertiría al cerrar.
    pub fn in_transaction(&self) -> bool {
        matches!(
            self.tab.snapshot().session,
            Some(SessionState::InTransaction | SessionState::FailedTransaction)
        )
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.tab.cancel();
        self.sync(cx);
    }

    fn status(&self) -> String {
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
            Phase::Finished(Outcome::Cancelled) => join("Consulta cancelada.", &received),
            Phase::Finished(Outcome::Stopped(reason)) => join(reason, &received),
            Phase::Finished(Outcome::Failed(error)) => {
                let message = match self.script.line(current, error.position) {
                    Some(line) => format!("Línea {line}: {error}"),
                    None => error.to_string(),
                };
                join(&message, &received)
            }
        }
    }
}

fn join(message: &str, rows: &str) -> String {
    format!("{message} {rows}").trim_end().to_owned()
}

fn count(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl QueryView {
    /// Un botón por resultado, si hay varios.
    fn render_results(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let count = self.snapshot.results.len();
        (count > 1).then(|| {
            div()
                .id("results")
                .flex()
                .flex_shrink_0()
                .gap_1()
                .px_2()
                .pb_2()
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
        let (runnable, cancellable) = (phase.is_runnable(), phase.is_cancellable());
        let status = SharedString::from(self.status());
        let theme = cx.theme();
        let (border, danger, muted) = (theme.border, theme.danger, theme.muted_foreground);
        div()
            .key_context(CONTEXT)
            .on_action(cx.listener(|view, _: &Run, _, cx| view.run(cx)))
            .on_action(cx.listener(|view, _: &RunAll, _, cx| view.run_all(cx)))
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("query")
                        .child(
                            resizable_panel()
                                .size(px(160.))
                                .size_range(px(60.)..px(2000.))
                                .child(div().id("editor").test_support().size_full().child(
                                    Editor::new(&self.editor).aria_label("Consulta").h_full(),
                                )),
                        )
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .flex()
                                            .gap_2()
                                            .p_2()
                                            .child(
                                                Button::new("run")
                                                    .primary()
                                                    .label("Ejecutar")
                                                    .disabled(!runnable)
                                                    .on_click(
                                                        cx.listener(|view, _, _, cx| view.run(cx)),
                                                    ),
                                            )
                                            .child(
                                                Button::new("run-all")
                                                    .label("Ejecutar todo")
                                                    .disabled(!runnable)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.run_all(cx)
                                                    })),
                                            )
                                            .child(
                                                Button::new("cancel")
                                                    .label("Cancelar")
                                                    .disabled(!cancellable)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.cancel(cx)
                                                    })),
                                            ),
                                    )
                                    .children(self.render_results(cx))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_h_0()
                                            .child(DataTable::new(&self.table).bordered(false)),
                                    ),
                            ),
                        ),
                ),
            )
            .children(self.snapshot.notices.iter().take(3).map(|notice| {
                let notice = SharedString::from(notice.clone());
                div().px_2().text_sm().text_color(muted).child(notice)
            }))
            .child(
                div()
                    .id("status")
                    .role(Role::Status)
                    .test_support()
                    .aria_label(status.clone())
                    .p_2()
                    .border_t_1()
                    .border_color(border)
                    .text_sm()
                    .when(failed, |status| status.text_color(danger))
                    .child(status),
            )
    }
}
