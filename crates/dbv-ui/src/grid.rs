//! Tabla de resultados: pide al almacén solo las filas que dibuja.

use std::{ops::Range, rc::Rc, sync::Arc};

use dbv_app::{
    arrange::{Arranged, Sort},
    edit::{Changes, Editable, Original, RowId},
    export::full_text,
    tab::{Snapshot, Tab},
};
use dbv_core::{
    edit::NewValue,
    page::ValueRef,
    results::{Cell, ResultSet},
    value::LogicalType,
};
use gpui_kit::{
    App, Context, Div, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Stateful, Styled as _, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        input::{Input, InputState},
        table::{Column, ColumnSort, TableDelegate, TableState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::query::CELL_CONTEXT;

type Listener = Rc<dyn Fn(&mut Window, &mut App)>;

/// Valor más largo que se puede editar.
const MAX_EDIT: usize = 1024 * 1024;

/// Cambios sobre las filas del resultado, que aún no están en la base de datos.
#[derive(Clone)]
pub struct Edits {
    pub editable: Editable,
    pub changes: Changes,
}

/// Celda en la que se está escribiendo.
#[derive(Clone)]
pub struct CellInput {
    pub row: RowId,
    pub column: usize,
    pub state: Entity<InputState>,
    /// Se ha escrito algo.
    pub touched: bool,
}

#[derive(Clone)]
pub struct Grid {
    tab: Rc<Tab>,
    /// Posición del resultado que se muestra.
    index: usize,
    result: Option<Arc<ResultSet>>,
    /// Filas recibidas.
    received: usize,
    pub sort: Option<Sort>,
    /// Filas que se muestran, si no son todas en su orden.
    arranged: Option<Arranged>,
    /// Se pidió otro orden desde la cabecera.
    on_sort: Listener,
    /// `None` hasta que se sabe que las filas se pueden cambiar.
    pub edits: Option<Edits>,
    /// Filas añadidas. Se ven las primeras.
    new: Vec<RowId>,
    pub cell: Option<CellInput>,
}

impl Grid {
    pub fn new(tab: Rc<Tab>, on_sort: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self {
            tab,
            index: 0,
            result: None,
            received: 0,
            sort: None,
            arranged: None,
            on_sort: Rc::new(on_sort),
            edits: None,
            new: Vec::new(),
            cell: None,
        }
    }

    pub fn received(&self) -> usize {
        self.received
    }

    pub fn arranged(&self) -> Option<&Arranged> {
        self.arranged.as_ref()
    }

    pub fn arrange(&mut self, arranged: Option<Arranged>) {
        self.arranged = arranged;
    }

    /// Posición en el resultado de una fila de la tabla. `None` si es una fila nueva.
    pub fn place(&self, row: usize) -> Option<usize> {
        let row = row.checked_sub(self.new.len())?;
        match &self.arranged {
            Some(arranged) => arranged.rows.get(row).map(|row| *row as usize),
            None => Some(row),
        }
    }

    pub fn new_rows(&self) -> usize {
        self.new.len()
    }

    pub fn row_id(&self, row: usize) -> Option<RowId> {
        match self.new.get(row) {
            Some(new) => Some(*new),
            None => self.place(row).map(|place| RowId::Read(place as u64)),
        }
    }

    /// Fila de la tabla en la que se ve, si no la esconde el filtro.
    pub fn find(&self, row: RowId) -> Option<usize> {
        let RowId::Read(place) = row else {
            return self.new.iter().position(|new| *new == row);
        };
        let row = match &self.arranged {
            Some(arranged) => arranged
                .rows
                .iter()
                .position(|row| u64::from(*row) == place)?,
            None => place as usize,
        };
        Some(row + self.new.len())
    }

    pub fn edit(&mut self, editable: Editable) {
        self.edits = Some(Edits {
            editable,
            changes: Changes::default(),
        });
    }

    /// Filas con cambios, contando la celda en la que se está escribiendo.
    pub fn pending(&self) -> usize {
        let Some(edits) = &self.edits else { return 0 };
        let open = self.cell.as_ref().filter(|cell| cell.touched);
        let open = open.is_some_and(|cell| !edits.changes.contains(cell.row));
        edits.changes.len() + usize::from(open)
    }

    fn change(&mut self, change: impl FnOnce(&mut Changes)) {
        if let Some(edits) = &mut self.edits {
            change(&mut edits.changes);
            self.new = edits.changes.inserted().collect();
        }
    }

    pub fn insert_row(&mut self) {
        self.change(|changes| {
            changes.insert();
        });
    }

    pub fn step(&mut self, undo: bool) {
        self.change(if undo { Changes::undo } else { Changes::redo });
    }

    /// Quita los cambios que ya están guardados.
    pub fn forget(&mut self, rows: &[RowId]) {
        self.change(|changes| changes.forget(rows));
    }

    pub fn discard(&mut self) {
        self.cell = None;
        self.change(|changes| *changes = Changes::default());
    }

    /// Valores leídos de una fila. Falla si aún están en disco.
    fn original(&self, row: RowId) -> Result<Option<Arc<Original>>, String> {
        let (RowId::Read(row), Some(edits), Some(set)) = (row, &self.edits, &self.result) else {
            return Ok(None);
        };
        let window = set.view(row..row + 1);
        let original = edits
            .editable
            .original(|column| match window.get(row, column)? {
                Cell::Loaded(value) => Some(value.into()),
                Cell::Pending => None,
            });
        let missing = || "La fila aún se está leyendo del disco. Vuelve a intentarlo.".to_owned();
        original.map(Some).ok_or_else(missing)
    }

    pub fn delete_rows(&mut self, rows: Vec<usize>) -> Result<(), String> {
        let ids = rows.into_iter().filter_map(|row| self.row_id(row));
        let rows = ids.map(|id| Ok((id, self.original(id)?)));
        let rows = rows.collect::<Result<_, String>>()?;
        self.change(|changes| changes.delete(rows));
        Ok(())
    }

    pub fn can_write(&self, column: usize) -> bool {
        let edits = self.edits.as_ref();
        let column = edits.and_then(|edits| edits.editable.column(column));
        column.is_some_and(|(_, column)| column.writable)
    }

    /// Apunta el valor nuevo de una celda.
    pub fn write(&mut self, row: RowId, column: usize, value: NewValue) -> Result<(), String> {
        let edits = self.edits.as_ref().ok_or("No se puede editar.")?;
        let (place, _) = edits.editable.column(column).ok_or(CALCULATED)?;
        if edits.changes.is_deleted(row) {
            return Err(DELETED.into());
        }
        let original = self.original(row)?;
        edits.editable.check(place, &value, original.as_deref())?;
        self.change(|changes| changes.set(row, place, value, original));
        Ok(())
    }

    /// Valor nuevo de una celda, si lo tiene.
    fn written(&self, row: RowId, column: usize) -> Option<&NewValue> {
        let edits = self.edits.as_ref()?;
        let (place, _) = edits.editable.column(column)?;
        edits.changes.get(row, place)
    }

    /// Texto con el que se empieza a editar una celda, o por qué no se puede.
    pub fn editable_text(&self, row: RowId, column: usize) -> Result<String, String> {
        let edits = self.edits.as_ref().ok_or("No se puede editar.")?;
        let (_, found) = edits.editable.column(column).ok_or(CALCULATED)?;
        if !found.writable {
            return Err(format!("El valor de «{}» lo pone el servidor.", found.name));
        }
        if edits.changes.is_deleted(row) {
            return Err(DELETED.into());
        }
        if matches!(row, RowId::Read(_)) && edits.editable.is_fixed(found) {
            return Err(format!(
                "El {} de un documento no se puede cambiar.",
                found.name
            ));
        }
        let text = match (self.written(row, column), row) {
            (Some(NewValue::Text(text)), _) => text.clone(),
            (Some(_), _) | (None, RowId::New(_)) => String::new(),
            (None, RowId::Read(row)) => {
                let window = self.result.as_ref().map(|set| set.view(row..row + 1));
                match window.as_ref().and_then(|window| window.get(row, column)) {
                    Some(Cell::Loaded(value)) => {
                        edits.editable.text(&value.into()).unwrap_or_default()
                    }
                    _ => return Err("El valor aún se está leyendo del disco.".into()),
                }
            }
        };
        match text.len() > MAX_EDIT {
            true => {
                Err("Es demasiado largo para editarlo aquí: escribe la orden en el editor.".into())
            }
            false => Ok(text),
        }
    }

    pub fn show(&self, visible: &Range<usize>) {
        // Las filas nuevas no hay que leerlas.
        let new = self.new.len();
        let visible = &(visible.start.saturating_sub(new)..visible.end.saturating_sub(new));
        match &self.arranged {
            Some(arranged) => {
                let end = visible.end.min(arranged.rows.len());
                let rows = &arranged.rows[visible.start.min(end)..end];
                self.tab.show_scattered(self.index, rows.into());
            }
            None => self.tab.show(self.index, rows(visible)),
        }
    }

    /// Algo de lo visible está en disco.
    fn is_missing(&self, set: &ResultSet, visible: &Range<usize>) -> bool {
        if self.arranged.is_none() && self.new.is_empty() {
            return !set.view(rows(visible)).missing.is_empty();
        }
        let mut places = visible.clone().filter_map(|row| self.place(row));
        places.any(|row| !set.view(rows(&(row..row + 1))).missing.is_empty())
    }

    /// Adopta el resultado `index`. Devuelve `true` si es otro distinto.
    pub fn sync(&mut self, snapshot: &Snapshot, index: usize, visible: Range<usize>) -> bool {
        let result = snapshot.results.get(index);
        self.index = index;
        let same = match (&self.result, result) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        self.result = result.cloned();
        if !same {
            self.sort = None;
            self.arranged = None;
            self.edits = None;
            self.new.clear();
            self.cell = None;
        }
        self.received = 0;
        if let Some(result) = self.result.clone() {
            self.received = result.view(0..0).total_rows as usize;
            // Lo visible puede haber pasado a disco mientras llegaban más filas.
            if same && self.is_missing(&result, &visible) {
                self.show(&visible);
            }
        }
        !same
    }

    /// Lee una celda, con su valor nuevo si lo tiene. `None` si no existe.
    pub fn read<R>(&self, row: usize, column: usize, read: impl FnOnce(Option<Cell>) -> R) -> R {
        match self.row_id(row).and_then(|row| self.written(row, column)) {
            Some(NewValue::Text(text)) => return read(Some(Cell::Loaded(ValueRef::Text(text)))),
            Some(NewValue::Null) => return read(Some(Cell::Loaded(ValueRef::Null))),
            Some(NewValue::Default) => return read(None),
            None => {}
        }
        let Some(row) = self.place(row).map(|row| row as u64) else {
            return read(None);
        };
        let window = self.result.as_ref().map(|set| set.view(row..row + 1));
        read(window.as_ref().and_then(|window| window.get(row, column)))
    }

    pub fn column_at(&self, index: usize) -> Option<&dbv_core::value::Column> {
        self.result.as_ref()?.columns().get(index)
    }

    /// Texto de una celda y si es un valor real, no un nulo ni una espera.
    fn text(&self, row: usize, column: usize) -> (SharedString, bool) {
        self.read(row, column, |cell| match cell {
            Some(Cell::Loaded(value)) => match crate::preview::preview(value) {
                Some(text) => (text.into(), true),
                None => ("NULL".into(), false),
            },
            Some(Cell::Pending) => ("…".into(), false),
            // En un documento, el campo no está.
            None if row < self.new.len() && !self.tab.has_documents() => {
                ("por defecto".into(), false)
            }
            None => (SharedString::default(), false),
        })
    }
}

const CALCULATED: &str = "Esta columna no sale directamente de la tabla.";
const DELETED: &str = "La fila está marcada para borrar.";

fn rows(range: &Range<usize>) -> Range<u64> {
    range.start as u64..range.end as u64
}

impl TableDelegate for Grid {
    fn columns_count(&self, _: &App) -> usize {
        self.result.as_ref().map_or(0, |set| set.columns().len())
    }

    fn rows_count(&self, _: &App) -> usize {
        let arranged = self.arranged.as_ref();
        self.new.len() + arranged.map_or(self.received, |arranged| arranged.rows.len())
    }

    fn column(&self, index: usize, _: &App) -> Column {
        let column = self
            .result
            .as_ref()
            .and_then(|set| set.columns().get(index));
        let name = column.map_or_else(String::new, |column| column.name.clone());
        // Los nombres se pueden repetir; la posición, no.
        let sort = match self.sort {
            Some(sort) if sort.column == index && sort.descending => ColumnSort::Descending,
            Some(sort) if sort.column == index => ColumnSort::Ascending,
            _ => ColumnSort::Default,
        };
        let shown = Column::new(index.to_string(), name)
            .width(px(160.))
            // Cada celda pone su margen, para que su color la llene entera.
            .p_0()
            .sort(sort);
        match column.map(|column| column.logical_type) {
            Some(LogicalType::Integer | LogicalType::Decimal | LogicalType::Float) => {
                shown.text_right()
            }
            _ => shown,
        }
    }

    fn render_th(
        &mut self,
        index: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .px_2()
            .font_weight(FontWeight::MEDIUM)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.column(index, cx).name),
            )
    }

    fn render_tr(
        &mut self,
        row: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let theme = cx.theme();
        let edits = self.edits.as_ref();
        let deleted = edits
            .zip(self.row_id(row))
            .is_some_and(|(edits, row)| edits.changes.is_deleted(row));
        div()
            .id(("row", row))
            .when(row < self.new.len(), |row| {
                row.bg(theme.success.opacity(0.15))
            })
            .when(deleted, |row| {
                row.bg(theme.danger.opacity(0.15)).line_through()
            })
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let id = self.row_id(row);
        let open = self.cell.as_ref();
        let open = open.filter(|cell| cell.column == column && Some(cell.row) == id);
        if let Some(cell) = open {
            let input = Input::new(&cell.state).id("cell").aria_label("Valor nuevo");
            return div()
                .key_context(CELL_CONTEXT)
                .size_full()
                .child(input.small().appearance(false));
        }
        let (text, real) = self.text(row, column);
        let written = id.is_some_and(|row| self.written(row, column).is_some());
        let theme = cx.theme();
        div()
            .size_full()
            .px_2()
            .py_1()
            .truncate()
            .when(written, |cell| cell.bg(theme.warning.opacity(0.3)))
            .when(!real, |cell| {
                cell.italic()
                    .text_color(theme.muted_foreground.opacity(0.8))
            })
            .child(text)
    }

    /// Lo que se copia: el valor entero, no lo que cabe en la celda.
    fn cell_text(&self, row: usize, column: usize, _: &App) -> String {
        self.read(row, column, |cell| match cell {
            Some(Cell::Loaded(value)) => full_text(value).unwrap_or_default(),
            Some(Cell::Pending) => "…".into(),
            None => String::new(),
        })
    }

    fn cell_label(&self, row: usize, column: usize, _: &App) -> Option<SharedString> {
        Some(self.text(row, column).0)
    }

    fn visible_rows_changed(
        &mut self,
        visible: Range<usize>,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) {
        self.show(&visible);
    }

    fn perform_sort(
        &mut self,
        column: usize,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        self.sort = match sort {
            ColumnSort::Default => None,
            sort => Some(Sort {
                column,
                descending: sort == ColumnSort::Descending,
            }),
        };
        // La tabla se está cambiando: hay que esperar a que termine.
        let on_sort = self.on_sort.clone();
        window.defer(cx, move |window, cx| on_sort(window, cx));
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
    }
}
