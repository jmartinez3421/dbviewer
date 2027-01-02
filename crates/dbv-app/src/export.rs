//! Escribe un resultado en un archivo mientras se sigue trabajando.

use std::{
    collections::HashSet,
    io::{self, BufWriter, Write},
    mem,
    sync::Arc,
};

use dbv_core::{
    connector::BoxFuture,
    edit::{ChangeSql, Documents, Insert, Table, written},
    export::Output,
    page::ValueRef,
    results::{Cell, ResultSet, Status, Window},
    value::{Column, Value},
};
use serde_json::Value as Json;
use tokio::{runtime::Handle, sync::watch};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::{arrange::load, tab::Snapshot};

/// Filas que se escriben de una vez.
const CHUNK: u64 = 500;

/// Filas y bytes que caben en cada `insert`. Los servidores limitan el tamaño de una
/// sentencia.
pub(crate) const INSERT_ROWS: usize = 500;
pub(crate) const INSERT_BYTES: usize = 512 * 1024;

const REPLACED: &str = "Se ejecutó otra cosa antes de leerlo entero.";
const SHORTENED: &str = "Algún valor era demasiado largo y está recortado.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Format {
    /// Separado por comas, con cabecera y en UTF-8. Un nulo queda vacío; un texto
    /// vacío, entre comillas.
    Csv,
    /// Una lista con un objeto por fila. Los documentos llevan los tipos que JSON no tiene
    /// como los escribe su motor.
    Json,
    /// Sentencias `insert` para la tabla de la que salieron las filas. Si no salieron de
    /// una sola, para una que se llame `table`.
    Sql { table: String },
}

impl Format {
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
            Self::Sql { .. } => "sql",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    pub rows: u64,
    /// Tabla a la que irían las filas, si son sentencias.
    pub table: Option<String>,
    pub end: Option<End>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// El archivo está listo. Si no tiene todo el resultado, dice por qué.
    Done { missing: Option<String> },
    /// No hay archivo.
    Failed(String),
}

/// Exportación en curso. Al descartarla se abandona y no deja archivo.
pub struct Export {
    progress: watch::Receiver<Progress>,
    _cancel: DropGuard,
}

impl Export {
    /// `release` se suelta al terminar: mantiene la lectura del resultado completo.
    pub(crate) fn start<T: Send + 'static>(
        runtime: &Handle,
        set: Arc<ResultSet>,
        changes: watch::Receiver<Snapshot>,
        layout: BoxFuture<'static, Result<Layout, String>>,
        open: impl FnOnce() -> io::Result<Box<dyn Output>> + Send + 'static,
        release: T,
    ) -> Self {
        let (sender, progress) = watch::channel(Progress::default());
        let cancel = CancellationToken::new();
        let job = Job {
            runtime: runtime.clone(),
            set,
            changes,
            cancel: cancel.clone(),
            progress: sender,
        };
        runtime.spawn_blocking(move || {
            let Some(layout) = job.prepare(layout) else {
                return;
            };
            let written = layout
                .map_err(io::Error::other)
                .and_then(|layout| job.write(open()?, layout));
            let end = match written {
                Ok(Some(missing)) => End::Done { missing },
                Ok(None) => return,
                Err(error) => End::Failed(format!("No se pudo exportar: {error}")),
            };
            drop(release);
            job.progress
                .send_modify(|progress| progress.end = Some(end));
        });
        Self {
            progress,
            _cancel: cancel.drop_guard(),
        }
    }

    pub fn progress(&self) -> watch::Receiver<Progress> {
        self.progress.clone()
    }
}

struct Job {
    runtime: Handle,
    set: Arc<ResultSet>,
    changes: watch::Receiver<Snapshot>,
    cancel: CancellationToken,
    progress: watch::Sender<Progress>,
}

