//! Cómo se escriben los cambios de un documento.
//!
//! Lo que teclea el usuario se entiende según lo que había: en un texto, todo es un texto;
//! en los demás, vale tanto `12` o `2026-01-31` como cualquier valor escrito como en una
//! orden.

use dbv_core::{
    connector::{DbResult, SessionState},
    edit::{Change, Changer, Documents, FieldKind, NewDocument, NewValue, Table, TableColumn},
    error::{DbError, ErrorKind},
    value::{LogicalType, Value},
};
use dbv_mql::{dates, extended, format, parse, write};
use mongodb::bson::{
    Binary, Bson, DateTime, Decimal128, Document, oid::ObjectId, spec::BinarySubtype,
};

use crate::values::{send_value, shell};

/// La columna con los campos que no tienen la suya.
pub(crate) const OTHERS: &str = "(otros campos)";

const ID: &str = "_id";

pub(crate) struct MongoChanges;

/// Lo que se escribe delante de una función para llegar a una colección.
pub(crate) fn path(database: &str, collection: &str) -> String {
    let database = write::text(database);
    format!(
        "db.getSiblingDB({database}){}",
        write::collection(collection)
    )
}

fn full_path(path: &[String]) -> String {
    match path {
        [database, collection] => self::path(database, collection),
        _ => format!("db{}", write::collection(&path.join("."))),
    }
}

/// Con qué tipo se entiende lo que se escribe.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    /// El tamaño del entero depende del número.
    Number,
    Long,
    Double,
    Decimal,
    Bool,
    Date,
    Id,
    Uuid,
    Bytes,
    List,
    Document,
    /// Había de varios tipos, o de uno que solo se escribe como en una orden.
    Any,
}

impl Kind {
    fn of(column: &TableColumn, before: Option<&Value>) -> Self {
        let types: Vec<_> = column.native_type.split(" | ").collect();
        let long = types.contains(&"long") && !types.contains(&"int");
        match before {
            None | Some(Value::Null | Value::Missing) => {}
            Some(Value::Int(_)) if long => return Self::Long,
            Some(Value::Int(_)) => return Self::Number,
            Some(Value::Float(_)) => return Self::Double,
            Some(Value::Decimal(_)) => return Self::Decimal,
            Some(Value::Bool(_)) => return Self::Bool,
            Some(Value::Text(_)) => return Self::Text,
            Some(Value::Temporal { .. }) => return Self::Date,
            Some(Value::Bytes(_)) => return Self::Bytes,
            Some(Value::List(_)) => return Self::List,
            Some(Value::Document(_)) => return Self::Document,
            Some(Value::Native { type_name, .. }) => return Self::named(type_name),
            Some(_) => return Self::Any,
        }
        let mut kinds = types.iter().filter(|name| **name != "null");
        let first = kinds.next().map_or(Self::Any, |name| Self::named(name));
        let number = |kind| matches!(kind, Self::Number | Self::Long | Self::Double);
        kinds.fold(first, |all, name| match Self::named(name) {
            kind if kind == all => all,
            kind if number(kind) && number(all) => Self::Number,
            _ => Self::Any,
        })
    }

    fn named(name: &str) -> Self {
        match name {
            "string" | "symbol" => Self::Text,
            "int" => Self::Number,
            "long" => Self::Long,
            "double" => Self::Double,
            "decimal" => Self::Decimal,
            "bool" => Self::Bool,
            "date" => Self::Date,
            "objectId" => Self::Id,
            "uuid" => Self::Uuid,
            "binData" => Self::Bytes,
            "array" => Self::List,
            "object" => Self::Document,
            _ => Self::Any,
        }
    }

    /// Lo que se entiende sin escribirlo como en una orden.
    fn plain(self, text: &str) -> Option<Bson> {
        let trimmed = text.trim();
        Some(match self {
            Self::Text => Bson::String(text.to_owned()),
            Self::Number => number(trimmed)?,
            Self::Long => match trimmed.parse() {
                Ok(number) => Bson::Int64(number),
                Err(_) => number(trimmed)?,
            },
            Self::Double => match number(trimmed)? {
                Bson::Int32(number) => Bson::Double(number.into()),
                _ => Bson::Double(trimmed.parse().ok()?),
            },
            Self::Decimal => Bson::Decimal128(trimmed.parse::<Decimal128>().ok()?),
            Self::Bool => Bson::Boolean(trimmed.to_ascii_lowercase().parse().ok()?),
            Self::Date => Bson::DateTime(DateTime::from_millis(dates::parse(trimmed)?)),
            Self::Id => Bson::ObjectId(trimmed.parse::<ObjectId>().ok()?),
            Self::Uuid => read(&format!("UUID({})", write::text(trimmed))).ok()?,
            Self::Bytes => {
                let hex = trimmed.strip_prefix("0x")?;
                let digits = (0..hex.len()).step_by(2);
                let bytes = digits.map(|at| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok());
                Bson::Binary(Binary {
                    subtype: BinarySubtype::Generic,
                    bytes: bytes.collect::<Option<_>>()?,
                })
            }
            Self::List | Self::Document | Self::Any => return None,
        })
    }

