//! Lo que otra aplicación tiene guardado en este equipo, para traerlo.

use std::path::{Path, PathBuf};

use crate::{
    connector::{Secret, Target},
    profile::{Color, StorageError},
};

#[derive(Debug, Clone, Default)]
pub struct Found {
    /// De dónde ha salido.
    pub source: PathBuf,
    pub connections: Vec<FoundConnection>,
    /// Conexiones a motores que no se conocen: su nombre y su motor.
    pub unsupported: Vec<(String, String)>,
    /// Consultas que no son de ninguna de las conexiones.
    pub loose: Vec<Script>,
    /// Lo que no se pudo leer, explicado.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct FoundConnection {
    pub name: String,
    /// Identificador del conector, como `postgres`.
    pub engine: String,
    pub target: Target,
    pub production: bool,
    pub color: Option<Color>,
    /// Solo si la otra aplicación la tenía guardada.
    pub password: Option<Secret>,
    /// Contraseña del servidor SSH o de su clave. Vacía si la clave no tiene.
    pub tunnel: Option<Secret>,
    pub scripts: Vec<Script>,
    /// Lo que no se puede traer y habrá que revisar.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    /// Con sus carpetas, separadas por `/`.
    pub path: String,
    pub text: String,
    /// En la que se ejecutaba.
    pub database: Option<String>,
}

/// Puede esperar al disco. Nunca cambia nada de la otra aplicación.
pub trait OtherApp: Send + Sync {
    /// Donde suele guardar sus datos, si están ahí.
    fn locate(&self) -> Option<PathBuf>;

    fn read(&self, folder: &Path) -> Result<Found, StorageError>;
}