impl Job {
    /// `None` si se abandonó.
    fn prepare(
        &self,
        layout: BoxFuture<'static, Result<Layout, String>>,
    ) -> Option<Result<Layout, String>> {
        let layout = self.runtime.block_on(async {
            tokio::select! {
                layout = layout => Some(layout),
                () = self.cancel.cancelled() => None,
            }
        })?;
        if let Ok(Layout::Sql(rows)) = &layout {
            let table = Some(rows.table.clone());
            self.progress.send_modify(|progress| progress.table = table);
        }
        Some(layout)
    }

    /// Devuelve lo que falta en el archivo, o `None` si se abandonó.
    fn write(&self, output: Box<dyn Output>, layout: Layout) -> io::Result<Option<Option<String>>> {
        let columns = self.set.columns().len();
        let mut writer = Writer::new(BufWriter::new(output), layout, columns);
        writer.start()?;
        let mut changes = self.changes.clone();
        let mut written = 0;
        let missing = loop {
            if self.cancel.is_cancelled() {
                return Ok(None);
            }
            // Antes de mirar, para no perder un cambio que llegue mientras tanto.
            let snapshot = changes.borrow_and_update();
            let current = snapshot
                .results
                .iter()
                .any(|set| Arc::ptr_eq(set, &self.set));
            drop(snapshot);
            let window = load(&self.set, written, written + CHUNK).map_err(io::Error::other)?;
            if !window.rows().is_empty() {
                for row in window.rows() {
                    writer.row(row, &window)?;
                }
                written = window.rows().end;
                self.progress
                    .send_modify(|progress| progress.rows = written);
                continue;
            }
            match window.status {
                Status::Complete => break None,
                Status::Partial(reason) => break Some(reason),
                Status::Failed(error) => break Some(error.to_string()),
                Status::Receiving | Status::Paused if !current => break Some(REPLACED.into()),
                Status::Receiving | Status::Paused => {}
            }
            let changed = self.runtime.block_on(async {
                tokio::select! {
                    changed = changes.changed() => changed.is_ok(),
                    () = self.cancel.cancelled() => false,
                }
            });
            if !changed {
                return Ok(None);
            }
        };
        let missing = missing.or_else(|| writer.shortened.then(|| SHORTENED.into()));
        writer.end()?;
        let output = writer
            .out
            .into_inner()
            .map_err(|error| error.into_error())?;
        output.finish()?;
        Ok(Some(missing))
    }
}

/// Cómo se escribe cada fila, con los nombres ya como van en el archivo.
pub(crate) enum Layout {
    Csv(Vec<String>),
    Json(Vec<String>),
    /// También JSON, pero cada valor dice su tipo si JSON no lo tiene.
    Documents(Vec<String>, &'static dyn Documents),
    Sql(Inserts),
}

impl Layout {
    pub(crate) fn csv(columns: &[Column]) -> Self {
        Self::Csv(names(columns).map(quoted).collect())
    }

