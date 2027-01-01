//! Tabla de resultados: pide al almacén solo las filas que dibuja.

use std::{ops::Range, rc::Rc, sync::Arc};

use dbv_app::{
    export::full_text,
    tab::{Snapshot, Tab},
};
use dbv_core::{
    results::{Cell, ResultSet},
    value::LogicalType,
};
use gpui_kit::{
    App, Context, IntoElement, ParentElement as _, SharedString, Styled as _, Window,
    component::{
        ActiveTheme as _,
        table::{Column, TableDelegate, TableState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

#[derive(Clone)]
pub struct Grid {
    tab: Rc<Tab>,
    /// Posición del resultado que se muestra.
    index: usize,
    result: Option<Arc<ResultSet>>,
    rows: usize,
}

impl Grid {
    pub fn new(tab: Rc<Tab>) -> Self {
        Self {
            tab,
            index: 0,
            result: None,
            rows: 0,
        }
    }

    pub fn rows(&self) -> usize {
        self.rows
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
        self.rows = 0;
        if let Some(result) = &self.result {
            let window = result.view(rows(&visible));
            self.rows = window.total_rows as usize;
            // Lo visible puede haber pasado a disco mientras llegaban más filas.
            if same && !window.missing.is_empty() {
                self.tab.show(self.index, rows(&visible));
            }
        }
        !same
    }

    /// Lee una celda. `None` si no existe.
    pub fn read<R>(&self, row: usize, column: usize, read: impl FnOnce(Option<Cell>) -> R) -> R {
        let row = row as u64;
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
            None => (SharedString::default(), false),
        })
    }
}

fn rows(range: &Range<usize>) -> Range<u64> {
    range.start as u64..range.end as u64
}

impl TableDelegate for Grid {
    fn columns_count(&self, _: &App) -> usize {
        self.result.as_ref().map_or(0, |set| set.columns().len())
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows
    }

    fn column(&self, index: usize, _: &App) -> Column {
        let column = self
            .result
            .as_ref()
            .and_then(|set| set.columns().get(index));
        let name = column.map_or_else(String::new, |column| column.name.clone());
        // Los nombres se pueden repetir; la posición, no.
        let shown = Column::new(index.to_string(), name).width(px(160.));
        match column.map(|column| column.logical_type) {
            Some(LogicalType::Integer | LogicalType::Decimal | LogicalType::Float) => {
                shown.text_right()
            }
            _ => shown,
        }
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let (text, real) = self.text(row, column);
        div()
            .truncate()
            .when(!real, |cell| cell.text_color(cx.theme().muted_foreground))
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
        self.tab.show(self.index, rows(&visible));
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
    }
}
