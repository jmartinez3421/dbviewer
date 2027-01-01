//! Valores de MongoDB: los que llegan, los que se envían y cómo se escriben.

use dbv_core::value::{LogicalType, TemporalKind, Value};
use dbv_mql::{dates, value as mql, write};
use mongodb::bson::{
    Binary, Bson, DateTime, Decimal128, Document, JavaScriptCodeWithScope, RawArray, RawBsonRef,
    RawDocument, Regex, Timestamp, oid::ObjectId, spec::BinarySubtype,
};

/// Cómo llama MongoDB a cada tipo en `$type`.
pub(crate) fn type_name(value: &RawBsonRef<'_>) -> &'static str {
    match value {
        RawBsonRef::Double(_) => "double",
        RawBsonRef::String(_) => "string",
        RawBsonRef::Array(_) => "array",
        RawBsonRef::Document(_) => "object",
        RawBsonRef::Boolean(_) => "bool",
        RawBsonRef::Null => "null",
        RawBsonRef::RegularExpression(_) => "regex",
        RawBsonRef::JavaScriptCode(_) => "javascript",
        RawBsonRef::JavaScriptCodeWithScope(_) => "javascriptWithScope",
        RawBsonRef::Int32(_) => "int",
        RawBsonRef::Int64(_) => "long",
        RawBsonRef::Timestamp(_) => "timestamp",
        RawBsonRef::Binary(_) => "binData",
        RawBsonRef::ObjectId(_) => "objectId",
        RawBsonRef::DateTime(_) => "date",
        RawBsonRef::Symbol(_) => "symbol",
        RawBsonRef::Decimal128(_) => "decimal",
        RawBsonRef::Undefined => "undefined",
        RawBsonRef::MaxKey => "maxKey",
        RawBsonRef::MinKey => "minKey",
        RawBsonRef::DbPointer(_) => "dbPointer",
    }
}

/// La familia de unos valores que pueden ser de varios tipos.
pub(crate) fn logical_type(types: &[&str]) -> LogicalType {
    let one = |name: &str| match name {
        "bool" => LogicalType::Bool,
        "int" | "long" => LogicalType::Integer,
        "double" => LogicalType::Float,
        "decimal" => LogicalType::Decimal,
        "string" | "symbol" => LogicalType::Text,
        "binData" => LogicalType::Bytes,
        "date" => LogicalType::Temporal(TemporalKind::DateTimeZoned),
        "array" => LogicalType::List,
        "object" => LogicalType::Document,
        _ => LogicalType::Unknown,
    };
    let mut families = types
        .iter()
        .filter(|name| **name != "null")
        .map(|name| one(name));
    let Some(first) = families.next() else {
        return LogicalType::Unknown;
    };
    let number = |kind| {
        use LogicalType::{Decimal, Float, Integer};
        matches!(kind, Integer | Float | Decimal)
    };
    families.fold(first, |all, next| match all == next {
        true => all,
        false if number(all) && number(next) => LogicalType::Float,
        false => LogicalType::Unknown,
    })
}

pub(crate) fn read(value: RawBsonRef<'_>) -> Value {
    let native = |type_name: &str, text: String| Value::Native {
        type_name: type_name.to_owned(),
        text,
    };
    match value {
        RawBsonRef::Null => Value::Null,
        RawBsonRef::Boolean(x) => Value::Bool(x),
        RawBsonRef::Int32(x) => Value::Int(x.into()),
        RawBsonRef::Int64(x) => Value::Int(x),
        RawBsonRef::Double(x) => Value::Float(x),
        RawBsonRef::Decimal128(x) => Value::Decimal(x.to_string()),
        RawBsonRef::String(x) | RawBsonRef::Symbol(x) => Value::Text(x.to_owned()),
        RawBsonRef::DateTime(date) => match dates::write(date.timestamp_millis()) {
            Some(text) => Value::Temporal {
                kind: TemporalKind::DateTimeZoned,
                text,
            },
            None => native("date", date.timestamp_millis().to_string()),
        },
        RawBsonRef::Binary(x) => match (x.subtype, uuid(x.bytes)) {
            (BinarySubtype::Uuid, Some(text)) => native("uuid", text),
            (BinarySubtype::Generic, _) => Value::Bytes(x.bytes.to_vec()),
            // Así se conserva su clase.
            _ => native("binData", bin_data(x.subtype, x.bytes)),
        },
        RawBsonRef::Array(items) => Value::List(list(items)),
        RawBsonRef::Document(fields) => Value::Document(document(fields)),
        RawBsonRef::ObjectId(id) => native("objectId", id.to_hex()),
        other => {
            let text = Bson::try_from(other).map_or_else(|error| error.to_string(), |x| shell(&x));
            native(type_name(&other), text)
        }
    }
}

fn list(items: &RawArray) -> Vec<Value> {
    items.into_iter().map_while(Result::ok).map(read).collect()
}

pub(crate) fn document(fields: &RawDocument) -> Vec<(String, Value)> {
    fields
        .into_iter()
        .map_while(Result::ok)
        .map(|(name, value)| (name.as_str().to_owned(), read(value)))
        .collect()
}

fn bin_data(subtype: BinarySubtype, bytes: &[u8]) -> String {
    let (subtype, content) = (u8::from(subtype), write::base64(bytes));
    format!("BinData({subtype}, \"{content}\")")
}

fn uuid(bytes: &[u8]) -> Option<String> {
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let parts = [0..8, 8..12, 12..16, 16..20, 20..32];
    (bytes.len() == 16).then(|| parts.map(|part| &hex[part]).join("-"))
}

/// Lo que se ha escrito en una orden, para enviarlo.
pub(crate) fn send(fields: mql::Document) -> Document {
    fields
        .into_iter()
        .map(|(key, node)| (key.text, send_value(node.value)))
        .collect()
}

pub(crate) fn send_value(value: mql::Value) -> Bson {
    match value {
        mql::Value::Null => Bson::Null,
        mql::Value::Bool(x) => Bson::Boolean(x),
        mql::Value::Int(x) => Bson::Int32(x),
        mql::Value::Long(x) => Bson::Int64(x),
        mql::Value::Double(x) => Bson::Double(x),
        // Ya se comprobó al leer la orden.
        mql::Value::Decimal(x) => match x.parse::<Decimal128>() {
            Ok(x) => Bson::Decimal128(x),
            Err(_) => Bson::String(x),
        },
        mql::Value::Text(x) => Bson::String(x),
        mql::Value::Date(millis) => Bson::DateTime(DateTime::from_millis(millis)),
        mql::Value::ObjectId(bytes) => Bson::ObjectId(ObjectId::from_bytes(bytes)),
        mql::Value::Regex { pattern, options } => regex(&pattern, options),
        mql::Value::Binary { subtype, bytes } => Bson::Binary(Binary {
            subtype: subtype.into(),
            bytes,
        }),
        mql::Value::Timestamp { time, increment } => Bson::Timestamp(Timestamp { time, increment }),
        mql::Value::Code(code) => Bson::JavaScriptCode(code),
        mql::Value::MinKey => Bson::MinKey,
        mql::Value::MaxKey => Bson::MaxKey,
        mql::Value::List(items) => {
            let items = items.into_iter().map(|node| send_value(node.value));
            Bson::Array(items.collect())
        }
        mql::Value::Document(fields) => Bson::Document(send(fields)),
    }
}

fn regex(pattern: &str, options: String) -> Bson {
    // El servidor las quiere en orden.
    let mut options: Vec<char> = options.chars().collect();
    options.sort_unstable();
    let options: String = options.into_iter().collect();
    match (pattern.try_into(), options.try_into()) {
        (Ok(pattern), Ok(options)) => Bson::RegularExpression(Regex { pattern, options }),
        // Solo falla si lleva un carácter nulo.
        _ => Bson::String(pattern.to_owned()),
    }
}

/// Un valor como se escribe en una orden.
pub(crate) fn shell(value: &Bson) -> String {
    match value {
        Bson::Null => "null".into(),
        Bson::Undefined => "undefined".into(),
        Bson::Boolean(x) => x.to_string(),
        Bson::Int32(x) => x.to_string(),
        Bson::Int64(x) => format!("Long(\"{x}\")"),
        Bson::Double(x) if x.is_nan() => "NaN".into(),
        Bson::Double(x) if x.is_infinite() && *x > 0.0 => "Infinity".into(),
        Bson::Double(x) if x.is_infinite() => "-Infinity".into(),
        // Sin los decimales se leería como un entero.
        Bson::Double(x) if x.fract() == 0.0 => format!("{x:.1}"),
        Bson::Double(x) => x.to_string(),
        Bson::Decimal128(x) => format!("Decimal128(\"{x}\")"),
        Bson::String(x) | Bson::Symbol(x) => write::text(x),
        Bson::ObjectId(id) => format!("ObjectId(\"{id}\")"),
        Bson::DateTime(date) => match dates::write(date.timestamp_millis()) {
            Some(text) => format!("ISODate(\"{text}\")"),
            None => format!("new Date({})", date.timestamp_millis()),
        },
        Bson::RegularExpression(regex) => {
            let pattern = regex.pattern.as_str().replace('/', "\\/");
            format!("/{pattern}/{}", regex.options.as_str())
        }
        Bson::Timestamp(x) => format!("Timestamp({}, {})", x.time, x.increment),
        Bson::MinKey => "MinKey()".into(),
        Bson::MaxKey => "MaxKey()".into(),
        Bson::JavaScriptCode(code) => format!("Code({})", write::text(code)),
        // Estos dos no se pueden volver a leer.
        Bson::JavaScriptCodeWithScope(JavaScriptCodeWithScope { code, scope }) => {
            format!("Code({}, {})", write::text(code), shell_document(scope))
        }
        Bson::DbPointer(_) => "DBPointer()".into(),
        Bson::Binary(x) => match (x.subtype, uuid(&x.bytes)) {
            (BinarySubtype::Uuid, Some(text)) => format!("UUID(\"{text}\")"),
            _ => bin_data(x.subtype, &x.bytes),
        },
        Bson::Array(items) => {
            let items: Vec<_> = items.iter().map(shell).collect();
            format!("[{}]", items.join(", "))
        }
        Bson::Document(fields) => shell_document(fields),
    }
}

pub(crate) fn shell_document(fields: &Document) -> String {
    if fields.is_empty() {
        return "{}".into();
    }
    let fields: Vec<_> = fields
        .iter()
        .map(|(name, value)| format!("{}: {}", write::key(name), shell(value)))
        .collect();
    format!("{{ {} }}", fields.join(", "))
}
