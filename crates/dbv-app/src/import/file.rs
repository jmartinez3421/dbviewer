//! Filas de un CSV o un JSON.

use std::{
    collections::HashMap,
    fmt,
    io::{self, BufRead, BufReader, Cursor, Read},
};

use dbv_core::{
    edit::{Documents, FieldKind, NewValue, TableColumn},
    value::LogicalType,
};
use dbv_mql::dates;
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, MapAccess, SeqAccess, Visitor},
};
use serde_json::value::RawValue;
use tokio_util::sync::CancellationToken;

use super::Open;

/// Filas que se enseñan antes de importar.
const SAMPLE: usize = 5;

/// Principio del archivo con el que se averigua cómo está escrito.
const PEEK: usize = 64 * 1024;

const SEPARATORS: [u8; 4] = *b",;\t|";

pub(crate) const ABANDONED: &str = "Lectura cancelada.";

/// Cómo están escritas las filas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Csv {
        separator: u8,
        /// La primera fila son los nombres de las columnas.
        header: bool,
    },
    /// Una lista de objetos, o un objeto detrás de otro.
    Json,
}

/// Resumen de un archivo con filas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sheet {
    pub layout: Layout,
    pub columns: Vec<String>,
    pub rows: u64,
    /// Las primeras filas, como texto. `None` es un nulo o un campo que falta.
    pub sample: Vec<Vec<Option<String>>>,
    /// Lo que parece haber en cada columna.
    pub kinds: Vec<FieldKind>,
}

#[derive(Debug)]
pub(crate) enum Field {
    /// El objeto no lo tiene.
    Missing,
    Text {
        text: String,
        quoted: bool,
    },
    Json(Box<RawValue>),
}

/// Algo que no se entiende, con su sitio en el archivo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Problem(pub(crate) String);

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        Self(format!("No se pudo leer el archivo: {error}"))
    }
}

impl Layout {
    /// Cómo se nombra una fila: por su línea o, si puede ocupar varias, por su posición.
    pub(crate) fn place(self, place: u64) -> String {
        match self {
            Self::Csv { .. } => format!("Línea {place}"),
            Self::Json => format!("Fila {place}"),
        }
    }
}

impl Sheet {
    pub(crate) fn read(
        open: &Open,
        layout: Option<Layout>,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let mut sheet = Self {
            layout: Layout::Json,
            columns: Vec::new(),
            rows: 0,
            sample: Vec::new(),
            kinds: Vec::new(),
        };
        let mut guesses: Vec<Guess> = Vec::new();
        let mut read = || -> Result<(), Problem> {
            sheet.layout = match layout {
                Some(layout) => layout,
                None => detect(&mut source(open)?)?,
            };
            let (rows, sample) = (&mut sheet.rows, &mut sheet.sample);
            sheet.columns = each_row(open, sheet.layout, |_, fields| {
                if cancel.is_cancelled() {
                    return Err(Problem(ABANDONED.into()));
                }
                *rows += 1;
                if guesses.len() < fields.len() {
                    guesses.resize_with(fields.len(), Guess::default);
                }
                let seen = guesses.iter_mut().zip(fields);
                seen.for_each(|(guess, field)| guess.look(field));
                if sample.len() < SAMPLE {
                    sample.push(fields.iter().map(Field::shown).collect());
                }
                Ok(())
            })?;
            Ok(())
        };
        read().map_err(|problem| problem.0)?;
        if sheet.columns.is_empty() {
            return Err("El archivo no tiene filas.".into());
        }
        guesses.resize_with(sheet.columns.len(), Guess::default);
        sheet.kinds = guesses.iter().map(Guess::kind).collect();
        for row in &mut sheet.sample {
            row.resize(sheet.columns.len(), None);
        }
        Ok(sheet)
    }