    fn expected(self) -> &'static str {
        match self {
            Self::Number | Self::Long | Self::Double | Self::Decimal => "un número",
            Self::Bool => "true o false",
            Self::Date => "una fecha, como 2026-01-31T10:30:00Z",
            Self::Id => "un ObjectId, de 24 cifras hexadecimales",
            Self::Uuid => "un UUID",
            Self::Bytes => "bytes en hexadecimal, como 0x48ff",
            Self::List => "una lista, como [1, 2]",
            Self::Document => "un documento, como { nombre: \"Ana\" }",
            Self::Text | Self::Any => "un valor",
        }
    }
}

fn number(text: &str) -> Option<Bson> {
    match read(text).ok()? {
        number @ (Bson::Int32(_) | Bson::Int64(_) | Bson::Double(_)) => Some(number),
        _ => None,
    }
}

/// Un valor escrito como en una orden.
fn read(text: &str) -> Result<Bson, String> {
    let value = parse::value(text).map_err(|problem| problem.message)?;
    Ok(send_value(value))
}

fn typed(column: &TableColumn, before: Option<&Value>, text: &str) -> Result<Bson, String> {
    if column.id == OTHERS {
        return match read(text) {
            Ok(value @ Bson::Document(_)) => Ok(value),
            Ok(_) => Err(format!(
                "Aquí van campos, como en {{ nombre: \"Ana\" }}. Lo que no tiene columna se \
                 escribe en «{OTHERS}»."
            )),
            Err(problem) => Err(problem),
        };
    }
    let kind = Kind::of(column, before);
    if let Some(value) = kind.plain(text) {
        return Ok(value);
    }
    read(text).or_else(|problem| match kind {
        Kind::Any => Ok(Bson::String(text.to_owned())),
        Kind::List | Kind::Document => Err(format!("«{}»: {problem}", column.name)),
        kind => Err(format!(
            "«{}» necesita {}. Para guardar un texto, ponlo entre comillas.",
            column.name,
            kind.expected()
        )),
    })
}

/// Un valor leído, para volver a enviarlo. `None` si no se conserva entero.
fn stored(value: &Value) -> Option<Bson> {
    Some(match value {
        Value::Null => Bson::Null,
        Value::Bool(value) => Bson::Boolean(*value),
        Value::Int(number) => match i32::try_from(*number) {
            Ok(number) => Bson::Int32(number),
            Err(_) => Bson::Int64(*number),
        },
        Value::Float(value) => Bson::Double(*value),
        Value::Decimal(text) => Bson::Decimal128(text.parse::<Decimal128>().ok()?),
        Value::Text(text) => Bson::String(text.clone()),
        Value::Bytes(_) => Kind::Bytes.plain(&hex(value)?)?,
        Value::Temporal { text, .. } => Kind::Date.plain(text)?,
        Value::List(items) => Bson::Array(items.iter().map(stored).collect::<Option<_>>()?),
        Value::Document(fields) => {
            let fields = fields
                .iter()
                .map(|(name, value)| Some((name.clone(), stored(value)?)));
            Bson::Document(fields.collect::<Option<_>>()?)
        }
        Value::Native { type_name, text } => match Kind::named(type_name) {
            Kind::Date => Bson::DateTime(DateTime::from_millis(text.parse().ok()?)),
            kind => kind.plain(text).or_else(|| read(text).ok())?,
        },
        _ => return None,
    })
}

fn hex(value: &Value) -> Option<String> {
    let Value::Bytes(bytes) = value else {
        return None;
    };
    let digits = bytes.iter().map(|byte| format!("{byte:02x}"));
    Some(format!("0x{}", digits.collect::<String>()))
}

