use dbv_core::value::{Column, ColumnOrigin, LogicalType, TemporalKind, Value};
use mysql_async::consts::{ColumnFlags, ColumnType};

/// Juego de caracteres de las columnas que no contienen texto.
const BINARY: u16 = 63;

pub(crate) fn column(column: &mysql_async::Column) -> Column {
    let (native_type, logical_type) = describe(column);
    let origin = (!column.org_table_ref().is_empty()).then(|| ColumnOrigin {
        table: vec![
            column.schema_str().into_owned(),
            column.org_table_str().into_owned(),
        ],
        column: column.org_name_str().into_owned(),
    });
    Column {
        name: column.name_str().into_owned(),
        native_type,
        logical_type,
        nullable: Some(!column.flags().contains(ColumnFlags::NOT_NULL_FLAG)),
        origin,
    }
}

fn describe(column: &mysql_async::Column) -> (String, LogicalType) {
    use ColumnType as T;
    let flags = column.flags();
    let binary = column.character_set() == BINARY;
    let text = |binary_name: &str, text_name: &str| match binary {
        true => (binary_name.to_owned(), LogicalType::Bytes),
        false => (text_name.to_owned(), LogicalType::Text),
    };
    let integer = |name: &str| {
        let unsigned = flags.contains(ColumnFlags::UNSIGNED_FLAG);
        let suffix = if unsigned { " unsigned" } else { "" };
        (format!("{name}{suffix}"), LogicalType::Integer)
    };
    let temporal = |name: &str, kind| (name.to_owned(), LogicalType::Temporal(kind));
    match column.column_type() {
        _ if flags.contains(ColumnFlags::ENUM_FLAG) => ("enum".into(), LogicalType::Text),
        _ if flags.contains(ColumnFlags::SET_FLAG) => ("set".into(), LogicalType::Text),
        T::MYSQL_TYPE_TINY => integer("tinyint"),
        T::MYSQL_TYPE_SHORT => integer("smallint"),
        T::MYSQL_TYPE_INT24 => integer("mediumint"),
        T::MYSQL_TYPE_LONG => integer("int"),
        T::MYSQL_TYPE_LONGLONG => integer("bigint"),
        T::MYSQL_TYPE_YEAR => ("year".into(), LogicalType::Integer),
        T::MYSQL_TYPE_BIT => ("bit".into(), LogicalType::Integer),
        T::MYSQL_TYPE_DECIMAL | T::MYSQL_TYPE_NEWDECIMAL => {
            ("decimal".into(), LogicalType::Decimal)
        }
        T::MYSQL_TYPE_FLOAT => ("float".into(), LogicalType::Float),
        T::MYSQL_TYPE_DOUBLE => ("double".into(), LogicalType::Float),
        T::MYSQL_TYPE_DATE | T::MYSQL_TYPE_NEWDATE => temporal("date", TemporalKind::Date),
        T::MYSQL_TYPE_TIME | T::MYSQL_TYPE_TIME2 => temporal("time", TemporalKind::Time),
        T::MYSQL_TYPE_DATETIME | T::MYSQL_TYPE_DATETIME2 => {
            temporal("datetime", TemporalKind::DateTime)
        }
        // Llega en la zona horaria de la sesión, sin indicarla.
        T::MYSQL_TYPE_TIMESTAMP | T::MYSQL_TYPE_TIMESTAMP2 => {
            temporal("timestamp", TemporalKind::DateTime)
        }
        T::MYSQL_TYPE_JSON => ("json".into(), LogicalType::Json),
        T::MYSQL_TYPE_GEOMETRY => ("geometry".into(), LogicalType::Bytes),
        T::MYSQL_TYPE_VECTOR => ("vector".into(), LogicalType::Bytes),
        T::MYSQL_TYPE_STRING => text("binary", "char"),
        T::MYSQL_TYPE_VARCHAR | T::MYSQL_TYPE_VAR_STRING => text("varbinary", "varchar"),
        T::MYSQL_TYPE_TINY_BLOB
        | T::MYSQL_TYPE_BLOB
        | T::MYSQL_TYPE_MEDIUM_BLOB
        | T::MYSQL_TYPE_LONG_BLOB => text("blob", "text"),
        _ => ("unknown".into(), LogicalType::Unknown),
    }
}

/// Familia de un tipo según su nombre en el catálogo.
pub(crate) fn logical_type(data_type: &str) -> LogicalType {
    match data_type {
        "tinyint" | "smallint" | "mediumint" | "int" | "bigint" | "year" | "bit" => {
            LogicalType::Integer
        }
        "decimal" => LogicalType::Decimal,
        "float" | "double" => LogicalType::Float,
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set" => {
            LogicalType::Text
        }
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "geometry"
        | "vector" => LogicalType::Bytes,
        "date" => LogicalType::Temporal(TemporalKind::Date),
        "time" => LogicalType::Temporal(TemporalKind::Time),
        "datetime" | "timestamp" => LogicalType::Temporal(TemporalKind::DateTime),
        "json" => LogicalType::Json,
        _ => LogicalType::Unknown,
    }
}

/// Interpreta un valor del protocolo de texto. Lo que no encaje se conserva tal cual.
pub(crate) fn parse(column: &Column, value: mysql_async::Value) -> Value {
    let bytes = match value {
        mysql_async::Value::NULL => return Value::Null,
        mysql_async::Value::Bytes(bytes) => bytes,
        other => return native(column, other.as_sql(true)),
    };
    if column.logical_type == LogicalType::Bytes {
        return Value::Bytes(bytes);
    }
    if column.native_type == "bit" && bytes.len() <= 8 {
        let bits = bytes
            .iter()
            .fold(0, |bits, byte| bits << 8 | u64::from(*byte));
        return Value::UInt(bits);
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => return Value::Bytes(error.into_bytes()),
    };
    match column.logical_type {
        LogicalType::Integer if column.native_type.ends_with("unsigned") => match text.parse() {
            Ok(number) => Value::UInt(number),
            Err(_) => native(column, text),
        },
        LogicalType::Integer => match text.parse() {
            Ok(number) => Value::Int(number),
            Err(_) => native(column, text),
        },
        LogicalType::Float => match text.parse() {
            Ok(number) => Value::Float(number),
            Err(_) => native(column, text),
        },
        LogicalType::Decimal => Value::Decimal(text),
        LogicalType::Text => Value::Text(text),
        LogicalType::Json => Value::Json(text),
        LogicalType::Temporal(kind) => Value::Temporal { kind, text },
        _ => native(column, text),
    }
}

fn native(column: &Column, text: String) -> Value {
    Value::Native {
        type_name: column.native_type.clone(),
        text,
    }
}
