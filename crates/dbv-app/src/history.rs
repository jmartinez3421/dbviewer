//! Historial de una conexión.
//!
//! Todo pasa por una cola, así que se escribe en orden y nunca hace esperar a quien
//! ejecuta una consulta.

use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant, SystemTime},
};

use dbv_core::{
    connector::BoxFuture,
    history::{Ending, HistoryStore, Past},
    profile::{ProfileId, StorageError},
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot},
    task::spawn_blocking,
};

use crate::tab::Outcome;

/// Consultas que se muestran como mucho. Para ver otras hay que filtrar.
const SHOWN: usize = 500;

/// Un texto mayor es un volcado de datos, no algo que se vaya a buscar.
const MAX_TEXT: usize = 256 * 1024;

type Work = Box<dyn FnOnce(&dyn HistoryStore) + Send>;

/// Único escritor del historial.
#[derive(Clone)]
pub(crate) struct Queue(mpsc::UnboundedSender<Work>);

impl Queue {
    pub(crate) fn new(runtime: &Handle, store: Arc<dyn HistoryStore>) -> Self {
        let (sender, mut queue) = mpsc::unbounded_channel::<Work>();
        runtime.spawn(async move {
            while let Some(work) = queue.recv().await {
                let store = store.clone();
                let _ = spawn_blocking(move || work(&*store)).await;
            }
        });
        Self(sender)
    }

    /// Si la aplicación se está cerrando, no hace nada.
    fn send(&self, work: impl FnOnce(&dyn HistoryStore) + Send + 'static) {
        let _ = self.0.send(Box::new(work));
    }
}

#[derive(Clone)]
pub struct History {
    queue: Queue,
    profile: ProfileId,
    enabled: bool,
}

/// Consulta apuntada que aún no ha terminado.
pub(crate) struct Entry {
    queue: Queue,
    /// Vacío si no se pudo guardar.
    number: Arc<OnceLock<i64>>,
    started: Instant,
}

impl History {
    pub(crate) fn new(queue: Queue, profile: ProfileId, enabled: bool) -> Self {
        Self {
            queue,
            profile,
            enabled,
        }
    }

    /// No se apuntan consultas nuevas. Las anteriores se conservan.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Un fallo al guardar no impide trabajar, así que no se avisa de él.
    pub(crate) fn start(&self, text: &str) -> Option<Entry> {
        let text = text.trim();
        if !self.enabled || text.is_empty() || text.len() > MAX_TEXT {
            return None;
        }
        let number = Arc::new(OnceLock::new());
        let (profile, text) = (self.profile.clone(), text.to_owned());
        let (at, saved) = (SystemTime::now(), number.clone());
        self.queue.send(move |store| {
            if let Ok(number) = store.start(&profile, &text, at) {
                let _ = saved.set(number);
            }
        });
        Some(Entry {
            queue: self.queue.clone(),
            number,
            started: Instant::now(),
        })
    }

    /// Las últimas consultas que contienen `filter`, sin repetir.
    pub fn search(&self, filter: &str) -> BoxFuture<'static, Result<Vec<Past>, StorageError>> {
        let (profile, filter) = (self.profile.clone(), filter.trim().to_owned());
        self.ask(move |store| store.search(&profile, &filter, SHOWN))
    }

    pub fn clear(&self) -> BoxFuture<'static, Result<(), StorageError>> {
        let profile = self.profile.clone();
        self.ask(move |store| store.clear(&profile))
    }

    fn ask<T: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn HistoryStore) -> Result<T, StorageError> + Send + 'static,
    ) -> BoxFuture<'static, Result<T, StorageError>> {
        let (reply, answer) = oneshot::channel();
        self.queue.send(move |store| {
            let _ = reply.send(work(store));
        });
        Box::pin(async move {
            let closed = |_| Err(StorageError("El historial ya no está disponible.".into()));
            answer.await.unwrap_or_else(closed)
        })
    }
}

impl Entry {
    pub(crate) fn finish(self, outcome: &Outcome) {
        let (ending, duration): (_, Duration) = match outcome {
            // No incluye el tiempo que se tardó en mirar las filas.
            Outcome::Done { duration, .. } => (Ending::Done, *duration),
            Outcome::Cancelled => (Ending::Cancelled, self.started.elapsed()),
            Outcome::Stopped(_) | Outcome::Failed(_) => (Ending::Failed, self.started.elapsed()),
        };
        self.queue.send(move |store| {
            if let Some(number) = self.number.get() {
                let _ = store.finish(*number, ending, duration);
            }
        });
    }
}