/// Un nombre que `$set` y los filtros entienden como el de un campo.
fn is_simple(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('$') && !name.contains('.')
}

/// Condiciones y cambios de un `updateOne()`, ya escritos.
#[derive(Default)]
struct Update {
    found: Vec<String>,
    set: Vec<String>,
    unset: Vec<String>,
}

impl Update {
    /// El campo sigue como se leyó.
    fn keeps(&mut self, name: &str, value: &Value) {
        let Some(value) = (match value {
            Value::Missing => Some("{ $exists: false }".to_owned()),
            value => stored(value).map(|value| is(&value)),
        }) else {
            return;
        };
        self.found.push(format!("{}: {value}", write::key(name)));
    }

    fn set(&mut self, path: &str, value: &Bson) {
        self.set
            .push(format!("{}: {}", write::key(path), shell(value)));
    }

    fn unset(&mut self, path: &str) {
        self.unset.push(format!("{}: \"\"", write::key(path)));
    }

    /// Cambia solo lo que es distinto: lo demás conserva su tipo exacto y lo que otros
    /// hayan escrito.
    fn change(&mut self, path: &str, old: Option<&Bson>, new: &Bson) {
        let Some(old) = old else {
            return self.set(path, new);
        };
        if same(old, new) {
            return;
        }
        match (old, new) {
            (Bson::Document(old), Bson::Document(new)) if can_merge(old, new) => {
                let gone = old.keys().filter(|name| !new.contains_key(*name));
                gone.for_each(|name| self.unset(&format!("{path}.{name}")));
                for (name, value) in new {
                    self.change(&format!("{path}.{name}"), old.get(name), value);
                }
            }
            (Bson::Array(old), Bson::Array(new))
                if old.len() == new.len() || starts_with(new, old) =>
            {
                for (index, value) in new.iter().enumerate() {
                    self.change(&format!("{path}.{index}"), old.get(index), value);
                }
            }
            _ => self.set(path, new),
        }
    }

    fn statement(self, path: &str) -> String {
        let mut changes = Vec::new();
        for (operator, fields) in [("$set", self.set), ("$unset", self.unset)] {
            if !fields.is_empty() {
                changes.push(format!("{operator}: {{ {} }}", fields.join(", ")));
            }
        }
        let (found, changes) = (self.found.join(", "), changes.join(", "));
        format!("{path}.updateOne({{ {found} }}, {{ {changes} }})")
    }
}

/// Son iguales, también en el orden de los campos.
fn same(a: &Bson, b: &Bson) -> bool {
    a == b && shell(a) == shell(b)
}

/// La lista solo ha crecido por el final.
fn starts_with(new: &[Bson], old: &[Bson]) -> bool {
    let all = || old.iter().zip(new).all(|(old, new)| same(old, new));
    !old.is_empty() && old.len() < new.len() && all()
}

/// Cambiando campo a campo queda el mismo documento, con los campos en el mismo orden.
fn can_merge(old: &Document, new: &Document) -> bool {
    let kept = old.keys().filter(|name| new.contains_key(*name));
    // El servidor añade los nuevos por orden alfabético.
    let mut added: Vec<_> = new.keys().filter(|name| !old.contains_key(*name)).collect();
    added.sort_unstable();
    let names = || old.keys().chain(new.keys());
    !old.is_empty()
        && !new.is_empty()
        && names().all(|name| is_simple(name))
        && kept.chain(added).eq(new.keys())
}

/// La condición de ser igual a un valor.
fn is(value: &Bson) -> String {
    let special = match value {
        Bson::RegularExpression(_) => true,
        Bson::Document(fields) => fields.keys().next().is_some_and(|name| !is_simple(name)),
        _ => false,
    };
    match special {
        true => format!("{{ $eq: {} }}", shell(value)),
        false => shell(value),
    }
}

/// Los campos que se leyeron en [`OTHERS`].
fn others(value: Option<&Value>) -> &[(String, Value)] {
    match value {
        Some(Value::Document(fields)) => fields,
        _ => &[],
    }
}

/// Comprueba que los campos escritos en [`OTHERS`] no tengan ya su columna.
fn check_others(table: &Table, fields: &Document) -> Result<(), String> {
    let known = |name: &&String| table.columns.iter().any(|column| column.name == **name);
    match fields.keys().find(known) {
        Some(name) => Err(format!(
            "«{name}» tiene su propia columna: escríbelo en ella."
        )),
        None => Ok(()),
    }
}

