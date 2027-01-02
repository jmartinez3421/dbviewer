//! Pestañas abiertas de cada conexión, para recuperarlas después.

use std::{path::PathBuf, time::SystemTime};

use crate::{
    favorites::FavoriteStore,
    files::FolderStore,
    history::HistoryStore,
    panes::PaneStore,
    profile::{ProfileId, StorageError},
    settings::SettingStore,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedTab {
    /// Identifica la pestaña mientras exista.
    pub key: String,
    pub title: String,
    pub text: String,
    /// `None` si es la de la conexión.
    pub database: Option<String>,
    /// El archivo que se está editando en ella.
    pub file: Option<SavedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedFile {
    pub path: PathBuf,
    /// Huella de lo que había en el archivo cuando se leyó o se guardó. `None` si el
    /// texto de la pestaña ya no sirve para sustituirlo sin preguntar.
    pub base: Option<u64>,
    /// La pestaña tiene cambios que no están en el archivo.
    pub dirty: bool,
}

/// Como los demás almacenes, puede esperar al disco.
pub trait TabStore: Send + Sync {
    /// Las que siguen abiertas, en el orden en que se crearon, y la posición de la
    /// última que se cambió.
    fn open_tabs(&self, id: &ProfileId) -> Result<(Vec<SavedTab>, usize), StorageError>;

    /// Crea la pestaña o sustituye la que tenga la misma clave.
    fn save_tab(&self, id: &ProfileId, tab: &SavedTab, at: SystemTime) -> Result<(), StorageError>;

    /// Cierra una pestaña. Se puede recuperar durante unos días. Cerrar una que no
    /// existe no es un error.
    fn close_tab(&self, key: &str, at: SystemTime) -> Result<(), StorageError>;

    /// Vuelve a abrir la última que se cerró y tenía algo escrito, si la hay.
    fn reopen_tab(&self, id: &ProfileId) -> Result<Option<SavedTab>, StorageError>;
}

/// Lo que se guarda mientras se trabaja con una conexión.
pub trait Journal:
    HistoryStore + TabStore + PaneStore + SettingStore + FavoriteStore + FolderStore
{
}

impl<T> Journal for T where
    T: HistoryStore + TabStore + PaneStore + SettingStore + FavoriteStore + FolderStore
{
}
