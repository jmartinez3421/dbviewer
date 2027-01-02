use dbv_core::value::{Column, LogicalType, TemporalKind, Value};
use mssql_tds::{
    datatypes::{
        column_values::{ColumnValues, SqlDateTime2, SqlTime},
        sql_string::{EncodingType, SqlString},
        sqldatatypes::TdsDataType,
    },
    query::metadata::ColumnMetadata,
};

pub(crate) fn column(metadata: &ColumnMetadata) -> Column {
    let native_type = native_type(metadata);
    Column {
        name: metadata.column_name.clone(),
        native_type: native_type.to_owned(),
        logical_type: logical_type(native_type),
        nullable: Some(metadata.is_nullable()),
        origin: None,
    }
}

fn native_type(metadata: &ColumnMetadata) -> &'static str {
    use TdsDataType as T;
    /// Número con el que el protocolo distingue `rowversion` de `binary(8)`.
    const ROWVERSION: u32 = 80;
    let length = metadata.type_info.length;
    match metadata.data_type {
        T::IntN => match length {
            1 => "tinyint",
            2 => "smallint",
            4 => "int",
            _ => "bigint",
        },
        T::Int1 => "tinyint",
        T::Int2 => "smallint",
        T::Int4 => "int",
        T::Int8 => "bigint",
        T::Bit | T::BitN => "bit",
        T::Decimal | T::DecimalN => "decimal",
        T::Numeric | T::NumericN => "numeric",
        T::MoneyN if length == 4 => "smallmoney",
        T::Money | T::MoneyN => "money",
        T::Money4 => "smallmoney",
        T::FltN if length == 4 => "real",
        T::Flt4 => "real",
        T::Flt8 | T::FltN => "float",
        T::DateTimeN if length == 4 => "smalldatetime",
        T::DateTim4 => "smalldatetime",
        T::DateTime | T::DateTimeN => "datetime",
        T::DateN => "date",
        T::TimeN => "time",
        T::DateTime2N => "datetime2",
        T::DateTimeOffsetN => "datetimeoffset",
        T::Guid => "uniqueidentifier",
        T::BigBinary | T::BigVarBinary if metadata.user_type == ROWVERSION => "rowversion",
        T::Binary | T::BigBinary => "binary",
        T::VarBinary | T::BigVarBinary => "varbinary",
        T::Char | T::BigChar => "char",
        T::VarChar | T::BigVarChar => "varchar",
        T::NChar => "nchar",
        T::NVarChar => "nvarchar",
        T::Text => "text",
        T::NText => "ntext",
        T::Image => "image",
        T::Xml => "xml",
        T::Json => "json",
        T::Vector => "vector",
        T::SsVariant => "sql_variant",
        // `geometry`, `geography`, `hierarchyid` o uno propio.
        T::Udt => "udt",
        _ => "unknown",
    }
}

/// Familia de un tipo según su nombre.
pub(crate) fn logical_type(name: &str) -> LogicalType {
    match name {
        "bit" => LogicalType::Bool,
        "tinyint" | "smallint" | "int" | "bigint" => LogicalType::Integer,
        "decimal" | "numeric" | "money" | "smallmoney" => LogicalType::Decimal,
        "real" | "float" => LogicalType::Float,
        "char" | "varchar" | "nchar" | "nvarchar" | "text" | "ntext" | "xml"
        | "uniqueidentifier" => LogicalType::Text,
        "binary" | "varbinary" | "image" | "rowversion" | "timestamp" | "udt" => LogicalType::Bytes,
        "date" => LogicalType::Temporal(TemporalKind::Date),
        "time" => LogicalType::Temporal(TemporalKind::Time),
        "datetime" | "datetime2" | "smalldatetime" => LogicalType::Temporal(TemporalKind::DateTime),
        "datetimeoffset" => LogicalType::Temporal(TemporalKind::DateTimeZoned),
        "json" => LogicalType::Json,
        _ => LogicalType::Unknown,
    }
}

/// Días desde el 1 de enero del año 1 hasta el de 1900, donde empieza a contar `datetime`.
const DAYS_TO_1900: i64 = 693_595;

