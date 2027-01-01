//! Tamaño de los paneles, igual en todas las conexiones y pestañas.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use crate::journal::Queue;

#[derive(Clone)]
pub struct Panes {
    queue: Queue,
    sizes: Arc<Mutex<HashMap<String, u32>>>,
}

impl Panes {
    pub(crate) fn new(queue: Queue) -> Self {
        Self {
            queue,
            sizes: Arc::default(),
        }
    }

    /// Si no se pueden leer, cada panel empieza con su tamaño de siempre.
    pub(crate) async fn load(&self) {
        let saved = self.queue.ask(|store| store.panes()).await;
        self.sizes().extend(saved.unwrap_or_default());
    }

    pub fn size(&self, name: &str) -> Option<u32> {
        self.sizes().get(name).copied()
    }

    /// Lo recuerda en el acto y lo guarda después. No avisa si no se puede guardar: solo
    /// se pierde la disposición.
    pub fn resize(&self, name: &'static str, size: u32) {
        self.sizes().insert(name.to_owned(), size);
        self.queue.send(move |store| {
            let _ = store.save_pane(name, size);
        });
    }

    fn sizes(&self) -> MutexGuard<'_, HashMap<String, u32>> {
        self.sizes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