    pub(crate) fn json(columns: &[Column], documents: Option<&'static dyn Documents>) -> Self {
        if let Some(documents) = documents {
            return Self::Documents(unique(names(columns)), documents);
        }
        Self::Json(unique(names(columns)).into_iter().map(text).collect())
    }
}

fn names(columns: &[Column]) -> impl Iterator<Item = &str> {
    columns.iter().map(|column| column.name.as_str())
}

pub(crate) struct Inserts {
    sql: &'static dyn ChangeSql,
    insert: Insert,
    table: String,
    /// Columnas del resultado que se escriben.
    places: Vec<usize>,
    /// Filas y bytes de la sentencia que se está escribiendo.
    rows: usize,
    bytes: usize,
}

impl Inserts {
    /// Sin `table`, los nombres son los del resultado. `namespace` es donde se buscan las
    /// tablas que se escriben sin decir de qué esquema son.
    pub(crate) fn new(
        sql: &'static dyn ChangeSql,
        columns: &[Column],
        table: Option<&Table>,
        fallback: &str,
        namespace: &[String],
    ) -> Result<Self, String> {
        let mut overriding = false;
        let mut used = HashSet::new();
        let mut chosen = Vec::new();
        for (place, column) in columns.iter().enumerate() {
            let source = table
                .zip(column.origin.as_ref())
                .and_then(|(table, origin)| {
                    let mut all = table.columns.iter();
                    all.find(|column| column.id == origin.column)
                });
            match source {
                // Repetida, o la calcula el servidor.
                Some(source) if !source.loadable() || !used.insert(&source.id) => {}
                Some(source) => {
                    overriding |= source.numbered;
                    chosen.push((place, source.name.as_str()));
                }
                None => chosen.push((place, column.name.as_str())),
            }
        }
        if chosen.is_empty() {
            return Err("el servidor calcula todas las columnas".into());
        }
        let fallback = [fallback.to_owned()];
        let path = table.map_or(&fallback[..], |table| &table.path);
        // Así las filas se pueden llevar a otra base de datos.
        let path = match path {
            // En SQL Server también lleva la base de datos.
            [_, inside @ ..] if inside.len() == 2 => inside,
            _ => path,
        };
        let path = match path.strip_prefix(namespace) {
            Some(rest) if !rest.is_empty() => rest,
            _ => path,
        };
        let names = unique(chosen.iter().map(|(_, name)| *name));
        let names = names.iter().map(String::as_str);
        Ok(Self {
            sql,
            insert: Insert::new(sql, path, names, overriding),
            table: path.join("."),
            places: chosen.iter().map(|(place, _)| *place).collect(),
            rows: 0,
            bytes: 0,
        })
    }

    /// Lo que va delante de una fila.
    fn open(&mut self, row: &str) -> &str {
        self.rows += 1;
        self.bytes += row.len();
        match self.rows {
            1 => self.insert.head(),
            _ => ",\n",
        }
    }

    /// Lo que va detrás de una fila, o de la última.
    fn close(&mut self, last: bool) -> String {
        let full = self.rows >= INSERT_ROWS || self.bytes >= INSERT_BYTES;
        if self.rows == 0 || !(full || last) {
            return String::new();
        }
        (self.rows, self.bytes) = (0, 0);
        format!("{};\n", self.insert.tail())
    }
}

struct Writer<W> {
    out: W,
    layout: Layout,
    columns: usize,
    first: bool,
    /// Algún valor llegó recortado del conector.
    shortened: bool,
}

impl<W: Write> Writer<W> {
    fn new(out: W, layout: Layout, columns: usize) -> Self {
        Self {
            out,
            layout,
            columns,
            first: true,
            shortened: false,
        }
    }

    fn start(&mut self) -> io::Result<()> {
        match &self.layout {
            Layout::Csv(names) => write!(self.out, "{}\r\n", names.join(",")),
            Layout::Json(_) | Layout::Documents(..) => self.out.write_all(b"["),
            Layout::Sql(_) => Ok(()),
        }
    }

    fn end(&mut self) -> io::Result<()> {
        match &mut self.layout {
            Layout::Csv(_) => Ok(()),
            Layout::Json(_) | Layout::Documents(..) => self.out.write_all(b"\n]\n"),
            Layout::Sql(rows) => self.out.write_all(rows.close(true).as_bytes()),
        }
    }

