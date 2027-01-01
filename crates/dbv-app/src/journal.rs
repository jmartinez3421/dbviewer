//! Cola de lo que se guarda al trabajar: historial, pestañas, favoritos y paneles.
//!
//! Hay un único escritor, así que se guarda en orden, y nunca hace esperar a la
//! interfaz ni a una consulta.

use std::sync::Arc;

use dbv_core::{connector::BoxFuture, profile::StorageError, tabs::Journal};
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot},
    task::spawn_blocking,
};

type Work = Box<dyn FnOnce(&dyn Journal) + Send>;

#[derive(Clone)]
pub(crate) struct Queue(mpsc::UnboundedSender<Work>);

impl Queue {
    pub(crate) fn new(runtime: &Handle, store: Arc<dyn Journal>) -> Self {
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
    pub(crate) fn send(&self, work: impl FnOnce(&dyn Journal) + Send + 'static) {
        let _ = self.0.send(Box::new(work));
    }

    /// Entra en la cola en el acto: el futuro solo sirve para conocer el resultado.
    pub(crate) fn ask<T: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn Journal) -> Result<T, StorageError> + Send + 'static,
    ) -> BoxFuture<'static, Result<T, StorageError>> {
        let (reply, answer) = oneshot::channel();
        self.send(move |store| {
            let _ = reply.send(work(store));
        });
        Box::pin(async move {
            let closed = |_| Err(StorageError("La aplicación se está cerrando.".into()));
            answer.await.unwrap_or_else(closed)
        })
    }
}
