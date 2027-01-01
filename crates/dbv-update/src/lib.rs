//! Actualizaciones de la aplicación.
//!
//! Cada versión publicada lleva un anuncio firmado, que dice cuál es y qué
//! huella tiene su instalador. Solo se instala lo que cuadra con esa firma.

mod install;
mod release;

pub use install::{Bundle, Feed, Staged};
pub use release::{ANNOUNCEMENT, Release, Signer, Version, from_hex, to_hex};

/// Motivo por el que no se pudo actualizar, para enseñarlo tal cual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateError(pub String);

impl UpdateError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UpdateError {}