    /// Columna de la tabla que parece corresponder a cada una del archivo.
    pub fn matches(&self, columns: &[TableColumn]) -> Vec<Option<usize>> {
        let named = match self.layout {
            Layout::Csv { header, .. } => header,
            Layout::Json => true,
        };
        let free = |place: usize, used: &[Option<usize>]| {
            columns[place].loadable() && !used.contains(&Some(place))
        };
        let mut places = vec![None; self.columns.len()];
        if !named {
            let loadable = (0..columns.len()).filter(|place| columns[*place].loadable());
            for (place, column) in places.iter_mut().zip(loadable) {
                *place = Some(column);
            }
            return places;
        }
        // Primero los nombres idénticos, para que uno parecido no les quite el sitio.
        let same: [fn(&str, &str) -> bool; 2] = [|a, b| a == b, |a, b| simple(a) == simple(b)];
        for same in same {
            for (index, name) in self.columns.iter().enumerate() {
                if places[index].is_some() {
                    continue;
                }
                places[index] = (0..columns.len())
                    .find(|place| same(name, &columns[*place].name) && free(*place, &places));
            }
        }
        places
    }
}

/// Lo que pueden ser todos los valores vistos de una columna.
struct Guess {
    /// Ninguno, si solo puede ser texto.
    kinds: Vec<FieldKind>,
    empty: bool,
}

impl Default for Guess {
    fn default() -> Self {
        use FieldKind::{Bool, Date, Id, Json, Number};
        Self {
            kinds: vec![Number, Bool, Date, Id, Json],
            empty: true,
        }
    }
}

impl Guess {
    fn look(&mut self, field: &Field) {
        match field {
            // Ya dice de qué tipo es.
            Field::Json(_) => {
                (self.kinds, self.empty) = (vec![FieldKind::Json], false);
            }
            Field::Text { text, .. } if !field.is_null(false) => {
                self.empty = false;
                self.kinds.retain(|kind| fits(*kind, text));
            }
            _ => {}
        }
    }

    fn kind(&self) -> FieldKind {
        let first = self.kinds.first().filter(|_| !self.empty);
        first.copied().unwrap_or(FieldKind::Text)
    }
}

fn fits(kind: FieldKind, text: &str) -> bool {
    match kind {
        FieldKind::Text => true,
        // Un código como `007`, o con más cifras de las que caben, es un texto.
        FieldKind::Number => {
            let digits = text.strip_prefix('-').unwrap_or(text);
            let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
            let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
            let size = digits.len() <= if digits.contains('.') { 16 } else { 18 };
            let code = whole.len() > 1 && whole.starts_with('0');
            size && !code && number(whole) && number(fraction)
        }
        FieldKind::Bool => ["true", "false"]
            .iter()
            .any(|b| text.eq_ignore_ascii_case(b)),
        FieldKind::Date => dates::parse(text).is_some(),
        FieldKind::Id => text.len() == 24 && text.bytes().all(|b| b.is_ascii_hexdigit()),
        FieldKind::Json => {
            text.starts_with(['{', '['])
                && serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
        }
    }
}

/// Un nombre sin mayúsculas, espacios ni signos.
fn simple(name: &str) -> String {
    let letters = name.chars().filter(|c| c.is_alphanumeric());
    letters.flat_map(char::to_lowercase).collect()
}

/// Abre el archivo sin la marca de UTF-8 y con todo el principio ya leído.
fn source(open: &Open) -> Result<impl BufRead, Problem> {
    let mut input = open()?;
    let mut head = Vec::new();
    input.by_ref().take(PEEK as u64).read_to_end(&mut head)?;
    if head.starts_with(b"\xef\xbb\xbf") {
        head.drain(..3);
    }
    let input = Cursor::new(head).chain(input);
    Ok(BufReader::with_capacity(PEEK, input))
}

