//! Valores independientes del motor.

use serde::{Deserialize, Serialize};

/// Un valor con propietario. Los decimales y los tipos desconocidos viajan como
/// texto exacto: nunca se convierten a coma flotante.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Decimal(String),
    Text(String),
    Bytes(Vec<u8>),
    Temporal {
        kind: TemporalKind,
        text: String,
    },
    /// JSON tal como lo entrega el motor, sin reordenar ni normalizar.
    Json(String),
    List(Vec<Value>),
    /// Registro o documento. Conserva el orden de los campos.
    Document(Vec<(String, Value)>),
    /// Valor recortado. El completo se pide aparte con `reference`, si existe.
    Large {
        preview: String,
        size: Option<u64>,
        reference: Option<String>,
    },
    /// Tipo que el conector no interpreta, en la representación del motor.
    Native {
        type_name: String,
        text: String,
    },
    /// El documento no tiene ese campo, que no es lo mismo que tenerlo nulo.
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TemporalKind {
    Date,
    Time,
    DateTime,
    DateTimeZoned,
    Interval,
}

impl Value {
    /// Memoria aproximada que ocupa, incluido el propio `Value`.
    pub fn byte_size(&self) -> usize {
        let heap = match self {
            Self::Null
            | Self::Missing
            | Self::Bool(_)
            | Self::Int(_)
            | Self::UInt(_)
            | Self::Float(_) => 0,
            Self::Decimal(s) | Self::Text(s) | Self::Json(s) => s.len(),
            Self::Temporal { text, .. } => text.len(),
            Self::Bytes(b) => b.len(),
            Self::List(items) => items.iter().map(Self::byte_size).sum(),
            Self::Document(fields) => fields
                .iter()
                .map(|(name, value)| size_of::<String>() + name.len() + value.byte_size())
                .sum(),
            Self::Large {
                preview, reference, ..
            } => preview.len() + reference.as_ref().map_or(0, String::len),
            Self::Native { type_name, text } => type_name.len() + text.len(),
        };
        size_of::<Self>() + heap
    }
}

/// Familia de un tipo, para alinear, filtrar y elegir el inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalType {
    Bool,
    Integer,
    Decimal,
    Float,
    Text,
    Bytes,
    Temporal(TemporalKind),
    Json,
    List,
    Document,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub native_type: String,
    pub logical_type: LogicalType,
    pub nullable: Option<bool>,
    /// Tabla y columna base. Sin este dato el resultado no se puede editar.
    pub origin: Option<ColumnOrigin>,
}

/// De dónde sale una columna, con los identificadores que use el motor. Solo los entiende
/// [`Session::table`](crate::connector::Session::table).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnOrigin {
    pub table: Vec<String>,
    pub column: String,
}
