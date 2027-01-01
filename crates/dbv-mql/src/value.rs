//! Valores de MongoDB, como se escriben en una orden.

use std::ops::Range;

/// Un valor y dónde está escrito.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub range: Range<usize>,
    pub value: Value,
}

/// Nombre de un campo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub range: Range<usize>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i32),
    Long(i64),
    Double(f64),
    /// Con todos sus dígitos.
    Decimal(String),
    Text(String),
    /// Milisegundos desde 1970, en UTC.
    Date(i64),
    ObjectId([u8; 12]),
    Regex {
        pattern: String,
        options: String,
    },
    Binary {
        subtype: u8,
        bytes: Vec<u8>,
    },
    Timestamp {
        time: u32,
        increment: u32,
    },
    Code(String),
    MinKey,
    MaxKey,
    List(Vec<Node>),
    Document(Document),
}

/// Conserva el orden de los campos, que en MongoDB significa algo.
pub type Document = Vec<(Key, Node)>;

impl Value {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(text.into())
    }

    pub fn as_document(&self) -> Option<&Document> {
        match self {
            Self::Document(fields) => Some(fields),
            _ => None,
        }
    }

    /// Cómo se nombra al hablar de él.
    pub fn describe(&self) -> &'static str {
        match self {
            Self::Null => "un nulo",
            Self::Bool(_) => "un booleano",
            Self::Int(_) | Self::Long(_) | Self::Double(_) | Self::Decimal(_) => "un número",
            Self::Text(_) => "un texto",
            Self::List(_) => "una lista",
            Self::Document(_) => "un documento",
            _ => "otra cosa",
        }
    }
}

impl From<Value> for Node {
    /// Un valor que nadie ha escrito.
    fn from(value: Value) -> Self {
        Self { range: 0..0, value }
    }
}

/// Crea un campo que nadie ha escrito.
pub fn field(name: &str, value: impl Into<Node>) -> (Key, Node) {
    let key = Key {
        range: 0..0,
        text: name.to_owned(),
    };
    (key, value.into())
}

pub fn get<'a>(document: &'a Document, name: &str) -> Option<&'a Node> {
    let found = document.iter().find(|(key, _)| key.text == name);
    found.map(|(_, node)| node)
}
