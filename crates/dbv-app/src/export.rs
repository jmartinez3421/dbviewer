//! Escribe un resultado en un archivo mientras se sigue trabajando.

use std::{
    collections::HashSet,
    io::{self, BufWriter, Write},
    ops::Range,
    sync::Arc,
};

use dbv_core::{
    export::Output,
    page::ValueRef,
    results::{Cell, ResultSet, Status, Window},
    value::{Column, Value},
};
use serde_json::Value as Json;
use tokio::{runtime::Handle, sync::watch};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::tab::Snapshot;

/// Filas que se escriben de una vez.
const CHUNK: u64 = 500;

const REPLACED: &str = "Se ejecutó otra cosa antes de leerlo entero.";
const SHORTENED: &str = "Algún valor era demasiado largo y está recortado.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Separado por comas, con cabecera y en UTF-8. Un nulo queda vacío; un texto
    /// vacío, entre comillas.
    Csv,
    /// Una lista con un objeto por fila.
    Json,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    pub rows: u64,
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
        format: Format,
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
            let end = match open().and_then(|output| job.write(output, format)) {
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
    /// Devuelve lo que falta en el archivo, o `None` si se abandonó.
    fn write(&self, output: Box<dyn Output>, format: Format) -> io::Result<Option<Option<String>>> {
        let mut writer = Writer::new(BufWriter::new(output), format, self.set.columns());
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
            let window = self.load(written..written + CHUNK)?;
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

    /// Filas con todas sus páginas en memoria.
    fn load(&self, rows: Range<u64>) -> io::Result<Window> {
        let mut problem = None;
        loop {
            let window = self.set.view(rows.clone());
            if window.missing.is_empty() {
                return Ok(window);
            }
            if let Some(problem) = problem {
                return Err(io::Error::other(problem));
            }
            // Puede fallar al hacer sitio, con la página ya cargada.
            let mut missing = window.missing.iter();
            problem = missing.find_map(|id| self.set.load(*id).err());
        }
    }
}

struct Writer<W> {
    out: W,
    format: Format,
    /// Ya escritos como van en el archivo.
    names: Vec<String>,
    first: bool,
    /// Algún valor llegó recortado del conector.
    shortened: bool,
}

impl<W: Write> Writer<W> {
    fn new(out: W, format: Format, columns: &[Column]) -> Self {
        let names = columns.iter().map(|column| column.name.as_str());
        let names = match format {
            Format::Csv => names.map(quoted).collect(),
            Format::Json => unique(names).into_iter().map(text).collect(),
        };
        Self {
            out,
            format,
            names,
            first: true,
            shortened: false,
        }
    }

    fn start(&mut self) -> io::Result<()> {
        match self.format {
            Format::Csv => write!(self.out, "{}\r\n", self.names.join(",")),
            Format::Json => self.out.write_all(b"["),
        }
    }

    fn end(&mut self) -> io::Result<()> {
        match self.format {
            Format::Csv => Ok(()),
            Format::Json => self.out.write_all(b"\n]\n"),
        }
    }

    fn row(&mut self, row: u64, window: &Window) -> io::Result<()> {
        if self.format == Format::Json {
            let separator: &[u8] = if self.first { b"\n{" } else { b",\n{" };
            self.out.write_all(separator)?;
        }
        self.first = false;
        for column in 0..self.names.len() {
            let Some(Cell::Loaded(value)) = window.get(row, column) else {
                return Err(io::Error::other("falta una página del resultado"));
            };
            if matches!(value, ValueRef::Other(Value::Large { .. })) {
                self.shortened = true;
            }
            if column > 0 {
                self.out.write_all(b",")?;
            }
            match self.format {
                Format::Csv => self.out.write_all(field(value).as_bytes())?,
                Format::Json => write!(self.out, "{}:{}", self.names[column], json(value))?,
            }
        }
        match self.format {
            Format::Csv => self.out.write_all(b"\r\n"),
            Format::Json => self.out.write_all(b"}"),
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
        ValueRef::Null | ValueRef::Other(Value::Null) => return None,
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
        ValueRef::Null => "null".into(),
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
        Value::Null => "null".into(),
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
