//! Conexiones guardadas y sus secretos.
//!
//! Las operaciones de [`ProfileStore`] y [`SecretStore`] pueden esperar al disco, o a
//! que el usuario responda al sistema. Deben llamarse desde el grupo de operaciones
//! bloqueantes.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::connector::{Secret, Target};

/// Conexión guardada. No contiene secretos: se puede mostrar y exportar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: ProfileId,
    pub name: String,
    /// Identificador del conector, como `postgres`.
    pub engine: String,
    pub target: Target,
    pub password: PasswordMode,
}

/// Identificador estable. También localiza el secreto de la conexión.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProfileId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PasswordMode {
    /// Está en el almacén de secretos.
    Saved,
    /// Se pide cada vez que se abre la conexión.
    Ask,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageError(pub String);

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StorageError {}

pub trait ProfileStore: Send + Sync {
    /// Por orden alfabético de nombre.
    fn list(&self) -> Result<Vec<Profile>, StorageError>;

    /// Crea la conexión o sustituye la que tenga el mismo identificador.
    fn save(&self, profile: &Profile) -> Result<(), StorageError>;

    /// Borrar una que no existe no es un error.
    fn delete(&self, id: &ProfileId) -> Result<(), StorageError>;
}

/// Almacén de secretos del sistema operativo.
pub trait SecretStore: Send + Sync {
    fn get(&self, id: &ProfileId) -> Result<Option<Secret>, StorageError>;

    fn set(&self, id: &ProfileId, secret: &Secret) -> Result<(), StorageError>;

    /// Borrar uno que no existe no es un error.
    fn delete(&self, id: &ProfileId) -> Result<(), StorageError>;
}