fn detect(input: &mut impl BufRead) -> Result<Layout, Problem> {
    let start = input.fill_buf()?;
    let first = start.iter().find(|byte| !byte.is_ascii_whitespace());
    if matches!(first, Some(b'[' | b'{')) {
        return Ok(Layout::Json);
    }
    let mut counts = [0; SEPARATORS.len()];
    let mut quoted = false;
    for byte in start {
        match byte {
            b'"' => quoted = !quoted,
            b'\n' if !quoted => break,
            _ if quoted => {}
            byte => {
                for (count, separator) in counts.iter_mut().zip(SEPARATORS) {
                    *count += usize::from(*byte == separator);
                }
            }
        }
    }
    // A igualdad, el primero.
    let best = (0..counts.len()).rev().max_by_key(|index| counts[*index]);
    Ok(Layout::Csv {
        separator: SEPARATORS[best.unwrap_or(0)],
        header: true,
    })
}

/// Recorre las filas, con su sitio en el archivo. Devuelve los nombres de las columnas. En
/// un JSON, una fila puede no tener aún todas las columnas.
pub(crate) fn each_row(
    open: &Open,
    layout: Layout,
    mut row: impl FnMut(u64, &[Field]) -> Result<(), Problem>,
) -> Result<Vec<String>, Problem> {
    let input = source(open)?;
    match layout {
        Layout::Csv { separator, header } => {
            let mut reader = Csv::new(input, separator);
            let mut names: Option<Vec<String>> = None;
            let mut fields = Vec::new();
            while let Some(line) = reader.record(&mut fields)? {
                // Una línea en blanco no es una fila, salvo que solo haya una columna.
                let blank =
                    matches!(&fields[..], [Field::Text { text, quoted: false }] if text.is_empty());
                let width = names.as_ref().map(Vec::len);
                if blank && width != Some(1) {
                    continue;
                }
                let Some(width) = width else {
                    let number = fields.len();
                    if header {
                        let found = fields.iter().map(|field| field.shown().unwrap_or_default());
                        names = Some(found.collect());
                        continue;
                    }
                    names = Some((1..=number).map(|n| format!("Columna {n}")).collect());
                    row(line, &fields)?;
                    continue;
                };
                if fields.len() != width {
                    return Err(Problem(format!(
                        "Línea {line}: tiene {} valores y se esperaban {width}.",
                        fields.len()
                    )));
                }
                row(line, &fields)?;
            }
            Ok(names.unwrap_or_default())
        }
        Layout::Json => {
            let mut objects = Objects {
                names: Vec::new(),
                places: HashMap::new(),
                fields: Vec::new(),
                count: 0,
                row,
                problem: None,
            };
            let read = objects.read(input);
            if let Some(problem) = objects.problem {
                return Err(problem);
            }
            read.map_err(|error| match error.is_io() {
                true => Problem(format!("No se pudo leer el archivo: {error}")),
                false => Problem(format!(
                    "El JSON no se entiende en la línea {}. Debe ser una lista de objetos.",
                    error.line()
                )),
            })?;
            Ok(objects.names)
        }
    }
}

impl Field {
    fn shown(&self) -> Option<String> {
        match self {
            Self::Missing => None,
            Self::Text { text, quoted } => (*quoted || !text.is_empty()).then(|| text.clone()),
            Self::Json(raw) => match raw.get() {
                "null" => None,
                raw => Some(string(raw).unwrap_or_else(|| raw.to_owned())),
            },
        }
    }

    /// No hay valor. En un texto, `null` puede ser una palabra.
    fn is_null(&self, text: bool) -> bool {
        match self {
            Self::Missing => true,
            Self::Json(raw) => raw.get() == "null",
            Self::Text {
                text: value,
                quoted,
            } => {
                let word = value.eq_ignore_ascii_case("null");
                let nothing = value.is_empty() || value == r"\N";
                nothing && (!quoted || !text) || word && !text
            }
        }
    }

