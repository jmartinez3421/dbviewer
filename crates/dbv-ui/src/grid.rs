//! Tabla de resultados: pide al almacén solo las filas que dibuja.

use std::{ops::Range, rc::Rc, sync::Arc};

use dbv_app::{
    arrange::{Arranged, Sort},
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
        table::{Column, ColumnSort, TableDelegate, TableState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

type Listener = Rc<dyn Fn(&mut Window, &mut App)>;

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

    /// Posición en el resultado de una fila de la tabla.
    pub fn place(&self, row: usize) -> Option<usize> {
        match &self.arranged {
            Some(arranged) => arranged.rows.get(row).map(|row| *row as usize),
            None => Some(row),
        }
    }

    pub fn show(&self, visible: &Range<usize>) {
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
        if self.arranged.is_none() {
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

    /// Lee una celda. `None` si no existe.
    pub fn read<R>(&self, row: usize, column: usize, read: impl FnOnce(Option<Cell>) -> R) -> R {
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
        let arranged = self.arranged.as_ref();
        arranged.map_or(self.received, |arranged| arranged.rows.len())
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
            .sort(sort);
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
