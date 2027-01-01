use dbv_core::value::{LogicalType, TemporalKind, Value};
use tokio_postgres::types::{Kind, Type};

pub(crate) fn logical_type(ty: &Type) -> LogicalType {
    match *ty {
        Type::BOOL => LogicalType::Bool,
        Type::INT2 | Type::INT4 | Type::INT8 | Type::OID => LogicalType::Integer,
        Type::NUMERIC => LogicalType::Decimal,
        Type::FLOAT4 | Type::FLOAT8 => LogicalType::Float,
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => LogicalType::Text,
        Type::BYTEA => LogicalType::Bytes,
        Type::JSON | Type::JSONB => LogicalType::Json,
        Type::DATE => LogicalType::Temporal(TemporalKind::Date),
        Type::TIME | Type::TIMETZ => LogicalType::Temporal(TemporalKind::Time),
        Type::TIMESTAMP => LogicalType::Temporal(TemporalKind::DateTime),
        Type::TIMESTAMPTZ => LogicalType::Temporal(TemporalKind::DateTimeZoned),
        Type::INTERVAL => LogicalType::Temporal(TemporalKind::Interval),
        _ => match ty.kind() {
            Kind::Enum(_) => LogicalType::Text,
            Kind::Array(_) => LogicalType::List,
            Kind::Domain(base) => logical_type(base),
            _ if ty.name() == "citext" => LogicalType::Text,
            _ => LogicalType::Unknown,
        },
    }
}

/// Interpreta el texto del servidor. Lo que no encaje se conserva tal cual.
pub(crate) fn parse(logical_type: LogicalType, native_type: &str, text: &str) -> Value {
    let parsed = match logical_type {
        LogicalType::Bool => match text {
            "t" => Some(Value::Bool(true)),
            "f" => Some(Value::Bool(false)),
            _ => None,
        },
        LogicalType::Integer => text.parse().ok().map(Value::Int),
        LogicalType::Float => text.parse().ok().map(Value::Float),
        LogicalType::Decimal => Some(Value::Decimal(text.into())),
        LogicalType::Text => Some(Value::Text(text.into())),
        LogicalType::Json => Some(Value::Json(text.into())),
        LogicalType::Bytes => parse_hex(text).map(Value::Bytes),
        LogicalType::Temporal(kind) => Some(Value::Temporal {
            kind,
            text: text.into(),
        }),
        LogicalType::List | LogicalType::Document | LogicalType::Unknown => None,
    };
    parsed.unwrap_or_else(|| Value::Native {
        type_name: native_type.into(),
        text: text.into(),
    })
}

fn parse_hex(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
    let pairs = text.strip_prefix(r"\x")?.as_bytes().chunks(2);
    pairs
        .map(|pair| match *pair {
            [high, low] => Some(digit(high)? << 4 | digit(low)?),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unexpected_text_is_kept_as_is() {
        let cases = [
            (LogicalType::Bytes, r"abc\000"),
            (LogicalType::Bytes, r"\x0"),
            (LogicalType::Integer, "uno"),
        ];
        for (logical_type, text) in cases {
            let native = Value::Native {
                type_name: "t".into(),
                text: text.into(),
            };
            assert_eq!(parse(logical_type, "t", text), native);
        }
    }
}