    /// El valor que tendría en un documento, como se escribe en una orden. `None` si se
    /// queda sin ese campo.
    pub(crate) fn document_value(
        &self,
        documents: &dyn Documents,
        kind: FieldKind,
    ) -> Result<Option<String>, String> {
        let text = match self {
            Self::Missing => return Ok(None),
            Self::Json(raw) => return documents.read(FieldKind::Json, raw.get()).map(Some),
            Self::Text { text, .. } => text,
        };
        match self.is_null(kind == FieldKind::Text) {
            true if text.is_empty() => Ok(None),
            true => Ok(Some("null".into())),
            false => documents.read(kind, text).map(Some),
        }
    }

    /// El valor que tendría en esa columna.
    pub(crate) fn value(&self, column: &TableColumn) -> NewValue {
        let is_text = column.logical_type == LogicalType::Text;
        let (text, empty_is_text) = match self {
            Self::Missing => return NewValue::Default,
            Self::Json(raw) => match raw.get() {
                "null" => return NewValue::Null,
                raw if column.logical_type == LogicalType::Json => {
                    return NewValue::Text(raw.to_owned());
                }
                raw => match string(raw) {
                    Some(text) => (text, true),
                    None => (raw.to_owned(), true),
                },
            },
            Self::Text {
                text,
                quoted: false,
            } if text == r"\N" => return NewValue::Null,
            // Sin comillas es un nulo, si la columna los admite.
            Self::Text { text, quoted } => (text.clone(), *quoted || !column.nullable),
        };
        if text.is_empty() {
            return match empty_is_text && (is_text || column.logical_type == LogicalType::Unknown) {
                true => NewValue::Text(text),
                false => NewValue::Null,
            };
        }
        if !is_text && text.eq_ignore_ascii_case("null") {
            return NewValue::Null;
        }
        // MySQL no tiene booleanos: son enteros.
        if column.logical_type == LogicalType::Integer {
            for (name, number) in [("true", "1"), ("false", "0")] {
                if text.eq_ignore_ascii_case(name) {
                    return NewValue::Text(number.into());
                }
            }
        }
        NewValue::Text(text)
    }
}

/// Un texto de JSON, sin comillas ni escapes.
fn string(raw: &str) -> Option<String> {
    raw.starts_with('"')
        .then(|| serde_json::from_str(raw).ok())?
}

/// Lee un CSV sin perder qué valores iban entre comillas, que es lo que distingue un texto
/// vacío de un nulo.
struct Csv<R> {
    input: R,
    separator: u8,
    line: u64,
}

impl<R: BufRead> Csv<R> {
    fn new(input: R, separator: u8) -> Self {
        Self {
            input,
            separator,
            line: 1,
        }
    }

    fn peek(&mut self) -> io::Result<Option<u8>> {
        Ok(self.input.fill_buf()?.first().copied())
    }

    /// Copia hasta el primer byte que cumpla `stop`, sin consumirlo.
    fn until(&mut self, text: &mut Vec<u8>, stop: impl Fn(u8) -> bool) -> io::Result<Option<u8>> {
        loop {
            let buffer = self.input.fill_buf()?;
            if buffer.is_empty() {
                return Ok(None);
            }
            let end = buffer.iter().position(|byte| stop(*byte));
            let taken = end.unwrap_or(buffer.len());
            text.extend_from_slice(&buffer[..taken]);
            let found = end.map(|end| buffer[end]);
            self.line += buffer[..taken].iter().filter(|b| **b == b'\n').count() as u64;
            self.input.consume(taken);
            if found.is_some() {
                return Ok(found);
            }
        }
    }