    fn row(&mut self, row: u64, window: &Window) -> io::Result<()> {
        let mut values = Vec::with_capacity(self.columns);
        for column in 0..self.columns {
            let Some(Cell::Loaded(value)) = window.get(row, column) else {
                return Err(io::Error::other("falta una página del resultado"));
            };
            self.shortened |= matches!(value, ValueRef::Other(Value::Large { .. }));
            values.push(value);
        }
        let first = mem::take(&mut self.first);
        match &mut self.layout {
            Layout::Csv(_) => {
                let fields: Vec<_> = values.into_iter().map(field).collect();
                write!(self.out, "{}\r\n", fields.join(","))
            }
            Layout::Json(names) => {
                let fields = names.iter().zip(values);
                let fields: Vec<_> = fields
                    .filter(|(_, value)| *value != ValueRef::Missing)
                    .map(|(name, value)| format!("{name}:{}", json(value)))
                    .collect();
                let separator = if first { "\n" } else { ",\n" };
                write!(self.out, "{separator}{{{}}}", fields.join(","))
            }
            Layout::Documents(names, documents) => {
                let mut fields = Vec::with_capacity(names.len());
                for (name, value) in names.iter().zip(values) {
                    let value = Value::from(value);
                    let mut add = |name: &str, value: &Value| {
                        let value = documents.write_json(value);
                        let value = value.unwrap_or_else(|| "null".into());
                        fields.push(format!("{}:{value}", text(name)));
                    };
                    match &value {
                        Value::Missing => {}
                        Value::Document(others) if name == documents.others() => {
                            others.iter().for_each(|(name, value)| add(name, value));
                        }
                        value => add(name, value),
                    }
                }
                let separator = if first { "\n" } else { ",\n" };
                write!(self.out, "{separator}{{{}}}", fields.join(","))
            }
            Layout::Sql(rows) => {
                let fields = rows.places.iter();
                let fields: Vec<_> = fields
                    .map(|place| {
                        written(rows.sql, values[*place], |value| {
                            plain(value).unwrap_or_else(|| nested(value))
                        })
                    })
                    .collect();
                let row = format!("({})", fields.join(", "));
                self.out.write_all(rows.open(&row).as_bytes())?;
                self.out.write_all(row.as_bytes())?;
                self.out.write_all(rows.close(false).as_bytes())
            }
        }
    }
}

/// Los objetos no admiten nombres repetidos: los siguientes llevan un número.
fn unique<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let names: Vec<_> = names.collect();
    let mut used = HashSet::new();
    let all: HashSet<_> = names.iter().copied().collect();
    let name = |name: &&str| {
        let mut chosen = (*name).to_owned();
        let mut number = 2;
        while !used.insert(chosen.clone()) {
            loop {
                chosen = format!("{name}_{number}");
                number += 1;
                if !all.contains(chosen.as_str()) {
                    break;
                }
            }
        }
        chosen
    };
    names.iter().map(name).collect()
}

/// Texto entero de un valor, sin perder precisión. `None` es un nulo.
pub fn full_text(value: ValueRef<'_>) -> Option<String> {
    Some(match value {
        ValueRef::Null | ValueRef::Missing | ValueRef::Other(Value::Null) => return None,
        ValueRef::Bool(v) => v.to_string(),
        ValueRef::Int(v) => v.to_string(),
        ValueRef::UInt(v) => v.to_string(),
        ValueRef::Float(v) => float(v),
        ValueRef::Decimal(v) | ValueRef::Text(v) => v.to_owned(),
        ValueRef::Other(v) => plain(v).unwrap_or_else(|| nested(v)),
    })
}

fn field(value: ValueRef<'_>) -> String {
    match full_text(value) {
        None => String::new(),
        Some(text) if text.is_empty() => "\"\"".into(),
        Some(text) => quoted(&text),
    }
}

/// Entre comillas solo si hace falta.
fn quoted(text: &str) -> String {
    let special = text.contains([',', '"', '\n', '\r', ';', '\t']);
    let edges = text.starts_with(' ') || text.ends_with(' ');
    match special || edges {
        true => format!("\"{}\"", text.replace('"', "\"\"")),
        false => text.to_owned(),
    }
}

/// El número más corto que se lee igual.
fn float(value: f64) -> String {
    match value.abs() {
        size if size == 0. || (1e-5..1e16).contains(&size) => value.to_string(),
        _ => format!("{value:?}"),
    }
}

fn text(text: impl AsRef<str>) -> String {
    Json::from(text.as_ref()).to_string()
}

fn json(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null | ValueRef::Missing => "null".into(),
        ValueRef::Bool(v) => v.to_string(),
        ValueRef::Int(v) => v.to_string(),
        ValueRef::UInt(v) => v.to_string(),
        ValueRef::Float(v) if v.is_finite() => float(v),
        ValueRef::Float(v) => text(float(v)),
        ValueRef::Decimal(v) => decimal(v),
        ValueRef::Text(v) => text(v),
        ValueRef::Other(v) => nested(v),
    }
}

