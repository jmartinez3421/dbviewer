//! Tamaño de los paneles de la ventana, para encontrarlos como se dejaron.

use crate::profile::StorageError;

pub trait PaneStore: Send + Sync {
    /// Nombre y tamaño de los que se han cambiado alguna vez, en píxeles lógicos.
    fn panes(&self) -> Result<Vec<(String, u32)>, StorageError>;

    fn save_pane(&self, name: &str, size: u32) -> Result<(), StorageError>;
}
