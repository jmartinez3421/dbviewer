//! Cambiar filas desde la tabla: escribir en una celda, añadir, borrar y revisar las
//! sentencias antes de aplicarlas.

use dbv_app::{
    edit::{Editable, RowId, origin},
    tab::separator,
};
use dbv_core::edit::NewValue;
use gpui_kit::{Focusable as _, FontWeight, component::table::TableDelegate as _};

use super::*;

actions!(
    query,
    [
        AcceptEdit,
        CancelEdit,
        EditCell,
        NextCell,
        PreviousCell,
        UndoChange
    ]
);

/// Envuelve el campo que se abre dentro de una celda.
pub const CELL_CONTEXT: &str = "CellEditor";

pub(super) fn keys() -> [KeyBinding; 7] {
    let (cell, undo) = (
        Some("CellEditor > Input"),
        match cfg!(target_os = "macos") {
            true => "cmd-z",
            false => "ctrl-z",
        },
    );
    [
        KeyBinding::new("enter", AcceptEdit, cell),
        KeyBinding::new("escape", CancelEdit, cell),
        KeyBinding::new("tab", NextCell, cell),
        KeyBinding::new("shift-tab", PreviousCell, cell),
        KeyBinding::new("enter", EditCell, Some("Query > DataTable")),
        KeyBinding::new("f2", EditCell, Some("Query > DataTable")),
        KeyBinding::new(undo, UndoChange, Some("Query > DataTable")),
    ]
}

/// Lo que se hará cuando se sepa si las filas se pueden cambiar.
#[derive(Clone, Copy)]
pub(super) enum Then {
    /// Fila y columna de la tabla.
    Edit(usize, usize),
    EditLarge(usize, usize),
    Insert,
    Delete,
    SetNull,
    /// Deja un documento sin ese campo.
    Unset,
}

/// Un valor que no cabe en una celda.
pub(super) struct Large {
    title: SharedString,
    row: RowId,
    column: usize,
    state: Entity<EditorState>,
}

/// El plan que se enseñó, que es el que se aplica.
pub(super) struct Review {
    pub(super) statements: Vec<String>,
    /// Fila de la que sale cada sentencia.
    pub(super) rows: Vec<RowId>,
    shown: Entity<EditorState>,
}

/// Lo que se recupera al releer las filas.
pub(super) struct Reload {
    sort: Option<dbv_app::arrange::Sort>,
    top: usize,
}