pub(crate) fn value(value: ColumnValues) -> Value {
    let temporal = |kind, text| Value::Temporal { kind, text };
    match value {
        ColumnValues::Null => Value::Null,
        ColumnValues::Bit(v) => Value::Bool(v),
        ColumnValues::TinyInt(v) => Value::Int(v.into()),
        ColumnValues::SmallInt(v) => Value::Int(v.into()),
        ColumnValues::Int(v) => Value::Int(v.into()),
        ColumnValues::BigInt(v) => Value::Int(v),
        // Con las cifras que tiene, no con las que salen al ampliarlo.
        ColumnValues::Real(v) => Value::Float(v.to_string().parse().unwrap_or(v.into())),
        ColumnValues::Float(v) => Value::Float(v),
        ColumnValues::Decimal(v) | ColumnValues::Numeric(v) => Value::Decimal(v.to_string()),
        ColumnValues::SmallMoney(v) => Value::Decimal(money(v.int_val.into())),
        ColumnValues::Money(v) => {
            let (high, low) = (i64::from(v.msb_part), i64::from(v.lsb_part as u32));
            Value::Decimal(money(high << 32 | low))
        }
        ColumnValues::String(v) => Value::Text(v.to_utf8_string()),
        ColumnValues::Xml(v) => {
            let bytes = match v.has_bom() {
                true => v.bytes[2..].to_vec(),
                false => v.bytes,
            };
            Value::Text(SqlString::new(bytes, EncodingType::Utf16).to_utf8_string())
        }
        ColumnValues::Json(v) => Value::Json(String::from_utf8_lossy(&v.bytes).into_owned()),
        ColumnValues::Bytes(v) => Value::Bytes(v),
        ColumnValues::Uuid(v) => Value::Text(v.to_string().to_uppercase()),
        ColumnValues::Vector(v) => {
            let numbers = v.as_f32().unwrap_or_default();
            let numbers: Vec<_> = numbers.iter().map(f32::to_string).collect();
            Value::Native {
                type_name: "vector".into(),
                text: format!("[{}]", numbers.join(",")),
            }
        }
        ColumnValues::Date(v) => temporal(TemporalKind::Date, date(v.get_days().into())),
        ColumnValues::Time(v) => temporal(TemporalKind::Time, time(&v)),
        ColumnValues::SmallDateTime(v) => {
            let day = date(DAYS_TO_1900 + i64::from(v.days));
            let text = format!("{day} {:02}:{:02}:00", v.time / 60, v.time % 60);
            temporal(TemporalKind::DateTime, text)
        }
        ColumnValues::DateTime(v) => {
            let day = date(DAYS_TO_1900 + i64::from(v.days));
            // Guarda tercios de centésima, que se enseñan redondeados.
            let thousandths = (u64::from(v.time) * 10 + 1) / 3;
            let clock = clock(thousandths * 1_000_000, 3);
            temporal(TemporalKind::DateTime, format!("{day} {clock}"))
        }
        ColumnValues::DateTime2(v) => temporal(TemporalKind::DateTime, datetime(&v, 0)),
        ColumnValues::DateTimeOffset(v) => {
            let (sign, offset) = match v.offset < 0 {
                true => ('-', -v.offset),
                false => ('+', v.offset),
            };
            let local = datetime(&v.datetime2, v.offset.into());
            let text = format!("{local} {sign}{:02}:{:02}", offset / 60, offset % 60);
            temporal(TemporalKind::DateTimeZoned, text)
        }
    }
}

fn money(value: i64) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let value = value.unsigned_abs();
    format!("{sign}{}.{:04}", value / 10_000, value % 10_000)
}

/// El instante viaja en la hora universal. `offset` son los minutos hasta la local.
fn datetime(value: &SqlDateTime2, offset: i64) -> String {
    const DAY: i64 = 86_400_000_000_000;
    let nanoseconds = nanoseconds(&value.time) as i64 + offset * 60_000_000_000;
    let day = date(i64::from(value.days) + nanoseconds.div_euclid(DAY));
    let clock = clock(nanoseconds.rem_euclid(DAY) as u64, value.time.scale);
    format!("{day} {clock}")
}

fn time(value: &SqlTime) -> String {
    clock(nanoseconds(value), value.scale)
}

/// A pesar de su nombre, el campo cuenta de cien en cien.
fn nanoseconds(value: &SqlTime) -> u64 {
    value.time_nanoseconds * 100
}

/// Una hora con las cifras decimales de su tipo.
fn clock(nanoseconds: u64, scale: u8) -> String {
    let seconds = nanoseconds / 1_000_000_000;
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    let text = format!("{hours:02}:{minutes:02}:{:02}", seconds % 60);
    match scale {
        0 => text,
        scale => {
            let fraction = format!("{:09}", nanoseconds % 1_000_000_000);
            format!("{text}.{}", &fraction[..usize::from(scale).min(9)])
        }
    }
}

/// Fecha del calendario gregoriano a tantos días del 1 de enero del año 1.
fn date(days: i64) -> String {
    // Con años que empiezan en marzo, el día bisiesto es el último.
    let days = days + 306;
    let era = days.div_euclid(146_097);
    let day = days.rem_euclid(146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let (month, next) = match month < 10 {
        true => (month + 3, 0),
        false => (month - 9, 1),
    };
    format!("{:04}-{month:02}-{day:02}", era * 400 + year + next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_follow_the_calendar() {
        for (days, text) in [
            (0, "0001-01-01"),
            (DAYS_TO_1900, "1900-01-01"),
            (730_178, "2000-02-29"),
            (730_179, "2000-03-01"),
            (3_652_058, "9999-12-31"),
        ] {
            assert_eq!(date(days), text);
        }
    }

    #[test]
    fn money_keeps_its_four_decimals() {
        assert_eq!(money(-5), "-0.0005");
        assert_eq!(money(i64::MIN), "-922337203685477.5808");
    }
}
