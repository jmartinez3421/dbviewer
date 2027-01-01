//! Análisis, división, autocompletado y formateo de SQL.
//!
//! Quien llama no pregunta en qué lenguaje está el texto: si no es SQL, lo lee `mongo`.

pub mod check;
pub mod complete;
pub mod effect;
pub mod format;
pub mod functions;
mod mongo;
mod parts;
pub mod roles;
pub mod secret;
pub mod source;
pub mod split;
