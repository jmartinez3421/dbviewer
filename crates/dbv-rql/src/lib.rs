//! Órdenes de Redis, como se escriben en su consola: una en cada línea y sin punto y coma.
//!
//! Unas comillas pueden ocupar varias líneas, y las que empiezan por `#` o `//` son
//! comentarios. Además de lo que entiende Redis, [`plan`] admite una condición:
//!
//! ```text
//! IF HGET cliente:1 nombre = "Ana" THEN HSET cliente:1 nombre "Eva"
//! ```
//!
//! Se hace con `WATCH`, `MULTI` y `EXEC`: si algo ha cambiado, no se hace nada.

pub mod commands;
pub mod complete;
pub mod effect;
pub mod format;
pub mod lex;
pub mod parts;
pub mod plan;
pub mod source;
mod table;
pub mod write;

use std::ops::Range;

/// Algo que no se entiende, y dónde está.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub range: Range<usize>,
    pub message: String,
    /// Aun así, el servidor podría admitirlo.
    pub doubtful: bool,
}

impl Problem {
    pub fn new(range: Range<usize>, message: impl Into<String>) -> Self {
        Self {
            range,
            message: message.into(),
            doubtful: false,
        }
    }
}