fn update(
    table: &Table,
    key: &[(usize, Value)],
    before: &[(usize, Value)],
    after: &[(usize, NewValue)],
) -> Result<Update, String> {
    let mut update = Update::default();
    for (column, value) in key {
        update.keeps(&table.columns[*column].name, value);
    }
    if update.found.is_empty() {
        return Err("No se puede buscar el documento por su _id.".into());
    }
    for (index, value) in after {
        let column = &table.columns[*index];
        let old = before.iter().find(|(column, _)| column == index);
        let old = old.map(|(_, value)| value);
        let text = match value {
            NewValue::Text(text) => text.as_str(),
            NewValue::Null => "null",
            NewValue::Default if column.id == OTHERS => "{}",
            NewValue::Default => {
                old.into_iter()
                    .for_each(|old| update.keeps(&column.name, old));
                update.unset(&column.name);
                continue;
            }
        };
        if column.id != OTHERS {
            let new = match value {
                NewValue::Null => Bson::Null,
                _ => typed(column, old, text)?,
            };
            old.into_iter()
                .for_each(|old| update.keeps(&column.name, old));
            update.change(&column.name, old.and_then(stored).as_ref(), &new);
            continue;
        }
        let Bson::Document(new) = typed(column, old, text)? else {
            unreachable!("se acaba de comprobar");
        };
        check_others(table, &new)?;
        let old = others(old);
        for (name, value) in old.iter().filter(|(name, _)| !new.contains_key(name)) {
            check_name(name)?;
            update.keeps(name, value);
            update.unset(name);
        }
        for (name, value) in &new {
            let old = old.iter().find(|(old, _)| old == name);
            let old = old.map_or(&Value::Missing, |(_, old)| old);
            let stored = stored(old);
            if stored.as_ref().is_some_and(|old| same(old, value)) {
                continue;
            }
            check_name(name)?;
            update.keeps(name, old);
            update.change(name, stored.as_ref(), value);
        }
    }
    if update.set.is_empty() && update.unset.is_empty() {
        // Se escribió de otra forma lo mismo, y la orden necesita algo que cambiar.
        for (column, value) in key {
            if let Some(value) = stored(value) {
                update.set(&table.columns[*column].name, &value);
            }
        }
    }
    Ok(update)
}

fn check_name(name: &str) -> Result<(), String> {
    match is_simple(name) {
        true => Ok(()),
        false => Err(format!(
            "El campo «{name}» no se puede cambiar suelto por los signos de su nombre: usa \
             replaceOne()."
        )),
    }
}

/// En varias líneas si no cabe en una.
fn spread(order: String) -> String {
    format::format(&order).unwrap_or(order)
}

impl Changer for MongoChanges {
    fn literal(
        &self,
        column: &TableColumn,
        before: Option<&Value>,
        value: &NewValue,
    ) -> Result<String, String> {
        match value {
            NewValue::Null if column.id == OTHERS => {
                Err("Aquí solo van campos con su valor. Para quitarlos, escribe {}.".into())
            }
            NewValue::Null if column.name == ID => Err("El _id no puede ser nulo.".into()),
            NewValue::Null => Ok("null".into()),
            NewValue::Default => Ok(String::new()),
            NewValue::Text(text) => typed(column, before, text).map(|value| shell(&value)),
        }
    }

    fn statement(&self, table: &Table, change: &Change) -> Result<String, String> {
        let path = full_path(&table.path);
        Ok(spread(match change {
            Change::Insert { values } => {
                let mut document = Document::new();
                for (index, value) in values {
                    let column = &table.columns[*index];
                    let value = match value {
                        NewValue::Default => continue,
                        NewValue::Null => Bson::Null,
                        NewValue::Text(text) => typed(column, None, text)?,
                    };
                    match value {
                        Bson::Document(fields) if column.id == OTHERS => {
                            check_others(table, &fields)?;
                            document.extend(fields);
                        }
                        value => {
                            document.insert(column.name.clone(), value);
                        }
                    }
                }
                let document = shell(&Bson::Document(document));
                format!("{path}.insertOne({document})")
            }
            Change::Update { key, before, after } => {
                update(table, key, before, after)?.statement(&path)
            }
            Change::Delete { key, before } => {
                let mut all = update(table, key, &[], &[])?;
                for (index, value) in before {
                    let column = &table.columns[*index];
                    if key.iter().any(|(key, _)| key == index) {
                        continue;
                    }
                    if column.id == OTHERS {
                        for (name, value) in others(Some(value)) {
                            if is_simple(name) {
                                all.keeps(name, value);
                            }
                        }
                    } else if *value != Value::Missing {
                        all.keeps(&column.name, value);
                    }
                }
                format!("{path}.deleteOne({{ {} }})", all.found.join(", "))
            }
        }))
    }

