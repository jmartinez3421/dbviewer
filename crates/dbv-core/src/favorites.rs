//! Consultas que se guardan con un nombre para volver a usarlas.

use crate::profile::{ProfileId, StorageError};

/// En una conexión no hay dos con el mismo nombre, tampoco si solo cambian las
/// mayúsculas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Favorite {
    pub name: String,
    pub text: String,
}

/// Qué pasó con un nombre que se quería usar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Naming {
    Done,
    /// Ya lo tiene otro favorito. No se cambió nada.
    Taken,
}

/// Como los demás almacenes, puede esperar al disco.
pub trait FavoriteStore: Send + Sync {
    /// Los de una conexión, por nombre.
    fn favorites(&self, id: &ProfileId) -> Result<Vec<Favorite>, StorageError>;

    /// Con `replace`, sustituye al que tenga ese nombre.
    fn save_favorite(
        &self,
        id: &ProfileId,
        favorite: &Favorite,
        replace: bool,
    ) -> Result<Naming, StorageError>;

    /// Cambiar el nombre de uno que no existe no es un error.
    fn rename_favorite(&self, id: &ProfileId, from: &str, to: &str)
    -> Result<Naming, StorageError>;

    /// Borrar uno que no existe no es un error.
    fn delete_favorite(&self, id: &ProfileId, name: &str) -> Result<(), StorageError>;
}
