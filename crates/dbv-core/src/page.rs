//! Páginas de resultados inmutables, guardadas por columnas.

use std::{
    mem,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{connector::Demand, value::Value};

/// Bloque inmutable de filas consecutivas de un conjunto de resultados.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Page {
    first_row: u64,
    rows: usize,
    columns: Vec<PageColumn>,
}

/// Vista prestada de una celda. Leerla no reserva memoria.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ValueRef<'a> {
    Null,
    Missing,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Decimal(&'a str),
    Text(&'a str),
    /// Cualquier otro tipo, guardado como `Value`.
    Other(&'a Value),
}

impl Page {
    /// Posición de la primera fila dentro del conjunto de resultados, desde 0.
    pub fn first_row(&self) -> u64 {
        self.first_row
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn columns(&self) -> usize {
        self.columns.len()
    }

    /// Celda en `row` (relativa a la página) y `column`, o `None` si no existe.
    pub fn get(&self, row: usize, column: usize) -> Option<ValueRef<'_>> {
        let column = self.columns.get(column)?;
        (row < self.rows).then(|| column.get(row))
    }

    /// Memoria aproximada que ocupan los datos.
    pub fn byte_size(&self) -> usize {
        self.columns.iter().map(PageColumn::byte_size).sum()
    }
}

/// Acumula filas hasta formar una [`Page`].
#[derive(Debug)]
pub struct PageBuilder {
    first_row: u64,
    rows: usize,
    columns: Vec<PageColumn>,
}

impl PageBuilder {
    pub fn new(first_row: u64, columns: usize) -> Self {
        Self {
            first_row,
            rows: 0,
            columns: vec![PageColumn::default(); columns],
        }
    }

    /// Añade una fila.
    ///
    /// # Panics
    ///
    /// Si el número de valores no coincide con el de columnas: es un error del conector.
    pub fn push_row(&mut self, row: impl IntoIterator<Item = Value>) {
        let mut values = row.into_iter();
        for column in &mut self.columns {
            column.push(values.next().expect("faltan valores en la fila"));
        }
        assert!(values.next().is_none(), "sobran valores en la fila");
        self.rows += 1;
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn is_empty(&self) -> bool {
        self.rows == 0
    }

    pub fn byte_size(&self) -> usize {
        self.columns.iter().map(PageColumn::byte_size).sum()
    }

    pub fn finish(self) -> Page {
        Page {
            first_row: self.first_row,
            rows: self.rows,
            columns: self.columns,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct PageColumn {
    nulls: Bitmap,
    /// Filas nulas que en realidad no tienen este campo, en orden.
    missing: Vec<u32>,
    data: ColumnData,
}

/// Una columna empieza vacía, adopta el tipo de su primer valor no nulo y pasa a
/// `Mixed` si llega otro distinto, algo normal en bases de datos de documentos.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
enum ColumnData {
    #[default]
    Empty,
    Bool(Vec<bool>),
    Int(Vec<i64>),
    UInt(Vec<u64>),
    Float(Vec<f64>),
    Decimal(Strings),
    Text(Strings),
    Mixed(Vec<Value>),
}

impl PageColumn {
    fn len(&self) -> usize {
        self.nulls.len
    }

    fn get(&self, row: usize) -> ValueRef<'_> {
        if self.nulls.get(row) {
            let missing = self.missing.binary_search(&(row as u32)).is_ok();
            return if missing {
                ValueRef::Missing
            } else {
                ValueRef::Null
            };
        }
        match &self.data {
            ColumnData::Empty => ValueRef::Null,
            ColumnData::Bool(v) => ValueRef::Bool(v[row]),
            ColumnData::Int(v) => ValueRef::Int(v[row]),
            ColumnData::UInt(v) => ValueRef::UInt(v[row]),
            ColumnData::Float(v) => ValueRef::Float(v[row]),
            ColumnData::Decimal(v) => ValueRef::Decimal(v.get(row)),
            ColumnData::Text(v) => ValueRef::Text(v.get(row)),
            ColumnData::Mixed(v) => borrow(&v[row]),
        }
    }

    fn push(&mut self, value: Value) {
        let is_null = matches!(value, Value::Null | Value::Missing);
        if value == Value::Missing {
            self.missing.push(self.len() as u32);
        }
        if !is_null {
            self.adopt_type(&value);
        }
        match (&mut self.data, value) {
            (ColumnData::Empty, _) => {}
            (ColumnData::Bool(v), Value::Bool(x)) => v.push(x),
            (ColumnData::Bool(v), _) => v.push(false),
            (ColumnData::Int(v), Value::Int(x)) => v.push(x),
            (ColumnData::Int(v), _) => v.push(0),
            (ColumnData::UInt(v), Value::UInt(x)) => v.push(x),
            (ColumnData::UInt(v), _) => v.push(0),
            (ColumnData::Float(v), Value::Float(x)) => v.push(x),
            (ColumnData::Float(v), _) => v.push(0.0),
            (ColumnData::Decimal(v), Value::Decimal(x)) => v.push(&x),
            (ColumnData::Text(v), Value::Text(x)) => v.push(&x),
            (ColumnData::Decimal(v) | ColumnData::Text(v), _) => v.push(""),
            (ColumnData::Mixed(v), x) => v.push(x),
        }
        self.nulls.push(is_null);
    }

    fn adopt_type(&mut self, value: &Value) {
        let n = self.len();
        let fits = matches!(
            (&self.data, value),
            (ColumnData::Bool(_), Value::Bool(_))
                | (ColumnData::Int(_), Value::Int(_))
                | (ColumnData::UInt(_), Value::UInt(_))
                | (ColumnData::Float(_), Value::Float(_))
                | (ColumnData::Decimal(_), Value::Decimal(_))
                | (ColumnData::Text(_), Value::Text(_))
                | (ColumnData::Mixed(_), _)
        );
        if fits {
            return;
        }
        self.data = match (&self.data, value) {
            (ColumnData::Empty, Value::Bool(_)) => ColumnData::Bool(vec![false; n]),
            (ColumnData::Empty, Value::Int(_)) => ColumnData::Int(vec![0; n]),
            (ColumnData::Empty, Value::UInt(_)) => ColumnData::UInt(vec![0; n]),
            (ColumnData::Empty, Value::Float(_)) => ColumnData::Float(vec![0.0; n]),
            (ColumnData::Empty, Value::Decimal(_)) => ColumnData::Decimal(Strings::blanks(n)),
            (ColumnData::Empty, Value::Text(_)) => ColumnData::Text(Strings::blanks(n)),
            _ => ColumnData::Mixed((0..n).map(|row| to_owned(self.get(row))).collect()),
        };
    }

    fn byte_size(&self) -> usize {
        let data = match &self.data {
            ColumnData::Empty => 0,
            ColumnData::Bool(v) => v.len(),
            ColumnData::Int(v) => size_of_val(v.as_slice()),
            ColumnData::UInt(v) => size_of_val(v.as_slice()),
            ColumnData::Float(v) => size_of_val(v.as_slice()),
            ColumnData::Decimal(v) | ColumnData::Text(v) => {
                v.text.len() + size_of_val(v.ends.as_slice())
            }
            ColumnData::Mixed(v) => v.iter().map(Value::byte_size).sum(),
        };
        data + size_of_val(self.nulls.words.as_slice()) + size_of_val(self.missing.as_slice())
    }
}

fn borrow(value: &Value) -> ValueRef<'_> {
    match value {
        Value::Null => ValueRef::Null,
        Value::Missing => ValueRef::Missing,
        Value::Bool(x) => ValueRef::Bool(*x),
        Value::Int(x) => ValueRef::Int(*x),
        Value::UInt(x) => ValueRef::UInt(*x),
        Value::Float(x) => ValueRef::Float(*x),
        Value::Decimal(x) => ValueRef::Decimal(x),
        Value::Text(x) => ValueRef::Text(x),
        other => ValueRef::Other(other),
    }
}

fn to_owned(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Missing => Value::Missing,
        ValueRef::Bool(x) => Value::Bool(x),
        ValueRef::Int(x) => Value::Int(x),
        ValueRef::UInt(x) => Value::UInt(x),
        ValueRef::Float(x) => Value::Float(x),
        ValueRef::Decimal(x) => Value::Decimal(x.into()),
        ValueRef::Text(x) => Value::Text(x.into()),
        ValueRef::Other(x) => x.clone(),
    }
}

impl From<ValueRef<'_>> for Value {
    fn from(value: ValueRef<'_>) -> Self {
        to_owned(value)
    }
}

impl<'a> From<&'a Value> for ValueRef<'a> {
    fn from(value: &'a Value) -> Self {
        borrow(value)
    }
}

/// Textos contiguos en un solo bloque, con el final de cada uno.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Strings {
    text: String,
    ends: Vec<usize>,
}