    fn documents(&self) -> Option<&dyn Documents> {
        Some(self)
    }
}

impl Documents for MongoChanges {
    fn others(&self) -> &'static str {
        OTHERS
    }

    fn text(&self, value: &Value) -> Option<String> {
        if !matches!(value, Value::List(_) | Value::Document(_)) {
            return None;
        }
        let text = shell(&stored(value)?);
        Some(format::value(&text).unwrap_or(text))
    }

    fn is_fixed(&self, column: &TableColumn) -> bool {
        column.name == ID
    }

    fn write_json(&self, value: &Value) -> Option<String> {
        Some(json(&stored(value)?))
    }

    fn read(&self, kind: FieldKind, text: &str) -> Result<String, String> {
        let kind = match kind {
            FieldKind::Json => {
                return extended::read(text).map(|value| shell(&send_value(value)));
            }
            FieldKind::Text => Kind::Text,
            FieldKind::Number => Kind::Number,
            FieldKind::Bool => Kind::Bool,
            FieldKind::Date => Kind::Date,
            FieldKind::Id => Kind::Id,
        };
        let value = kind.plain(text).map(|value| shell(&value));
        value.ok_or_else(|| format!("«{text}» no es {}.", kind.expected()))
    }

    fn document(&self, fields: &[(&str, String)], nested: bool) -> Result<NewDocument, String> {
        let mut tree = Branch::default();
        for (name, value) in fields {
            tree.add(name, value, nested)
                .ok_or_else(|| format!("«{name}» no puede ser un valor y llevar campos dentro."))?;
        }
        let id = match tree.0.iter().find(|(name, _)| *name == ID) {
            Some((_, Tree::Value(id))) => (*id).to_owned(),
            Some((_, Tree::Branch(fields))) => fields.text(),
            None => {
                let id = shell(&Bson::ObjectId(ObjectId::new()));
                tree.0.insert(0, (ID, Tree::Value(&id)));
                return Ok(NewDocument {
                    text: tree.text(),
                    id,
                });
            }
        };
        Ok(NewDocument {
            id,
            text: tree.text(),
        })
    }

    fn insert(&self, path: &[String], documents: &[NewDocument]) -> (String, Vec<usize>) {
        let mut order = format!("{}.insertMany([", full_path(path));
        let starts = documents.iter().enumerate().map(|(index, document)| {
            order.push_str(if index > 0 { ",\n" } else { "" });
            let start = order.len();
            order.push_str(&document.text);
            start
        });
        let starts = starts.collect();
        (order + "])", starts)
    }

    fn remove(&self, path: &[String], ids: &[String]) -> String {
        let (path, ids) = (full_path(path), ids.join(", "));
        format!("{path}.deleteMany({{ _id: {{ $in: [{ids}] }} }})")
    }
}

