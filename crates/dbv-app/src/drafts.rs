//! Texto de las pestañas de una conexión, que se guarda mientras se escribe.

use std::time::SystemTime;

use dbv_core::{
    capabilities::Syntax,
    connector::BoxFuture,
    profile::{ProfileId, StorageError},
    tabs::SavedTab,
};
use dbv_sql::secret::without_secrets;

use crate::journal::Queue;

#[derive(Clone)]
pub struct Drafts {
    queue: Queue,
    profile: ProfileId,
    syntax: Syntax,
}

impl Drafts {
    pub(crate) fn new(queue: Queue, profile: ProfileId, syntax: Syntax) -> Self {
        Self {
            queue,
            profile,
            syntax,
        }
    }

    pub fn new_key() -> String {
        let random = getrandom::u64().expect("el sistema da números aleatorios");
        format!("{random:016x}")
    }

    pub(crate) fn load(&self) -> BoxFuture<'static, Result<(Vec<SavedTab>, usize), StorageError>> {
        let profile = self.profile.clone();
        self.queue.ask(move |store| store.open_tabs(&profile))
    }

    /// Guarda una pestaña, sin las sentencias que definen contraseñas.
    pub fn save(&self, mut tab: SavedTab) -> BoxFuture<'static, Result<(), StorageError>> {
        let (profile, syntax, at) = (self.profile.clone(), self.syntax, SystemTime::now());
        self.queue.ask(move |store| {
            let clean = without_secrets(tab.text.clone(), &syntax);
            // Con una sentencia menos, no debe sustituir al archivo sin preguntar.
            if clean != tab.text
                && let Some(file) = &mut tab.file
            {
                file.base = None;
            }
            tab.text = clean;
            store.save_tab(&profile, &tab, at)
        })
    }

    pub fn close(&self, key: &str) -> BoxFuture<'static, Result<(), StorageError>> {
        let (key, at) = (key.to_owned(), SystemTime::now());
        self.queue.ask(move |store| store.close_tab(&key, at))
    }

    /// Recupera la última pestaña cerrada.
    pub fn reopen(&self) -> BoxFuture<'static, Result<Option<SavedTab>, StorageError>> {
        let profile = self.profile.clone();
        self.queue.ask(move |store| store.reopen_tab(&profile))
    }
}
