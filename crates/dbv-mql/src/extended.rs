//! JSON extendido: cómo escriben `mongoexport` y Compass los tipos que JSON no tiene.
//!
//! Todo JSON se puede leer con [`parse::value`](crate::parse::value). Aquí se convierten los
//! documentos como `{"$oid": "…"}` en el valor que representan.

use crate::{
    dates, parse,
    value::{Document, Node, Value, get},
};

/// Lee un valor de un archivo JSON.
pub fn read(json: &str) -> Result<Value, String> {
    let value = parse::value(json).map_err(|problem| problem.message)?;
    convert(value)
}

fn convert(value: Value) -> Result<Value, String> {
    let node = |node: Node| convert(node.value).map(Node::from);
    Ok(match value {
        Value::List(items) => Value::List(items.into_iter().map(node).collect::<Result<_, _>>()?),
        Value::Document(fields) => match special(&fields)? {
            Some(value) => value,
            None => {
                let fields = fields
                    .into_iter()
                    .map(|(key, value)| Ok((key, node(value)?)));
                Value::Document(fields.collect::<Result<_, String>>()?)
            }
        },
        other => other,
    })
}

/// El valor que representa un documento, si no es uno normal.
fn special(fields: &Document) -> Result<Option<Value>, String> {
    let Some((name, Node { value, .. })) = fields.first() else {
        return Ok(None);
    };
    let text = |document: &Document, name: &str| match get(document, name) {
        Some(Node {
            value: Value::Text(text),
            ..
        }) => Some(text.clone()),
        _ => None,
    };
    let call = parse::build;
    let alone = fields.len() == 1;
    let found = match (name.text.as_str(), value) {
        ("$oid", value) if alone => call("ObjectId", vec![value.clone()]),
        ("$uuid", value) if alone => call("UUID", vec![value.clone()]),
        ("$numberInt", value) if alone => call("NumberInt", vec![value.clone()]),
        ("$numberLong", value) if alone => call("NumberLong", vec![value.clone()]),
        ("$numberDecimal", value) if alone => call("NumberDecimal", vec![value.clone()]),
        ("$numberDouble", Value::Text(text)) if alone => match text.parse() {
            Ok(number) => Some(Value::Double(number)),
            Err(_) => None,
        },
        ("$date", Value::Text(text)) if alone => dates::parse(text).map(Value::Date),
        ("$date", value) if alone => match convert(value.clone())? {
            Value::Int(millis) => Some(Value::Date(millis.into())),
            Value::Long(millis) => Some(Value::Date(millis)),
            _ => None,
        },
        ("$symbol", Value::Text(text)) if alone => Some(Value::Text(text.clone())),
        ("$code", Value::Text(code)) if alone => Some(Value::Code(code.clone())),
        ("$undefined", _) if alone => Some(Value::Null),
        ("$minKey", _) if alone => Some(Value::MinKey),
        ("$maxKey", _) if alone => Some(Value::MaxKey),
        ("$timestamp", Value::Document(parts)) if alone => {
            let part = |name| get(parts, name).map(|node| node.value.clone());
            match (part("t"), part("i")) {
                (Some(time), Some(increment)) => call("Timestamp", vec![time, increment]),
                _ => None,
            }
        }
        ("$regularExpression", Value::Document(parts)) if alone => {
            match (text(parts, "pattern"), text(parts, "options")) {
                (Some(pattern), options) => call(
                    "RegExp",
                    vec![
                        Value::Text(pattern),
                        Value::Text(options.unwrap_or_default()),
                    ],
                ),
                _ => None,
            }
        }
        ("$binary", Value::Document(parts)) if alone => {
            binary(text(parts, "base64"), text(parts, "subType"))
        }
        // Así lo escribían las versiones antiguas.
        ("$binary", Value::Text(content)) => binary(Some(content.clone()), text(fields, "$type")),
        // Un documento normal puede empezar por otro nombre con `$`, como `$ref`.
        _ => return Ok(None),
    };
    let wrong = || format!("El valor de «{}» no se entiende.", name.text);
    found.map(Some).ok_or_else(wrong)
}

fn binary(content: Option<String>, subtype: Option<String>) -> Option<Value> {
    let subtype = i32::from_str_radix(&subtype?, 16).ok()?;
    parse::build("BinData", vec![Value::Int(subtype), Value::Text(content?)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_survive() {
        let same = |json: &str, shell: &str| {
            let strip = |value: Value| format!("{:?}", value_only(value));
            assert_eq!(
                strip(read(json).unwrap()),
                strip(parse::value(shell).unwrap()),
                "{json}"
            );
        };
        for (json, shell) in [
            (
                r#"{"$oid": "65a000000000000000000001"}"#,
                "ObjectId('65a000000000000000000001')",
            ),
            (
                r#"{"$date": "2026-01-02T03:04:05Z"}"#,
                "ISODate('2026-01-02T03:04:05Z')",
            ),
            (
                r#"{"$date": {"$numberLong": "-1000"}}"#,
                "ISODate('1969-12-31T23:59:59Z')",
            ),
            (r#"{"$numberLong": "5"}"#, "NumberLong('5')"),
            (r#"{"$numberDouble": "5"}"#, "5.0"),
            (r#"{"$numberDouble": "-Infinity"}"#, "-Infinity"),
            (r#"{"$numberDecimal": "1.10"}"#, "NumberDecimal('1.10')"),
            (
                r#"{"$binary": {"base64": "AAE=", "subType": "04"}}"#,
                "BinData(4, 'AAE=')",
            ),
            (
                r#"{"$binary": "AAE=", "$type": "80"}"#,
                "BinData(128, 'AAE=')",
            ),
            (r#"{"$timestamp": {"t": 1, "i": 2}}"#, "Timestamp(1, 2)"),
            (
                r#"{"$regularExpression": {"pattern": "a/b", "options": "i"}}"#,
                "/a\\/b/i",
            ),
            (
                r#"{"a": [{"$minKey": 1}, -3, 1e3]}"#,
                "{a: [MinKey(), -3, 1e3]}",
            ),
            (r#"{"$ref": "x", "$id": 1}"#, "{$ref: 'x', $id: 1}"),
            (r#""\u00f1\ud83d\ude00\/""#, "'ñ😀/'"),
        ] {
            same(json, shell);
        }
    }

    #[test]
    fn what_is_wrong_is_told() {
        let problem = read(r#"{"a": {"$oid": "nada"}}"#).unwrap_err();
        assert!(problem.contains("$oid"), "{problem}");
        assert!(read(r#"{"$date": "ayer"}"#).is_err());
    }

    /// Sin los sitios, que no tienen por qué coincidir.
    fn value_only(value: Value) -> Value {
        let node = |node: Node| Node::from(value_only(node.value));
        match value {
            Value::List(items) => Value::List(items.into_iter().map(node).collect()),
            Value::Document(fields) => {
                let fields = fields.into_iter();
                let fields = fields.map(|(key, value)| crate::value::field(&key.text, node(value)));
                Value::Document(fields.collect())
            }
            other => other,
        }
    }
}
