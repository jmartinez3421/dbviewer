//! Consultas ejecutadas con cada conexión guardada.

use std::time::{Duration, SystemTime};

use crate::profile::{ProfileId, StorageError};

/// Una consulta que se ejecutó, con su última ejecución.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Past {
    pub text: String,
    pub started: SystemTime,
    /// `None` si no se sabe cómo acabó: sigue en marcha, se dejó de leer a medias o
    /// la aplicación se cerró.
    pub ending: Option<(Ending, Duration)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Done,
    Failed,
    Cancelled,
}

/// Como los demás almacenes, puede esperar al disco.
pub trait HistoryStore: Send + Sync {
    /// Apunta una consulta que empieza. Devuelve su número, para [`finish`](Self::finish).
    fn start(&self, id: &ProfileId, text: &str, at: SystemTime) -> Result<i64, StorageError>;

    /// Anotar el final de una que ya no está no es un error.
    fn finish(&self, entry: i64, ending: Ending, duration: Duration) -> Result<(), StorageError>;

    /// Las últimas que contienen `filter`, de más reciente a más antigua. Un texto
    /// repetido sale una sola vez.
    fn search(&self, id: &ProfileId, filter: &str, limit: usize)
    -> Result<Vec<Past>, StorageError>;

    /// Olvida todas las de una conexión.
    fn clear(&self, id: &ProfileId) -> Result<(), StorageError>;
}