    /// Lee una fila y devuelve la línea en la que empieza, o `None` al final.
    fn record(&mut self, fields: &mut Vec<Field>) -> Result<Option<u64>, Problem> {
        fields.clear();
        if self.peek()?.is_none() {
            return Ok(None);
        }
        let (line, separator) = (self.line, self.separator);
        let ends = |byte: u8| byte == separator || byte == b'\n' || byte == b'\r';
        loop {
            let mut text = Vec::new();
            let quoted = self.peek()? == Some(b'"');
            let next = if quoted {
                self.quoted(&mut text)?
            } else {
                self.until(&mut text, ends)?
            };
            let text = String::from_utf8(text).map_err(|_| {
                Problem(format!(
                    "Línea {line}: el archivo no está en UTF-8. Guárdalo con esa codificación."
                ))
            })?;
            fields.push(Field::Text { text, quoted });
            match next {
                None => return Ok(Some(line)),
                Some(byte) if byte == separator => self.input.consume(1),
                Some(b'"' | b'\n' | b'\r') => {
                    self.input.consume(1);
                    if next == Some(b'\r') && self.peek()? == Some(b'\n') {
                        self.input.consume(1);
                    }
                    self.line += 1;
                    return Ok(Some(line));
                }
                Some(_) => {
                    return Err(Problem(format!(
                        "Línea {}: hay texto detrás de unas comillas ya cerradas.",
                        self.line
                    )));
                }
            }
        }
    }

    /// Devuelve lo que hay detrás de las comillas de cierre, sin consumirlo.
    fn quoted(&mut self, text: &mut Vec<u8>) -> Result<Option<u8>, Problem> {
        let start = self.line;
        loop {
            self.input.consume(1);
            if self.until(text, |byte| byte == b'"')?.is_none() {
                return Err(Problem(format!(
                    "Línea {start}: se abren unas comillas que no se cierran."
                )));
            }
            self.input.consume(1);
            match self.peek()? {
                // Unas comillas dobladas son unas comillas.
                Some(b'"') => text.push(b'"'),
                next => return Ok(next),
            }
        }
    }
}

/// Reparte los campos de cada objeto en columnas, que aparecen sobre la marcha.
struct Objects<F> {
    names: Vec<String>,
    places: HashMap<String, usize>,
    fields: Vec<Field>,
    count: u64,
    row: F,
    /// Lo que dijo `row`, que el lector de JSON no sabe transportar.
    problem: Option<Problem>,
}

impl<F: FnMut(u64, &[Field]) -> Result<(), Problem>> Objects<F> {
    fn read(&mut self, mut input: impl BufRead) -> serde_json::Result<()> {
        // Los espacios se dejan para no perder la cuenta de las líneas.
        let buffer = input.fill_buf().map_err(serde_json::Error::io)?;
        let first = buffer.iter().find(|byte| !byte.is_ascii_whitespace());
        let list = first == Some(&b'[');
        let mut json = serde_json::Deserializer::from_reader(input);
        if list {
            json.deserialize_seq(&mut *self)?;
            return json.end();
        }
        for object in json.into_iter::<Object>() {
            self.add(object?)?;
        }
        Ok(())
    }

    fn add<E: serde::de::Error>(&mut self, object: Object) -> Result<(), E> {
        self.count += 1;
        self.fields.clear();
        self.fields.resize_with(self.names.len(), || Field::Missing);
        for (name, value) in object.0 {
            let place = match self.places.get(&name) {
                Some(place) => *place,
                None => {
                    self.places.insert(name.clone(), self.names.len());
                    self.names.push(name);
                    self.fields.push(Field::Missing);
                    self.names.len() - 1
                }
            };
            self.fields[place] = Field::Json(value);
        }
        (self.row)(self.count, &self.fields).map_err(|problem| {
            self.problem = Some(problem);
            E::custom("")
        })
    }
}

impl<'de, F: FnMut(u64, &[Field]) -> Result<(), Problem>> Visitor<'de> for &mut Objects<F> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("una lista de objetos")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<(), A::Error> {
        while let Some(object) = list.next_element_seed(Object(Vec::new()))? {
            self.add(object)?;
        }
        Ok(())
    }
}

/// Un objeto con sus campos en orden y sus valores tal como están escritos.
struct Object(Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for Object {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Object(Vec::new()).deserialize(deserializer)
    }
}

