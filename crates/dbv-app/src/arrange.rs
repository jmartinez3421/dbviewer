//! Ordena y filtra las filas ya leídas de un resultado, sin volver a ejecutar nada.

use std::{cmp::Ordering, sync::Arc};

use dbv_core::{
    page::ValueRef,
    results::{Cell, ResultSet, StoreError, Window},
    value::Value,
};
use tokio_util::sync::CancellationToken;

use crate::export::full_text;

/// Filas que se miran de una vez.
const CHUNK: u64 = 500;

/// Memoria para los valores por los que se ordena.
const MAX_KEYS: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Arrangement {
    pub sort: Option<Sort>,
    /// Texto que debe contener alguna columna, sin distinguir mayúsculas.
    pub filter: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub column: usize,
    pub descending: bool,
}

impl Arrangement {
    /// Deja las filas como llegaron.
    pub fn is_empty(&self) -> bool {
        self.sort.is_none() && self.filter.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Arranged {
    /// Posición en el resultado de cada fila que se muestra.
    pub rows: Arc<[u32]>,
    /// Filas que se miraron, desde la primera.
    pub scanned: u64,
}

/// Mira las filas recibidas hasta ahora. Puede leer del disco: se llama desde el grupo
/// de operaciones bloqueantes. Devuelve `None` si se cancela.
pub(crate) fn arrange(
    set: &ResultSet,
    arrangement: &Arrangement,
    cancel: &CancellationToken,
) -> Result<Option<Arranged>, String> {
    let scanned = set.view(0..0).total_rows;
    let too_many = || "Son demasiadas filas para ordenarlas aquí. Usa ORDER BY.".to_owned();
    if scanned > u64::from(u32::MAX) {
        return Err(too_many());
    }
    let needle = arrangement.filter.to_lowercase();
    let columns = set.columns().len();
    let (mut rows, mut keys, mut memory) = (Vec::new(), Vec::new(), 0);
    let mut start = 0;
    while start < scanned {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let end = scanned.min(start + CHUNK);
        let window = load(set, start, end).map_err(|error| error.to_string())?;
        for row in start..end {
            let cell = |column| match window.get(row, column) {
                Some(Cell::Loaded(value)) => value,
                _ => ValueRef::Null,
            };
            let matches = |column| {
                full_text(cell(column)).is_some_and(|text| text.to_lowercase().contains(&needle))
            };
            if !needle.is_empty() && !(0..columns).any(matches) {
                continue;
            }
            if let Some(sort) = arrangement.sort {
                let key = Key::new(cell(sort.column));
                memory += size_of::<Key>() + key.heap();
                if memory > MAX_KEYS {
                    return Err(too_many());
                }
                keys.push(key);
            }
            rows.push(row as u32);
        }
        start = end;
    }
    if let Some(sort) = arrangement.sort {
        let mut order: Vec<usize> = (0..rows.len()).collect();
        // Entre iguales se conserva el orden en que llegaron.
        order.sort_by(|a, b| match sort.descending {
            false => keys[*a].cmp(&keys[*b]),
            true => keys[*b].cmp(&keys[*a]),
        });
        rows = order.into_iter().map(|index| rows[index]).collect();
    }
    Ok(Some(Arranged {
        rows: rows.into(),
        scanned,
    }))
}

/// Filas con todas sus páginas en memoria.
pub(crate) fn load(set: &ResultSet, start: u64, end: u64) -> Result<Window, StoreError> {
    let mut problem = None;
    loop {
        let window = set.view(start..end);
        if window.missing.is_empty() {
            return Ok(window);
        }
        if let Some(problem) = problem {
            return Err(problem);
        }
        // Puede fallar al hacer sitio, con la página ya cargada.
        let mut missing = window.missing.iter();
        problem = missing.find_map(|id| set.load(*id).err());
    }
}

/// Valor por el que se ordena. Los nulos van al final, como en PostgreSQL.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Bool(bool),
    Number(Number),
    /// Sin distinguir mayúsculas; el original desempata.
    Text(String, String),
    Null,
}

impl Key {
    fn new(value: ValueRef<'_>) -> Self {
        let text = |text: &str| Self::Text(text.to_lowercase(), text.to_owned());
        match value {
            ValueRef::Null | ValueRef::Missing | ValueRef::Other(Value::Null) => Self::Null,
            ValueRef::Bool(v) => Self::Bool(v),
            ValueRef::Int(v) => Self::Number(Number::Exact(v.into())),
            ValueRef::UInt(v) => Self::Number(Number::Exact(v.into())),
            ValueRef::Float(v) => Self::Number(Number::Float(v)),
            ValueRef::Decimal(v) => Self::Number(Number::Decimal(v.to_owned())),
            ValueRef::Text(v) => text(v),
            ValueRef::Other(_) => text(&full_text(value).unwrap_or_default()),
        }
    }

