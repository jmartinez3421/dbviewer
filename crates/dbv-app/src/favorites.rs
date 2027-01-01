//! Favoritos de una conexión.

use dbv_core::{
    capabilities::Syntax,
    connector::BoxFuture,
    favorites::{Favorite, Naming},
    profile::{ProfileId, StorageError},
};
use dbv_sql::{secret::defines_secret, split::statements};

use crate::journal::Queue;

#[derive(Clone)]
pub struct Favorites {
    queue: Queue,
    profile: ProfileId,
    syntax: Syntax,
}

impl Favorites {
    pub(crate) fn new(queue: Queue, profile: ProfileId, syntax: Syntax) -> Self {
        Self {
            queue,
            profile,
            syntax,
        }
    }

    pub fn list(&self) -> BoxFuture<'static, Result<Vec<Favorite>, StorageError>> {
        let profile = self.profile.clone();
        self.queue.ask(move |store| store.favorites(&profile))
    }

    /// Guarda un texto tal cual. Si contiene una contraseña no lo guarda y lo dice:
    /// quitarla sin avisar dejaría un favorito que no funciona.
    pub fn save(
        &self,
        name: &str,
        text: &str,
        replace: bool,
    ) -> BoxFuture<'static, Result<Naming, StorageError>> {
        let (profile, syntax) = (self.profile.clone(), self.syntax);
        let (name, text) = (name.trim().to_owned(), text.to_owned());
        self.queue.ask(move |store| {
            check_name(&name)?;
            if text.trim().is_empty() {
                return Err(StorageError("La pestaña está vacía.".into()));
            }
            let mut parts = statements(&text, &syntax).into_iter();
            if parts.any(|range| defines_secret(&text[range], &syntax)) {
                let message = "Contiene una contraseña, y los favoritos no se cifran. Quítala para poder guardarlo.";
                return Err(StorageError(message.into()));
            }
            store.save_favorite(&profile, &Favorite { name, text }, replace)
        })
    }

    pub fn rename(&self, from: &str, to: &str) -> BoxFuture<'static, Result<Naming, StorageError>> {
        let profile = self.profile.clone();
        let (from, to) = (from.to_owned(), to.trim().to_owned());
        self.queue.ask(move |store| {
            check_name(&to)?;
            store.rename_favorite(&profile, &from, &to)
        })
    }

    pub fn delete(&self, name: &str) -> BoxFuture<'static, Result<(), StorageError>> {
        let (profile, name) = (self.profile.clone(), name.to_owned());
        self.queue
            .ask(move |store| store.delete_favorite(&profile, &name))
    }
}

fn check_name(name: &str) -> Result<(), StorageError> {
    match name.is_empty() {
        true => Err(StorageError("Escribe un nombre.".into())),
        false => Ok(()),
    }
}