impl<'de> DeserializeSeed<'de> for Object {
    type Value = Object;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Object, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Object {
    type Value = Object;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("un objeto")
    }

    fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<Object, A::Error> {
        while let Some(field) = map.next_entry()? {
            self.0.push(field);
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn open(text: &'static [u8]) -> Open {
        // De byte en byte, para pasar por todos los cortes posibles.
        struct Slow(&'static [u8]);
        impl Read for Slow {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                let length = self.0.len().min(1).min(buffer.len());
                buffer[..length].copy_from_slice(&self.0[..length]);
                self.0 = &self.0[length..];
                Ok(length)
            }
        }
        Arc::new(move || match text.len() > 40 {
            true => Ok(Box::new(text) as Box<dyn Read + Send>),
            false => Ok(Box::new(Slow(text)) as Box<dyn Read + Send>),
        })
    }

    const CSV: Layout = Layout::Csv {
        separator: b',',
        header: true,
    };

    fn read(text: &'static str, layout: Option<Layout>) -> Result<Sheet, String> {
        Sheet::read(&open(text.as_bytes()), layout, &CancellationToken::new())
    }

    fn column(name: &str, logical_type: LogicalType, nullable: bool) -> TableColumn {
        TableColumn {
            id: name.into(),
            name: name.into(),
            native_type: String::new(),
            logical_type,
            nullable,
            writable: name != "total",
            numbered: false,
        }
    }

    #[test]
    fn the_kind_of_each_column_is_guessed() {
        use FieldKind::{Bool, Date, Id, Json, Number, Text};
        let kinds = |text| read(text, None).unwrap().kinds;
        let found = kinds(
            "n,código,ok,día,id,lista,nada,mezcla,largo\n\
             1,007,true,2026-01-31,65a000000000000000000001,\"[1, 2]\",,1,1234567890123456789\n\
             -2.5,12,FALSE,2026-01-31T10:00:00Z,,{},,a,1\n",
        );
        assert_eq!(
            found,
            [Number, Text, Bool, Date, Id, Json, Text, Text, Text]
        );
        assert_eq!(kinds(r#"[{"a": "1"}, {"a": null, "b": 2}]"#), [Json, Json]);
    }

    #[test]
    fn a_csv_is_read_with_its_quotes_and_lines() {
        let text = "a,b\r\n1,\"x, \"\"y\"\"\nz\"\r\n\r\n,\"\"\n";
        let mut rows = Vec::new();
        let names = each_row(&open(text.as_bytes()), CSV, |line, fields| {
            let fields: Vec<_> = fields.iter().map(Field::shown).collect();
            rows.push((line, fields));
            Ok(())
        });
        assert_eq!(names.unwrap(), ["a", "b"]);
        let text = |text: &str| Some(text.to_owned());
        assert_eq!(
            rows,
            [
                (2, vec![text("1"), text("x, \"y\"\nz")]),
                (5, vec![None, text("")]),
            ]
        );
    }

    #[test]
    fn a_broken_csv_says_its_line() {
        for (text, problem) in [
            (
                "a,b\n1,2\n3\n",
                "Línea 3: tiene 1 valores y se esperaban 2.",
            ),
            (
                "a\n\"1\n2",
                "Línea 2: se abren unas comillas que no se cierran.",
            ),
            (
                "a\n\"1\"2",
                "Línea 2: hay texto detrás de unas comillas ya cerradas.",
            ),
        ] {
            assert_eq!(read(text, Some(CSV)).unwrap_err(), problem);
        }
        let latin = Sheet::read(&open(b"a\nni\xf1o"), None, &CancellationToken::new());
        assert!(latin.unwrap_err().contains("UTF-8"));
        assert_eq!(read("", None).unwrap_err(), "El archivo no tiene filas.");
    }

    #[test]
    fn the_layout_is_guessed() {
        let separator = |text: &[u8]| match detect(&mut { text }) {
            Ok(Layout::Csv { separator, .. }) => separator,
            other => panic!("{other:?}"),
        };
        assert_eq!(separator(b"a;\"b,c,d\";e\n1,2,3,4,5"), b';');
        assert_eq!(separator(b"a\tb"), b'\t');
        assert_eq!(separator(b"a"), b',');
        assert!(matches!(detect(&mut &b" \n[{}]"[..]), Ok(Layout::Json)));
        let sheet = read("\u{feff}a\n1", None).unwrap();
        assert_eq!(sheet.columns, ["a"]);
    }

    #[test]
    fn objects_can_have_different_fields() {
        let texts = [
            r#"[{"a": 1.10, "b": "x"}, {"c": null, "a": 2}]"#,
            "{\"a\": 1.10, \"b\": \"x\"}\n{\"c\": null, \"a\": 2}\n",
        ];
        for text in texts {
            let sheet = read(text, None).unwrap();
            assert_eq!(sheet.columns, ["a", "b", "c"]);
            assert_eq!(sheet.rows, 2);
            let text = |text: &str| Some(text.to_owned());
            assert_eq!(sheet.sample[0], [text("1.10"), text("x"), None]);
            assert_eq!(sheet.sample[1], [text("2"), None, None]);
        }
        let broken = read("[{\"a\": 1},\n{\"a\": }]", None).unwrap_err();
        assert!(broken.contains("línea 2"), "{broken}");
        assert!(read("[1, 2]", None).is_err());
        assert!(read("[{\"a\": 1}] x", None).is_err());
    }

    #[test]
    fn columns_find_their_place() {
        let columns = ["Id", "full_name", "total", "fullName"];
        let columns = columns.map(|name| column(name, LogicalType::Text, true));
        let sheet = read("fullName,ID,Full Name,total,otra\n1,2,3,4,5", None).unwrap();
        let places = sheet.matches(&columns);
        assert_eq!(places, [Some(3), Some(0), Some(1), None, None]);
        let layout = Layout::Csv {
            separator: b',',
            header: false,
        };
        let sheet = read("1,2,3,4", Some(layout)).unwrap();
        assert_eq!((sheet.rows, &*sheet.columns[0]), (1, "Columna 1"));
        assert_eq!(sheet.matches(&columns), [Some(0), Some(1), Some(3), None]);
    }

    #[test]
    fn a_value_depends_on_its_column() {
        let bare = |text: &str| Field::Text {
            text: text.into(),
            quoted: false,
        };
        let quoted = |text: &str| Field::Text {
            text: text.into(),
            quoted: true,
        };
        let json = |text: &str| Field::Json(RawValue::from_string(text.into()).unwrap());
        let some = |text: &str| NewValue::Text(text.into());
        let of = |logical_type, nullable| column("c", logical_type, nullable);
        let text = of(LogicalType::Text, true);
        let integer = of(LogicalType::Integer, true);
        for (field, column, expected) in [
            (bare(""), &text, NewValue::Null),
            (quoted(""), &text, some("")),
            (bare(""), &of(LogicalType::Text, false), some("")),
            (quoted(""), &integer, NewValue::Null),
            (bare("NULL"), &integer, NewValue::Null),
            (bare("NULL"), &text, some("NULL")),
            (bare(r"\N"), &text, NewValue::Null),
            (bare("true"), &integer, some("1")),
            (json("false"), &integer, some("0")),
            (json(r#""a\n""#), &text, some("a\n")),
            (
                json("12345678901234567890.10"),
                &text,
                some("12345678901234567890.10"),
            ),
            (json(r#""a""#), &of(LogicalType::Json, true), some(r#""a""#)),
            (json("null"), &text, NewValue::Null),
            (Field::Missing, &text, NewValue::Default),
        ] {
            assert_eq!(field.value(column), expected, "{field:?}");
        }
    }
}