    fn heap(&self) -> usize {
        match self {
            Self::Text(folded, text) => folded.len() + text.len(),
            Self::Number(Number::Decimal(text)) => text.len(),
            _ => 0,
        }
    }
}

#[derive(Debug)]
enum Number {
    Exact(i128),
    Float(f64),
    Decimal(String),
}

impl Ord for Number {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Exact(a), Self::Exact(b)) => a.cmp(b),
            (Self::Float(a), Self::Float(b)) => compare_floats(*a, *b),
            (Self::Decimal(a), Self::Decimal(b)) => compare_decimals(a, b),
            // Una columna no mezcla familias, salvo en motores sin esquema.
            (a, b) => compare_floats(a.approximate(), b.approximate()),
        }
    }
}

impl Number {
    fn approximate(&self) -> f64 {
        match self {
            Self::Exact(v) => *v as f64,
            Self::Float(v) => *v,
            Self::Decimal(v) => v.parse().unwrap_or(f64::NAN),
        }
    }
}

impl PartialOrd for Number {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Number {}

/// `NaN` es el mayor y los dos ceros son iguales, como en los motores.
fn compare_floats(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b)
        .unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

/// Compara todos los dígitos, sin pasar por coma flotante.
fn compare_decimals(a: &str, b: &str) -> Ordering {
    let (Some(x), Some(y)) = (Digits::new(a), Digits::new(b)) else {
        let value = |text: &str| text.parse().unwrap_or(f64::NAN);
        return compare_floats(value(a), value(b));
    };
    match (x.negative, y.negative) {
        (false, true) => Ordering::Greater,
        (true, false) => Ordering::Less,
        (false, false) => x.size(&y),
        (true, true) => y.size(&x),
    }
}

struct Digits<'a> {
    negative: bool,
    whole: &'a str,
    fraction: &'a str,
}

impl<'a> Digits<'a> {
    /// `None` si no es un número escrito con todas sus cifras.
    fn new(text: &'a str) -> Option<Self> {
        let (negative, text) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
        let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
        if !digits(whole) || !digits(fraction) || text.is_empty() {
            return None;
        }
        let whole = whole.trim_start_matches('0');
        let fraction = fraction.trim_end_matches('0');
        let zero = whole.is_empty() && fraction.is_empty();
        Some(Self {
            negative: negative && !zero,
            whole,
            fraction,
        })
    }

    fn size(&self, other: &Self) -> Ordering {
        let whole = self.whole.len().cmp(&other.whole.len());
        whole
            .then_with(|| self.whole.cmp(other.whole))
            .then_with(|| self.fraction.cmp(other.fraction))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(mut values: Vec<ValueRef<'_>>) -> Vec<String> {
        values.sort_by_key(|value| Key::new(*value));
        let text = |value: &ValueRef<'_>| full_text(*value).unwrap_or("NULL".into());
        values.iter().map(text).collect()
    }

    #[test]
    fn each_type_has_its_order() {
        use ValueRef::{Decimal, Float, Int, Null, Text};
        assert_eq!(
            sorted(vec![Int(10), Null, Int(-1), Int(9)]),
            ["-1", "9", "10", "NULL"]
        );
        let decimals = [
            "10.5",
            "9.75",
            "-3",
            "-20.1",
            "NaN",
            "0.00",
            "12345678901234567890.2",
            "12345678901234567890.10",
            "9.8",
        ];
        assert_eq!(
            sorted(decimals.map(Decimal).to_vec()),
            [
                "-20.1",
                "-3",
                "0.00",
                "9.75",
                "9.8",
                "10.5",
                "12345678901234567890.10",
                "12345678901234567890.2",
                "NaN"
            ]
        );
        let floats = vec![Float(f64::NAN), Float(2.5), Float(f64::NEG_INFINITY)];
        assert_eq!(sorted(floats), ["-inf", "2.5", "NaN"]);
        assert_eq!(
            sorted(vec![Text("b"), Text("C"), Text("a"), Text("A")]),
            ["A", "a", "b", "C"]
        );
    }
}
