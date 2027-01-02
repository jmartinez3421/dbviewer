//! Archivos de consultas de cada conexión, en una carpeta normal del disco.
//!
//! El disco manda: lo que hay en la carpeta se lee cada vez. Aquí solo se recuerda
//! cuál es, en qué orden se quieren ver sus archivos y qué carpetas están abiertas.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde::{Deserialize, Serialize};

use crate::profile::{ProfileId, StorageError};

/// Las carpetas de dentro se nombran por su ruta desde la principal, con `/`. La
/// principal es el texto vacío.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderState {
    /// `None` si aún no tiene ninguna.
    pub root: Option<PathBuf>,
    /// Nombres de cada carpeta que se ordenó a mano.
    pub order: BTreeMap<String, Vec<String>>,
    pub open: BTreeSet<String>,
    /// Base de datos en la que se usó cada archivo por última vez.
    pub databases: BTreeMap<String, String>,
}

impl FolderState {
    /// La ruta de algo que está en la carpeta, desde la principal.
    pub fn relative(&self, path: &Path) -> Option<String> {
        let inside = path.strip_prefix(self.root.as_ref()?).ok()?;
        let parts = inside.iter().map(|part| part.to_str());
        Some(parts.collect::<Option<Vec<_>>>()?.join("/"))
    }
}

/// Como los demás almacenes, puede esperar al disco.
pub trait FolderStore: Send + Sync {
    fn folder(&self, id: &ProfileId) -> Result<FolderState, StorageError>;

    fn save_folder(&self, id: &ProfileId, state: &FolderState) -> Result<(), StorageError>;

    /// Las carpetas de las demás conexiones.
    fn other_roots(&self, id: &ProfileId) -> Result<Vec<PathBuf>, StorageError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
}

/// Si no cambia, el archivo tampoco.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub modified: Option<SystemTime>,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskError {
    Missing,
    /// Ya hay algo con ese nombre. No se cambió nada.
    Taken,
    Failed(String),
}

/// Nunca sustituye un archivo sin que se pida con [`Disk::replace`].
pub trait Disk: Send + Sync {
    /// Donde se crean las carpetas de las conexiones que no han elegido otra.
    fn home(&self) -> &Path;

    /// Lo que hay en una carpeta, sin lo oculto y en cualquier orden.
    fn entries(&self, folder: &Path) -> Result<Vec<Entry>, DiskError>;

    fn stamp(&self, path: &Path) -> Result<Stamp, DiskError>;

    fn read(&self, path: &Path) -> Result<(String, Stamp), DiskError>;

    /// Crea también las carpetas que falten hasta llegar a ella.
    fn create_folder(&self, path: &Path) -> Result<(), DiskError>;

    fn create(&self, path: &Path, text: &str) -> Result<Stamp, DiskError>;

    /// Cambia el contenido de una vez: nunca queda a medias.
    fn replace(&self, path: &Path, text: &str) -> Result<Stamp, DiskError>;

    /// También sirve para mover.
    fn rename(&self, from: &Path, to: &Path) -> Result<(), DiskError>;

    /// Lo lleva a la papelera del sistema.
    fn discard(&self, path: &Path) -> Result<(), DiskError>;
}
