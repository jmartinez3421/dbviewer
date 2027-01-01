//! Preferencias de la aplicación, iguales en todas las conexiones.

use crate::profile::StorageError;

pub trait SettingStore: Send + Sync {
    /// `None` si nunca se ha cambiado.
    fn setting(&self, name: &str) -> Result<Option<String>, StorageError>;

    fn save_setting(&self, name: &str, value: &str) -> Result<(), StorageError>;
}