enum Tree<'a> {
    Value(&'a str),
    Branch(Branch<'a>),
}

/// Campos de un documento, con sus valores ya escritos.
#[derive(Default)]
struct Branch<'a>(Vec<(&'a str, Tree<'a>)>);

impl<'a> Branch<'a> {
    fn add(&mut self, name: &'a str, value: &'a str, nested: bool) -> Option<()> {
        let parts = name.split_once('.').filter(|_| nested);
        let (name, rest) = parts.map_or((name, None), |(name, rest)| (name, Some(rest)));
        let at = self.0.iter().position(|(other, _)| *other == name);
        match (at, rest) {
            (None, None) => self.0.push((name, Tree::Value(value))),
            (None, Some(rest)) => {
                let mut inside = Branch::default();
                inside.add(rest, value, nested)?;
                self.0.push((name, Tree::Branch(inside)));
            }
            (Some(at), Some(rest)) => match &mut self.0[at].1 {
                Tree::Branch(inside) => inside.add(rest, value, nested)?,
                Tree::Value(_) => return None,
            },
            (Some(_), None) => return None,
        }
        Some(())
    }

    fn text(&self) -> String {
        let fields = self.0.iter().map(|(name, value)| match value {
            Tree::Value(text) => format!("{}: {text}", write::key(name)),
            Tree::Branch(inside) => format!("{}: {}", write::key(name), inside.text()),
        });
        format!("{{ {} }}", fields.collect::<Vec<_>>().join(", "))
    }
}

/// JSON extendido, en su forma más legible.
fn json(value: &Bson) -> String {
    let text = write::text;
    match value {
        Bson::Null | Bson::Undefined => "null".into(),
        Bson::String(value) | Bson::Symbol(value) => text(value),
        Bson::Boolean(_) | Bson::Int32(_) => shell(value),
        Bson::Int64(value) => value.to_string(),
        Bson::Double(number) if number.is_finite() => shell(value),
        Bson::Double(_) => format!(r#"{{"$numberDouble":"{}"}}"#, shell(value)),
        Bson::Decimal128(value) => format!(r#"{{"$numberDecimal":"{value}"}}"#),
        Bson::ObjectId(id) => format!(r#"{{"$oid":"{id}"}}"#),
        Bson::DateTime(date) => match dates::write(date.timestamp_millis()) {
            Some(date) => format!(r#"{{"$date":"{date}"}}"#),
            None => {
                let millis = date.timestamp_millis();
                format!(r#"{{"$date":{{"$numberLong":"{millis}"}}}}"#)
            }
        },
        Bson::Binary(value) => {
            let subtype = u8::from(value.subtype);
            let content = write::base64(&value.bytes);
            format!(r#"{{"$binary":{{"base64":"{content}","subType":"{subtype:02x}"}}}}"#)
        }
        Bson::RegularExpression(regex) => format!(
            r#"{{"$regularExpression":{{"pattern":{},"options":"{}"}}}}"#,
            text(regex.pattern.as_str()),
            regex.options.as_str()
        ),
        Bson::Timestamp(at) => {
            let (time, increment) = (at.time, at.increment);
            format!(r#"{{"$timestamp":{{"t":{time},"i":{increment}}}}}"#)
        }
        Bson::MinKey => r#"{"$minKey":1}"#.into(),
        Bson::MaxKey => r#"{"$maxKey":1}"#.into(),
        Bson::JavaScriptCode(code) => format!(r#"{{"$code":{}}}"#, text(code)),
        Bson::JavaScriptCodeWithScope(_) | Bson::DbPointer(_) => text(&shell(value)),
        Bson::Array(items) => {
            let items: Vec<_> = items.iter().map(json).collect();
            format!("[{}]", items.join(","))
        }
        Bson::Document(fields) => {
            let fields = fields.iter();
            let fields = fields.map(|(name, value)| format!("{}:{}", text(name), json(value)));
            format!("{{{}}}", fields.collect::<Vec<_>>().join(","))
        }
    }
}

/// Una colección, con los campos que se han visto en ella.
pub(crate) fn table(
    path: &[String],
    kind: Option<&str>,
    fields: Vec<(String, String, LogicalType)>,
    state: SessionState,
) -> DbResult<Table> {
    let problem = match kind {
        None => "No se encuentra la colección.",
        Some("view") => "Es una vista: cambia los datos en su colección.",
        Some("timeseries") => {
            "Es una serie temporal, y MongoDB no deja cambiar sus documentos uno a uno."
        }
        Some(_) => "",
    };
    if !problem.is_empty() {
        return Err(DbError::new(ErrorKind::Unsupported, problem, state));
    }
    let id = (ID.to_owned(), "objectId".to_owned(), LogicalType::Unknown);
    let missing = !fields.iter().any(|(name, ..)| name == ID);
    let fields = missing.then_some(id).into_iter().chain(fields);
    let columns = fields.map(|(name, native_type, logical_type)| TableColumn {
        id: name.clone(),
        nullable: name != ID,
        name,
        native_type,
        logical_type,
        writable: true,
        numbered: false,
    });
    let columns: Vec<_> = columns.collect();
    let id = columns.iter().position(|column| column.name == ID);
    Ok(Table {
        path: path.to_vec(),
        columns,
        keys: id.map(|id| vec![id]).into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn people() -> Table {
        let fields = [
            ("_id", "objectId"),
            ("nombre", "string"),
            ("edad", "int"),
            ("visitas", "long"),
            ("peso", "double"),
            ("alta", "date"),
            ("direccion", "object"),
            ("tags", "array"),
            ("extra", "int | string"),
            (OTHERS, "object"),
        ];
        let fields = fields.map(|(name, kind)| (name.into(), kind.into(), LogicalType::Unknown));
        let path = ["tienda".to_owned(), "gente".to_owned()];
        let found = table(
            &path,
            Some("collection"),
            fields.into(),
            SessionState::Ready,
        );
        found.unwrap()
    }

    fn place(name: &str) -> usize {
        let table = people();
        table.columns.iter().position(|c| c.name == name).unwrap()
    }

    fn new(text: &str) -> NewValue {
        NewValue::Text(text.into())
    }

    fn document(fields: &[(&str, Value)]) -> Value {
        let fields = fields.iter().cloned();
        Value::Document(
            fields
                .map(|(name, value)| (name.to_owned(), value))
                .collect(),
        )
    }

    /// El cambio de un campo, sin lo que llevan todos.
    fn change(name: &str, before: Value, after: NewValue) -> Result<String, String> {
        let at = place(name);
        let change = Change::Update {
            key: vec![(0, Value::Int(1))],
            before: vec![(at, before)],
            after: vec![(at, after)],
        };
        let text = MongoChanges.statement(&people(), &change)?;
        assert!(parse::parse(&text).is_ok(), "{text}");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let start = "db.getSiblingDB(\"tienda\").gente.updateOne(";
        let text = text.strip_prefix(start).unwrap();
        let text = text.strip_suffix(")").unwrap();
        Ok(text.replace("{ _id: 1, ", "{ "))
    }

    #[test]
    fn values_keep_their_type() {
        let same = |name, before, after, expected: &str| {
            assert_eq!(change(name, before, new(after)).unwrap(), expected);
        };
        let text = |text: &str| Value::Text(text.into());
        same(
            "nombre",
            text("Ana"),
            "12",
            r#"{ nombre: "Ana" }, { $set: { nombre: "12" } }"#,
        );
        same(
            "edad",
            Value::Int(3),
            " 4 ",
            "{ edad: 3 }, { $set: { edad: 4 } }",
        );
        same(
            "visitas",
            Value::Int(3),
            "4",
            r#"{ visitas: 3 }, { $set: { visitas: Long("4") } }"#,
        );
        same(
            "peso",
            Value::Float(1.5),
            "2",
            "{ peso: 1.5 }, { $set: { peso: 2.0 } }",
        );
        same(
            "alta",
            Value::Missing,
            "2026-01-31",
            r#"{ alta: { $exists: false } }, { $set: { alta: ISODate("2026-01-31T00:00:00.000Z") } }"#,
        );
        // Con comillas cambia de tipo a propósito.
        same(
            "edad",
            Value::Int(3),
            "'tres'",
            r#"{ edad: 3 }, { $set: { edad: "tres" } }"#,
        );
        // Con varios tipos manda el del propio valor; si no lo hay, se deduce.
        same(
            "extra",
            text("a"),
            "5",
            r#"{ extra: "a" }, { $set: { extra: "5" } }"#,
        );
        same(
            "extra",
            Value::Null,
            "5",
            "{ extra: null }, { $set: { extra: 5 } }",
        );
        same(
            "extra",
            Value::Null,
            "a b",
            r#"{ extra: null }, { $set: { extra: "a b" } }"#,
        );
        let problem = change("edad", Value::Int(3), new("tres")).unwrap_err();
        assert!(problem.contains("un número"), "{problem}");
    }

    #[test]
    fn a_field_can_be_null_or_disappear() {
        let set = change("edad", Value::Int(3), NewValue::Null);
        assert_eq!(set.unwrap(), "{ edad: 3 }, { $set: { edad: null } }");
        let unset = change("edad", Value::Int(3), NewValue::Default);
        assert_eq!(unset.unwrap(), r#"{ edad: 3 }, { $unset: { edad: "" } }"#);
    }

    #[test]
    fn only_the_changed_part_of_a_document_is_written() {
        let home = document(&[
            ("calle", Value::Text("Mar".into())),
            ("numero", Value::Int(3)),
        ]);
        let changed = |text: &str| {
            let text = change("direccion", home.clone(), new(text)).unwrap();
            text.split_once("}, ").unwrap().1.to_owned()
        };
        let calle = r#"calle: "Mar""#;
        let partial = changed(&format!("{{ {calle}, numero: 4, piso: 2 }}"));
        let set = r#"{ $set: { "direccion.numero": 4, "direccion.piso": 2 } }"#;
        assert!(partial.ends_with(set), "{partial}");
        let gone = changed("{ numero: 3 }");
        assert!(
            gone.ends_with(r#"{ $unset: { "direccion.calle": "" } }"#),
            "{gone}"
        );
        // En otro orden es otro documento.
        let whole = changed(&format!("{{ numero: 3, {calle} }}"));
        assert!(whole.contains("$set: { direccion: { numero: 3"), "{whole}");
        let list = Value::List(vec![Value::Int(1), Value::Int(2)]);
        let set = |text| change("tags", list.clone(), new(text)).unwrap();
        assert!(set("[1, 2, 3]").ends_with(r#"{ $set: { "tags.2": 3 } }"#));
        assert!(set("[2]").ends_with("{ $set: { tags: [2] } }"));
    }

    #[test]
    fn fields_without_a_column_are_written_together() {
        let before = document(&[("a", Value::Int(1)), ("b", Value::Int(2))]);
        let text = change(OTHERS, before, new("{ b: 3, c: 'x' }")).unwrap();
        let expected = r#"{ a: 1, b: 2, c: { $exists: false } }, { $set: { b: 3, c: "x" }, $unset: { a: "" } }"#;
        assert_eq!(text, expected);
        let wrong = |text| change(OTHERS, Value::Missing, new(text)).unwrap_err();
        assert!(wrong("{ edad: 3 }").contains("su propia columna"));
        assert!(wrong("{ 'a.b': 3 }").contains("replaceOne"));
        assert!(wrong("3").contains("campos"));
    }

    #[test]
    fn documents_are_added_and_deleted() {
        let values = vec![
            (place("nombre"), new("Ana")),
            (place(OTHERS), new("{ alta: true }")),
        ];
        let add = MongoChanges.statement(&people(), &Change::Insert { values });
        assert!(add.unwrap_err().contains("alta"));
        let values = vec![
            (place("nombre"), new("Ana")),
            (place(OTHERS), new("{ zona: 1 }")),
        ];
        let add = MongoChanges
            .statement(&people(), &Change::Insert { values })
            .unwrap();
        let expected = r#"db.getSiblingDB("tienda").gente.insertOne({ nombre: "Ana", zona: 1 })"#;
        assert_eq!(add, expected);
        let delete = Change::Delete {
            key: vec![(0, Value::Int(1))],
            before: vec![
                (0, Value::Int(1)),
                (place("nombre"), Value::Text("Ana".into())),
                (place("edad"), Value::Missing),
            ],
        };
        let delete = MongoChanges.statement(&people(), &delete).unwrap();
        let expected = r#"db.getSiblingDB("tienda").gente.deleteOne({ _id: 1, nombre: "Ana" })"#;
        assert_eq!(delete, expected);
    }

    #[test]
    fn imported_documents_have_an_identifier() {
        let fields = |fields: &[(&'static str, &str)], nested| {
            let fields: Vec<_> = fields.iter().map(|(n, v)| (*n, (*v).to_owned())).collect();
            MongoChanges.document(&fields, nested)
        };
        let new = fields(&[("a.b", "1"), ("c", "2"), ("a.d", "3")], true).unwrap();
        assert!(new.id.starts_with("ObjectId("), "{}", new.id);
        let expected = format!("{{ _id: {}, a: {{ b: 1, d: 3 }}, c: 2 }}", new.id);
        assert_eq!(new.text, expected);
        let new = fields(&[("c", "2"), ("_id", "7")], false).unwrap();
        assert_eq!(
            (new.id.as_str(), new.text.as_str()),
            ("7", "{ c: 2, _id: 7 }")
        );
        assert!(fields(&[("a", "1"), ("a.b", "2")], true).is_err());
    }

    #[test]
    fn json_keeps_the_types() {
        for shell in [
            r#"{ _id: ObjectId("65a000000000000000000001"), n: 2.0, l: 5000000000, d: Decimal128("1.10") }"#,
            r#"[ISODate("2026-01-02T03:04:05Z"), UUID("00112233-4455-6677-8899-aabbccddeeff"), /a\/b/i]"#,
            r#"[BinData(0, "AAE="), BinData(128, "AA=="), Timestamp(1, 2), MinKey(), null, NaN, "ñ\n"]"#,
        ] {
            let bson = read(shell).unwrap();
            let text = crate::values::shell(&bson);
            let back = MongoChanges.read(FieldKind::Json, &json(&bson)).unwrap();
            assert_eq!(back, text);
        }
    }
}