impl Strings {
    fn blanks(n: usize) -> Self {
        Self {
            text: String::new(),
            ends: vec![0; n],
        }
    }

    fn push(&mut self, value: &str) {
        self.text.push_str(value);
        self.ends.push(self.text.len());
    }

    fn get(&self, row: usize) -> &str {
        let start = row.checked_sub(1).map_or(0, |previous| self.ends[previous]);
        &self.text[start..self.ends[row]]
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Bitmap {
    words: Vec<u64>,
    len: usize,
}

impl Bitmap {
    fn push(&mut self, bit: bool) {
        if self.len.is_multiple_of(64) {
            self.words.push(0);
        }
        self.words[self.len / 64] |= u64::from(bit) << (self.len % 64);
        self.len += 1;
    }

    fn get(&self, index: usize) -> bool {
        self.words[index / 64] >> (index % 64) & 1 == 1
    }
}

/// Reparte en páginas las filas que entrega un motor, según lo que se pida.
#[derive(Debug)]
pub struct Pager {
    page: PageBuilder,
    columns: usize,
    bytes: usize,
    rows: u64,
    started: Instant,
}

impl Pager {
    /// Tiempo que una página incompleta espera a la fila siguiente.
    const PATIENCE: Duration = Duration::from_millis(50);

    pub fn new(columns: usize) -> Self {
        Self {
            page: PageBuilder::new(0, columns),
            columns,
            bytes: 0,
            rows: 0,
            started: Instant::now(),
        }
    }

    /// Filas recibidas, también las que aún no están en ninguna página entregada.
    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// Añade una fila y devuelve las páginas que hayan quedado completas.
    pub fn push(&mut self, row: Vec<Value>, demand: Demand) -> impl Iterator<Item = Page> + use<> {
        let bytes: usize = row.iter().map(Value::byte_size).sum();
        let before = if self.bytes + bytes > demand.max_bytes {
            self.flush()
        } else {
            None
        };
        if self.page.is_empty() {
            self.started = Instant::now();
        }
        self.page.push_row(row);
        self.bytes += bytes;
        self.rows += 1;
        let after = if self.page.rows() >= demand.max_rows {
            self.flush()
        } else {
            None
        };
        before.into_iter().chain(after)
    }

    /// Entrega la página incompleta, si tiene alguna fila.
    pub fn flush(&mut self) -> Option<Page> {
        if self.page.is_empty() {
            return None;
        }
        self.bytes = 0;
        let next = PageBuilder::new(self.rows, self.columns);
        Some(mem::replace(&mut self.page, next).finish())
    }

    /// Momento en que conviene entregar la página aunque esté incompleta.
    pub fn due(&self) -> Option<Instant> {
        (!self.page.is_empty()).then(|| self.started + Self::PATIENCE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(rows: Vec<Vec<Value>>) -> Page {
        let mut builder = PageBuilder::new(10, rows[0].len());
        for row in rows {
            builder.push_row(row);
        }
        builder.finish()
    }

    /// Lo que entra en una página sale igual, sea cual sea el tipo.
    #[track_caller]
    fn round_trips(values: Vec<Value>) {
        let page = page(values.iter().map(|v| vec![v.clone()]).collect());
        let read: Vec<Value> = (0..page.rows())
            .map(|row| page.get(row, 0).unwrap().into())
            .collect();
        assert_eq!(read, values);
    }

    #[test]
    fn typed_columns_round_trip_with_nulls() {
        round_trips(vec![
            Value::Null,
            Value::Int(i64::MIN),
            Value::Null,
            Value::Int(7),
        ]);
        round_trips(vec![Value::UInt(u64::MAX), Value::Null]);
        round_trips(vec![Value::Null, Value::Bool(true), Value::Bool(false)]);
        round_trips(vec![Value::Float(0.1), Value::Null]);
        round_trips(vec![
            Value::Null,
            Value::Text("ñ日本".into()),
            Value::Text(String::new()),
            Value::Null,
            Value::Text("fin".into()),
        ]);
        round_trips(vec![Value::Null, Value::Null]);
    }

    #[test]
    fn decimals_keep_every_digit() {
        round_trips(vec![
            Value::Decimal("12345678901234567890.123456789012345678901234567890".into()),
            Value::Decimal("0.10".into()),
        ]);
    }

    #[test]
    fn heterogeneous_columns_round_trip() {
        round_trips(vec![
            Value::Null,
            Value::Int(1),
            Value::Text("uno".into()),
            Value::Null,
            Value::Document(vec![("a".into(), Value::List(vec![Value::Int(1)]))]),
        ]);
    }

    #[test]
    fn nulls_work_past_one_bitmap_word() {
        let values: Vec<_> = (0..200)
            .map(|i| {
                if i % 3 == 0 {
                    Value::Null
                } else {
                    Value::Int(i)
                }
            })
            .collect();
        round_trips(values);
    }

    #[test]
    fn out_of_range_cells_are_none() {
        let page = page(vec![vec![Value::Int(1)]]);
        assert_eq!(page.first_row(), 10);
        assert_eq!(page.get(1, 0), None);
        assert_eq!(page.get(0, 1), None);
    }

    #[test]
    #[should_panic(expected = "sobran valores")]
    fn extra_values_are_rejected() {
        PageBuilder::new(0, 1).push_row([Value::Null, Value::Null]);
    }

    #[test]
    fn integers_are_stored_compactly() {
        let page = page((0..640).map(|i| vec![Value::Int(i)]).collect());
        assert_eq!(page.byte_size(), 640 * 8 + 80);
    }

    #[test]
    fn the_pager_respects_both_limits() {
        let pages = |max_rows, max_bytes| {
            let demand = Demand {
                max_rows,
                max_bytes,
            };
            let mut pager = Pager::new(1);
            let mut pages = Vec::new();
            for n in 0..5 {
                pages.extend(pager.push(vec![Value::Int(n)], demand));
            }
            pages.extend(pager.flush());
            assert_eq!((pager.rows(), pager.due()), (5, None));
            let pages = pages.iter().map(|page| (page.first_row(), page.rows()));
            pages.collect::<Vec<_>>()
        };
        let row = Value::Int(0).byte_size();
        assert_eq!(pages(2, usize::MAX), [(0, 2), (2, 2), (4, 1)]);
        assert_eq!(pages(100, 3 * row), [(0, 3), (3, 2)]);
        // Una fila mayor que el límite ocupa su propia página.
        assert_eq!(pages(100, 1), [(0, 1), (1, 1), (2, 1), (3, 1), (4, 1)]);
    }

    #[test]
    fn an_incomplete_page_becomes_due() {
        let mut pager = Pager::new(1);
        assert_eq!(pager.due(), None);
        assert!(
            pager
                .push(vec![Value::Null], Demand::default())
                .next()
                .is_none()
        );
        assert!(pager.due().is_some());
    }
}