/// Con todos sus dígitos. `NaN` e infinito no son números en JSON.
fn decimal(value: &str) -> String {
    let is_number = value.parse::<serde_json::Number>().is_ok();
    match is_number {
        true => value.to_owned(),
        false => text(value),
    }
}

fn nested(value: &Value) -> String {
    match value {
        Value::Null | Value::Missing => "null".into(),
        Value::Bool(v) => v.to_string(),
        Value::Int(v) => v.to_string(),
        Value::UInt(v) => v.to_string(),
        Value::Float(v) => json(ValueRef::Float(*v)),
        Value::Decimal(v) => decimal(v),
        // Tal como vino, sin volver a escribir sus números.
        Value::Json(v) if serde_json::from_str::<serde::de::IgnoredAny>(v).is_ok() => v.clone(),
        Value::List(items) => {
            let items: Vec<_> = items.iter().map(nested).collect();
            format!("[{}]", items.join(","))
        }
        Value::Document(fields) => {
            let names = unique(fields.iter().map(|(name, _)| name.as_str()));
            let fields = names.iter().zip(fields);
            let fields: Vec<_> = fields
                .map(|(name, (_, value))| format!("{}:{}", text(name), nested(value)))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        other => text(plain(other).unwrap_or_default()),
    }
}

/// Valores que son un texto.
fn plain(value: &Value) -> Option<String> {
    Some(match value {
        Value::Text(text) | Value::Json(text) => text.clone(),
        Value::Temporal { text, .. } | Value::Native { text, .. } => text.clone(),
        Value::Large { preview, .. } => format!("{preview}…"),
        Value::Bytes(bytes) => {
            let hex = bytes.iter().map(|byte| format!("{byte:02x}"));
            format!("0x{}", hex.collect::<String>())
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_tells_a_null_from_an_empty_text() {
        assert_eq!(field(ValueRef::Null), "");
        assert_eq!(field(ValueRef::Text("")), "\"\"");
        assert_eq!(field(ValueRef::Text("NULL")), "NULL");
        assert_eq!(field(ValueRef::Text("a,\"b\"\nñ")), "\"a,\"\"b\"\"\nñ\"");
        assert_eq!(field(ValueRef::Text(" a")), "\" a\"");
    }

    #[test]
    fn numbers_keep_every_digit() {
        let long = "12345678901234567890.10";
        assert_eq!(field(ValueRef::Decimal(long)), long);
        assert_eq!(json(ValueRef::Decimal(long)), long);
        assert_eq!(json(ValueRef::Decimal("NaN")), "\"NaN\"");
        assert_eq!(json(ValueRef::UInt(u64::MAX)), u64::MAX.to_string());
        assert_eq!(json(ValueRef::Float(f64::INFINITY)), "\"inf\"");
        for (value, expected) in [(3., "3"), (0.1, "0.1"), (1e300, "1e300"), (-0.25, "-0.25")] {
            assert_eq!(field(ValueRef::Float(value)), expected);
        }
    }

    #[test]
    fn nested_values_are_json_in_both_formats() {
        let inner = Value::Json("{\"z\": 1.10}".into());
        let list = Value::List(vec![Value::Int(1), Value::Null, inner]);
        let document = Value::Document(vec![("a".into(), list), ("a".into(), Value::Int(2))]);
        let expected = r#"{"a":[1,null,{"z": 1.10}],"a_2":2}"#;
        assert_eq!(json(ValueRef::Other(&document)), expected);
        assert_eq!(field(ValueRef::Other(&document)), quoted(expected));
        let broken = Value::Json("{a".into());
        assert_eq!(json(ValueRef::Other(&broken)), "\"{a\"");
        let bytes = Value::Bytes(vec![0, 255]);
        assert_eq!(field(ValueRef::Other(&bytes)), "0x00ff");
    }

    #[test]
    fn repeated_names_are_numbered() {
        let names = ["id", "id", "id_2", "id"];
        assert_eq!(unique(names.into_iter()), ["id", "id_3", "id_2", "id_4"]);
    }
}
