//! Editor, botones, tabla de resultados y estado de una pestaña.

use std::rc::Rc;

use dbv_app::tab::{Outcome, Phase, Snapshot, Tab};
use dbv_core::connector::SessionState;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Task, Window, actions,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _,
        button::{Button, ButtonVariants as _},
        input::{Editor, EditorState},
        resizable::{resizable_panel, v_resizable},
        table::{DataTable, TableState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::grid::Grid;

actions!(query, [Run]);

const CONTEXT: &str = "Query";

/// Atajo para ejecutar.
pub const RUN_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-enter"
} else {
    "ctrl-enter"
};

/// Registra los atajos. Se llama una vez, después de `gpui_kit::init`.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(RUN_KEYS, Run, Some(CONTEXT)),
        // El editor también usa este atajo cuando tiene el foco.
        KeyBinding::new(RUN_KEYS, Run, Some("Query > Input")),
    ]);
}

pub struct QueryView {
    tab: Rc<Tab>,
    snapshot: Snapshot,
    /// Filas que muestra la tabla. El resultado puede haber recibido ya más.
    rows: usize,
    editor: Entity<EditorState>,
    table: Entity<TableState<Grid>>,
    _changes: Task<()>,
}

impl QueryView {
    pub fn new(tab: Tab, text: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tab = Rc::new(tab);
        let text = SharedString::from(text.to_owned());
        let editor = cx.new(|cx| EditorState::new(window, cx).default_value(text));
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
            rows: 0,
            tab,
            editor,
            table,
            _changes: listen,
        }
    }

    pub fn tab(&self) -> &Tab {
        &self.tab
    }

    pub fn table(&self) -> &Entity<TableState<Grid>> {
        &self.table
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        self.snapshot = self.tab.snapshot();
        self.rows = self.table.update(cx, |table, cx| {
            let visible = table.visible_range().rows().clone();
            if table.delegate_mut().sync(&self.snapshot, visible) {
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

    pub fn run(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        if !text.trim().is_empty() && self.tab.run(&text) {
            self.sync(cx);
        }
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
        let has_rows = !self.snapshot.results.is_empty();
        let rows = has_rows.then(|| count(self.rows as u64, "fila", "filas"));
        let received = rows.clone().unwrap_or_default();
        match &self.snapshot.phase {
            Phase::Idle => "Sin ejecutar".into(),
            Phase::Connecting => "Conectando…".into(),
            Phase::Running => join("Ejecutando…", &received),
            Phase::Paused => format!("{received}, hay más"),
            Phase::Cancelling => "Cancelando…".into(),
            Phase::Finished(Outcome::Done { affected, duration }) => {
                let result =
                    rows.or_else(|| affected.map(|n| count(n, "fila afectada", "filas afectadas")));
                let result = result.unwrap_or_else(|| "Hecho".into());
                format!("{result} en {} ms", duration.as_millis())
            }
            Phase::Finished(Outcome::Cancelled) => join("Consulta cancelada.", &received),
            Phase::Finished(Outcome::Stopped(reason)) => join(reason, &received),
            Phase::Finished(Outcome::Failed(error)) => join(&error.to_string(), &received),
        }
    }
}

fn join(message: &str, rows: &str) -> String {
    format!("{message} {rows}").trim_end().to_owned()
}

fn count(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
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
                                                Button::new("cancel")
                                                    .label("Cancelar")
                                                    .disabled(!cancellable)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.cancel(cx)
                                                    })),
                                            ),
                                    )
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
