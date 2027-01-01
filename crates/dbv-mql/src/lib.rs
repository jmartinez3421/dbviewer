//! Lenguaje de consultas de MongoDB, como se escribe en su consola: `db.clientes.find({…})`.
//!
//! No ejecuta JavaScript. Entiende las órdenes habituales y los valores que se les pasan, y
//! [`plan`] las convierte en lo que hay que pedir al servidor. El resto de módulos ayudan a
//! escribirlas.

pub mod complete;
pub mod dates;
pub mod effect;
pub mod extended;
pub mod format;
pub mod lex;
pub mod methods;
pub mod operators;
pub mod parse;
pub mod plan;
pub mod roles;
pub mod split;
pub mod value;
pub mod write;

use std::ops::Range;

/// Algo que no se entiende, y dónde está.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub range: Range<usize>,
    pub message: String,
}

impl Problem {
    pub fn new(range: Range<usize>, message: impl Into<String>) -> Self {
        Self {
            range,
            message: message.into(),
        }
    }
}