impl QueryView {
    fn grid<'a>(&self, cx: &'a App) -> &'a Grid {
        self.table.read(cx).delegate()
    }

    fn change_grid<R>(&self, cx: &mut Context<Self>, change: impl FnOnce(&mut Grid) -> R) -> R {
        self.table.update(cx, |table, cx| {
            let rows = table.delegate().rows_count(cx);
            let changed = change(table.delegate_mut());
            if table.delegate().rows_count(cx) != rows {
                table.refresh(cx);
            }
            cx.notify();
            changed
        })
    }

    /// Hay filas cambiadas que no están en la base de datos.
    pub fn has_changes(&self, cx: &App) -> bool {
        self.grid(cx).pending() > 0 || self.large.is_some()
    }

    /// La sentencia de la que salió el resultado que se ve.
    fn source(&self) -> Option<&SharedString> {
        let statement = *self.snapshot.sources.get(self.shown)?;
        self.texts.get(statement)
    }

    /// Tabla de la que salen las filas, o por qué no se pueden cambiar.
    fn origin(&self) -> Result<Vec<String>, String> {
        let no_result = || "No hay ninguna fila que cambiar.".to_owned();
        let set = self
            .snapshot
            .results
            .get(self.shown)
            .ok_or_else(no_result)?;
        let source = self.source().ok_or_else(no_result)?;
        if self.tab.changer().is_none() {
            return Err("Este motor no admite cambiar filas desde la tabla.".into());
        }
        origin(set.columns(), source, self.tab.syntax())
    }

    /// Si vale la pena ofrecer la edición, antes de preguntar al servidor.
    pub(super) fn is_candidate(&self) -> bool {
        self.plan.is_none() && !self.script.plan && self.origin().is_ok()
    }

    fn refuse(&mut self, reason: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.failure = Some(reason.into());
        cx.notify();
    }

    /// Hace algo sobre las filas. La primera vez averigua si se pueden cambiar.
    pub(super) fn edit(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        // Mientras se aplican ya no se pueden cambiar: se aplicaría otra cosa.
        if self.applying || self.review.is_some() {
            return;
        }
        if self.grid(cx).edits.is_some() {
            if self.accept_edit(window, cx) {
                self.failure = None;
                self.edit_now(then, window, cx);
            }
            return;
        }
        let described = match self.origin() {
            Ok(origin) => self.tab.table(origin),
            Err(reason) => return self.cannot_edit(reason, then, window, cx),
        };
        let (Some(set), Some(source), Some(changer)) = (
            self.snapshot.results.get(self.shown).cloned(),
            self.source().cloned(),
            self.tab.changer(),
        ) else {
            return;
        };
        let syntax = *self.tab.syntax();
        self.describing = Some(cx.spawn_in(window, async move |view, cx| {
            let described = described.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.describing = None;
                let shown = view.snapshot.results.get(view.shown);
                if !shown.is_some_and(|shown| Arc::ptr_eq(shown, &set)) {
                    return cx.notify();
                }
                let editable = described
                    .map_err(|error| error.to_string())
                    .and_then(|table| {
                        Editable::new(set.columns(), &source, &syntax, table, changer)
                    });
                match editable {
                    Ok(editable) => {
                        view.change_grid(cx, |grid| grid.edit(editable));
                        view.edit(then, window, cx);
                    }
                    Err(reason) => view.cannot_edit(reason, then, window, cx),
                }
            });
        }));
        cx.notify();
    }

    fn cannot_edit(
        &mut self,
        reason: String,
        then: Then,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refuse(format!("No se puede editar. {reason}"), cx);
        // El doble clic sigue sirviendo para ver el valor.
        if let Then::Edit(..) = then {
            self.open_inspector(window, cx);
        }
    }

    fn edit_now(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        match then {
            Then::Edit(row, column) => self.open_cell(row, column, false, window, cx),
            Then::EditLarge(row, column) => self.open_cell(row, column, true, window, cx),
            Then::Insert => {
                self.change_grid(cx, Grid::insert_row);
                let last = self.grid(cx).new_rows().saturating_sub(1);
                self.table.update(cx, |table, cx| {
                    table.scroll_to_row(last, cx);
                    table.set_selected_cell(last, 0, cx);
                });
            }
            Then::Delete => {
                let rows = self.selected_rows(cx);
                match rows.is_empty() {
                    true => self.refuse("Elige antes lo que quieres borrar.", cx),
                    false => {
                        let deleted = self.change_grid(cx, |grid| grid.delete_rows(rows));
                        self.report(deleted, cx);
                    }
                }
            }
            Then::SetNull | Then::Unset => match self.table.read(cx).selected_cell() {
                Some((row, column)) => {
                    let value = match then {
                        Then::Unset => NewValue::Default,
                        _ => NewValue::Null,
                    };
                    let set = self.write_cell(row, column, value, cx);
                    self.report(set, cx);
                }
                None => self.refuse("Elige antes una celda.", cx),
            },
        }
        cx.notify();
    }

    fn report(&mut self, done: Result<(), String>, cx: &mut Context<Self>) {
        if let Err(reason) = done {
            self.refuse(reason, cx);
        }
    }

    fn selected_rows(&self, cx: &App) -> Vec<usize> {
        let table = self.table.read(cx);
        let count = table.delegate().rows_count(cx);
        let rows = match table.selected_cells() {
            Some((rows, _)) => rows.collect(),
            None => table.selected_rows(cx),
        };
        rows.into_iter().filter(|row| *row < count).collect()
    }

    fn write_cell(
        &mut self,
        row: usize,
        column: usize,
        value: NewValue,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let row = self.grid(cx).row_id(row).ok_or("Esa fila ya no está.")?;
        self.change_grid(cx, |grid| grid.write(row, column, value))
    }

    /// Abre una celda para escribir en ella. `large` pide el editor grande.
    fn open_cell(
        &mut self,
        row: usize,
        column: usize,
        large: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let grid = self.grid(cx);
        let Some(id) = grid.row_id(row).filter(|_| row < grid.rows_count(cx)) else {
            return;
        };
        let text = match grid.editable_text(id, column) {
            Ok(text) => SharedString::from(text),
            Err(reason) => return self.refuse(reason, cx),
        };
        let name = grid.column_at(column).map(|column| column.name.clone());
        let name = name.unwrap_or_default();
        if !large {
            let initial = text.clone();
            let state = cx.new(|cx| InputState::new(window, cx).default_value(initial));
            // En una sola línea se perderían los saltos.
            if state.read(cx).value() == text {
                state.update(cx, |state, cx| {
                    state.focus(window, cx);
                    state.select_all(window, cx);
                });
                let events =
                    cx.subscribe_in(&state, window, |view, _, event, window, cx| match event {
                        InputEvent::Change => view.touch_cell(cx),
                        InputEvent::Blur => {
                            view.accept_edit(window, cx);
                        }
                        _ => {}
                    });
                let cell = Cell {
                    row: id,
                    column,
                    state,
                    touched: false,
                };
                self._cell = Some(events);
                self.large = None;
                return self.change_grid(cx, |grid| grid.cell = Some(cell));
            }
        }
        let initial = text.clone();
        let state = cx.new(|cx| EditorState::new(window, cx).default_value(initial));
        if state.read(cx).value() != text {
            let reason = "Este valor tiene caracteres que el editor cambiaría: escribe la orden \
                          en el editor de arriba.";
            return self.refuse(reason, cx);
        }
        state.update(cx, |state, cx| state.focus(window, cx));
        self.large = Some(Large {
            title: format!("Editar {name}").into(),
            row: id,
            column,
            state,
        });
        cx.notify();
    }

    fn touch_cell(&mut self, cx: &mut Context<Self>) {
        self.change_grid(cx, |grid| {
            if let Some(cell) = &mut grid.cell {
                cell.touched = true;
            }
        });
    }

    /// Da por bueno lo escrito en la celda abierta. Si no es posible, dice por qué, la
    /// deja abierta y devuelve `false`.
    pub(super) fn accept_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(cell) = self.grid(cx).cell.clone() else {
            return true;
        };
        if cell.touched {
            let value = NewValue::Text(cell.state.read(cx).value().to_string());
            let written = self.change_grid(cx, |grid| grid.write(cell.row, cell.column, value));
            if let Err(reason) = written {
                self.refuse(reason, cx);
                return false;
            }
            self.failure = None;
        }
        self.close_cell(window, cx);
        true
    }

    fn close_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cell = self.change_grid(cx, |grid| grid.cell.take());
        self._cell = None;
        // Si el foco ya está en otro sitio, se queda allí.
        if cell.is_some_and(|cell| cell.state.focus_handle(cx).is_focused(window)) {
            self.table.focus_handle(cx).focus(window, cx);
        }
        self.inspect(window, cx);
        cx.notify();
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.failure = None;
        self.close_cell(window, cx);
    }

    /// Acepta la celda y abre la de al lado.
    fn move_edit(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, column)) = self
            .grid(cx)
            .cell
            .as_ref()
            .map(|cell| (cell.row, cell.column))
        else {
            return;
        };
        if !self.accept_edit(window, cx) {
            return;
        }
        let grid = self.grid(cx);
        let next = match forward {
            true => (column + 1..grid.columns_count(cx)).find(|column| grid.can_write(*column)),
            false => (0..column).rev().find(|column| grid.can_write(*column)),
        };
        if let (Some(next), Some(row)) = (next, grid.find(id)) {
            self.table.update(cx, |table, cx| {
                table.set_selected_cell(row, next, cx);
                table.scroll_to_col(next, cx);
            });
            self.edit(Then::Edit(row, next), window, cx);
        }
    }

    /// Abre la celda elegida.
    fn edit_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((row, column)) = self.table.read(cx).selected_cell() {
            self.edit(Then::Edit(row, column), window, cx);
        }
    }

    pub(super) fn edit_large(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((row, column)) = self.table.read(cx).selected_cell() {
            self.edit(Then::EditLarge(row, column), window, cx);
        }
    }

    fn accept_large(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(large) = &self.large else { return };
        let value = NewValue::Text(large.state.read(cx).value().to_string());
        let (row, column) = (large.row, large.column);
        match self.change_grid(cx, |grid| grid.write(row, column, value)) {
            Ok(()) => {
                (self.large, self.failure) = (None, None);
                self.table.focus_handle(cx).focus(window, cx);
                self.inspect(window, cx);
            }
            Err(reason) => self.refuse(reason, cx),
        }
    }

    fn step_back(&mut self, undo: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.applying || self.review.is_some() || !self.accept_edit(window, cx) {
            return;
        }
        self.large = None;
        self.change_grid(cx, |grid| grid.step(undo));
        self.inspect(window, cx);
    }

    fn discard(&mut self, cx: &mut Context<Self>) {
        (self._cell, self.large, self.review, self.failure) = (None, None, None, None);
        self.change_grid(cx, Grid::discard);
        cx.notify();
    }

    /// Enseña las sentencias que hacen los cambios, sin aplicarlas.
    fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.large.is_some() {
            let reason = "Antes guarda o cancela el valor que estás editando.";
            return self.refuse(reason, cx);
        }
        if !self.accept_edit(window, cx) {
            return;
        }
        let Some(edits) = &self.grid(cx).edits else {
            return;
        };
        let plan = match edits.editable.plan(&edits.changes) {
            Ok(plan) if plan.is_empty() => return,
            Ok(plan) => plan,
            Err(reason) => return self.refuse(reason, cx),
        };
        let (rows, statements): (Vec<_>, Vec<_>) = plan.into_iter().unzip();
        let syntax = *self.tab.syntax();
        let separator = separator(&syntax);
        let text = statements.join(separator) + separator.trim_end();
        self.failure = None;
        self.review = Some(Review {
            statements,
            rows,
            shown: cx.new(|cx| assist::editor(text.into(), syntax, window, cx)),
        });
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let Some(review) = &self.review else { return };
        let mut text = String::new();
        let mut ranges = Vec::new();
        for statement in &review.statements {
            let start = text.len();
            text.push_str(statement);
            ranges.push(start..text.len());
            text.push_str(separator(self.tab.syntax()));
        }
        if !self.tab.apply(review.statements.clone()) {
            return;
        }
        self.applying = true;
        self.pending = None;
        self.script = script(text.into(), ranges);
        self.sync(cx);
    }

    /// Atiende al final de una aplicación.
    pub(super) fn applied(&mut self, cx: &mut Context<Self>) {
        let Phase::Finished(outcome) = &self.snapshot.phase else {
            return;
        };
        if !std::mem::take(&mut self.applying) {
            return;
        }
        let review = self.review.take();
        let kept = self.snapshot.kept;
        if kept > 0
            && let Some(review) = &review
        {
            self.change_grid(cx, |grid| grid.forget(&review.rows[..kept]));
        }
        match outcome {
            Outcome::Applied { .. } => {
                let note = match self.snapshot.in_transaction() {
                    true => "Cambios hechos, pendientes de confirmar.",
                    false => "Cambios guardados.",
                };
                self.reload(cx);
                self.saved = Some(note);
            }
            Outcome::Conflict { statement } => {
                let row = review.and_then(|review| review.rows.get(*statement).copied());
                let row = row.and_then(|row| self.grid(cx).find(row));
                if let Some(row) = row {
                    self.table.update(cx, |table, cx| {
                        table.scroll_to_row(row, cx);
                        table.set_selected_cell(row, 0, cx);
                    });
                }
            }
            _ => {}
        }
    }

    /// Vuelve a leer las filas: los disparadores y los valores por defecto pueden haber
    /// puesto otra cosa. Descarta los cambios pendientes.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source().cloned() else {
            return;
        };
        self.discard(cx);
        let table = self.table.read(cx);
        let reload = Reload {
            sort: table.delegate().sort,
            top: table.visible_range().rows().start,
        };
        self.reloading = Some(reload);
        let whole = 0..source.len();
        self.start(whole.clone(), script(source, vec![whole]), cx);
    }

    /// Deja la tabla como estaba antes de releer, en cuanto hay filas.
    pub(super) fn restore(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.snapshot.phase, Phase::Finished(_) | Phase::Paused) {
            return;
        }
        let Some(reload) = self.reloading.take() else {
            return;
        };
        let top = reload.top.min(self.rows.saturating_sub(1));
        self.table.update(cx, |table, cx| {
            table.delegate_mut().sort = reload.sort;
            table.refresh(cx);
            if top > 0 {
                table.scroll_to_row(top, cx);
            }
        });
        self.rearrange(Duration::ZERO, cx);
    }

    pub(super) fn render_row_buttons(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.can_edit || self.review.is_some() {
            return None;
        }
        let busy = self.applying || self.describing.is_some();
        let button = |id: &'static str, label: &'static str, tip: &'static str, then: Then| {
            let icon = match then {
                Then::Insert => IconName::Plus,
                Then::Delete => IconName::Trash,
                Then::Unset => IconName::X,
                _ => IconName::Ban,
            };
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .label(label)
                .tooltip(tip)
                .disabled(busy)
                .on_click(cx.listener(move |view, _, window, cx| view.edit(then, window, cx)))
        };
        let documents = self.tab.has_documents();
        let (insert, insert_tip, delete, delete_tip, null) = match documents {
            true => (
                "Añadir documento",
                "Un documento nuevo, con los campos en los que escribas",
                "Borrar documento",
                "Borrar los documentos elegidos o recuperarlos si ya lo estaban",
                "Poner null",
            ),
            false => (
                "Añadir fila",
                "Una fila nueva, con los valores por defecto hasta que los cambies",
                "Borrar fila",
                "Borrar las filas elegidas o recuperarlas si ya lo estaban",
                "Poner NULL",
            ),
        };
        Some(
            div()
                .flex()
                .flex_1()
                .flex_shrink_0()
                .justify_end()
                .child(button("insert-row", insert, insert_tip, Then::Insert))
                .child(button("delete-row", delete, delete_tip, Then::Delete))
                .child(button(
                    "set-null",
                    null,
                    "Dejar sin valor la celda elegida",
                    Then::SetNull,
                ))
                .children(documents.then(|| {
                    let tip = "Dejar el documento sin el campo de la celda elegida";
                    button("unset-field", "Quitar campo", tip, Then::Unset)
                })),
        )
    }

    /// Cuántos cambios hay y qué se puede hacer con ellos.
    pub(super) fn render_changes(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let edits = self.grid(cx).edits.as_ref()?;
        let (pending, undo, redo) = (
            self.grid(cx).pending(),
            edits.changes.can_undo(),
            edits.changes.can_redo(),
        );
        if pending == 0 && !undo && !redo {
            return None;
        }
        let (reviewing, documents) = (self.review.is_some(), self.tab.has_documents());
        let text = match (pending, reviewing) {
            (0, _) => "Sin cambios pendientes".to_owned(),
            (_, true) => {
                let many = match documents {
                    true => count(pending as u64, "orden", "órdenes"),
                    false => count(pending as u64, "sentencia", "sentencias"),
                };
                let together = match (pending, self.snapshot.is_atomic()) {
                    (1, _) => "",
                    (_, true) => " Se aplican todas o ninguna.",
                    (_, false) => {
                        " Se aplican de una en una: si alguna falla, las anteriores se quedan."
                    }
                };
                let production = match self.production {
                    true => " Es una conexión de producción.",
                    false => "",
                };
                format!("{many}.{together}{production}")
            }
            (_, false) if documents => count(
                pending as u64,
                "documento con cambios",
                "documentos con cambios",
            ),
            (_, false) => count(pending as u64, "fila con cambios", "filas con cambios"),
        };
        let text = SharedString::from(text);
        let free = !self.applying && self.snapshot.phase.is_runnable();
        let conflict = self.snapshot.kept > 0
            || matches!(
                self.snapshot.phase,
                Phase::Finished(Outcome::Conflict { .. })
            );
        let small =
            |id: &'static str, label: &'static str| Button::new(id).ghost().xsmall().label(label);
        let buttons = match reviewing {
            true => vec![
                Button::new("apply-changes")
                    .primary()
                    .xsmall()
                    .label("Aplicar")
                    .disabled(!free)
                    .on_click(cx.listener(|view, _, _, cx| view.apply(cx))),
                small("back-to-rows", "Volver a la tabla")
                    .disabled(self.applying)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.review = None;
                        cx.notify();
                    })),
            ],
            false => vec![
                Button::new("review-changes")
                    .primary()
                    .xsmall()
                    .label("Revisar cambios")
                    .disabled(!free || pending == 0)
                    .on_click(cx.listener(|view, _, window, cx| view.review(window, cx))),
                small("undo-change", "Deshacer")
                    .disabled(!undo)
                    .on_click(cx.listener(|view, _, window, cx| view.step_back(true, window, cx))),
                small("redo-change", "Rehacer")
                    .disabled(!redo)
                    .on_click(cx.listener(|view, _, window, cx| view.step_back(false, window, cx))),
                small("discard-changes", "Descartar")
                    .disabled(pending == 0)
                    .on_click(cx.listener(|view, _, _, cx| view.discard(cx))),
            ],
        };
        Some(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().title_bar)
                .text_sm()
                .child(
                    div()
                        .id("changes")
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .test_support()
                        .child(text),
                )
                .children(buttons)
                .children(conflict.then(|| {
                    small("reload-rows", "Descartar y releer")
                        .disabled(!free)
                        .on_click(cx.listener(|view, _, _, cx| view.reload(cx)))
                })),
        )
    }

    /// Lo que sustituye a la tabla mientras se revisa.
    pub(super) fn render_review(&self) -> Option<gpui_kit::AnyElement> {
        let review = self.review.as_ref()?;
        let shown = Editor::new(&review.shown).aria_label("Órdenes de los cambios");
        Some(
            shown
                .bordered(false)
                .readonly(true)
                .h_full()
                .into_any_element(),
        )
    }

    pub(super) fn render_large(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let large = self.large.as_ref()?;
        let panel = div()
            .size_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(cx.theme().border)
            .child(
                style::bar(cx)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(large.title.clone()),
                    )
                    .child(
                        Button::new("accept-large")
                            .primary()
                            .xsmall()
                            .label("Usar este valor")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.accept_large(window, cx);
                            })),
                    )
                    .child(
                        Button::new("cancel-large")
                            .ghost()
                            .xsmall()
                            .label("Cancelar")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.large = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div().id("large").test_support().flex_1().min_h_0().child(
                    Editor::new(&large.state)
                        .aria_label("Valor nuevo")
                        .bordered(false)
                        .h_full(),
                ),
            );
        Some(panel.into_any_element())
    }

    pub(super) fn listen(element: gpui_kit::Div, cx: &mut Context<Self>) -> gpui_kit::Div {
        element
            .on_action(cx.listener(|view, _: &AcceptEdit, window, cx| {
                view.accept_edit(window, cx);
            }))
            .on_action(cx.listener(|view, _: &CancelEdit, window, cx| view.cancel_edit(window, cx)))
            .on_action(cx.listener(|view, _: &NextCell, window, cx| {
                view.move_edit(true, window, cx);
            }))
            .on_action(cx.listener(|view, _: &PreviousCell, window, cx| {
                view.move_edit(false, window, cx);
            }))
            .on_action(cx.listener(|view, _: &EditCell, window, cx| view.edit_selected(window, cx)))
            .on_action(cx.listener(|view, _: &UndoChange, window, cx| {
                view.step_back(true, window, cx);
            }))
    }
}
