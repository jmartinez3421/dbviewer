//! Secretos en el llavero del sistema operativo.

use std::sync::Arc;

use dbv_core::{
    connector::Secret,
    profile::{ProfileId, SecretStore, StorageError},
};
use keyring_core::{CredentialStore, Entry, Error};

/// Nombre con el que aparecen los secretos en el llavero.
const SERVICE: &str = "DBViewer";

/// Sin llavero todas las operaciones fallan: nunca se guarda en otro sitio.
pub struct SystemSecrets {
    service: String,
    store: Option<Arc<CredentialStore>>,
}

impl SystemSecrets {
    pub fn new() -> Self {
        Self::with_service(SERVICE)
    }

    fn with_service(service: &str) -> Self {
        Self {
            service: service.to_owned(),
            store: system_store(),
        }
    }

    fn entry(&self, id: &ProfileId) -> Result<Entry, StorageError> {
        let Some(store) = &self.store else {
            return Err(StorageError(
                "Este sistema no tiene un llavero compatible.".into(),
            ));
        };
        Entry::new_in_store(store, &self.service, &id.0).map_err(failure)
    }
}

impl Default for SystemSecrets {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
fn system_store() -> Option<Arc<CredentialStore>> {
    let store = apple_native_keyring_store::keychain::Store::new().ok()?;
    Some(store)
}

#[cfg(not(target_os = "macos"))]
fn system_store() -> Option<Arc<CredentialStore>> {
    None
}

/// El mensaje no incluye nunca el contenido del secreto.
fn failure(error: Error) -> StorageError {
    StorageError(match error {
        Error::BadEncoding(_) | Error::BadDataFormat(..) => {
            "El llavero devolvió un secreto que no se puede leer.".into()
        }
        Error::NoStorageAccess(cause) => format!("No se pudo usar el llavero: {cause}"),
        other => format!("Falló el llavero: {other}"),
    })
}

impl SecretStore for SystemSecrets {
    fn get(&self, id: &ProfileId) -> Result<Option<Secret>, StorageError> {
        match self.entry(id)?.get_password() {
            Ok(password) => Ok(Some(Secret::new(password))),
            Err(Error::NoEntry) => Ok(None),
            Err(error) => Err(failure(error)),
        }
    }

    fn set(&self, id: &ProfileId, secret: &Secret) -> Result<(), StorageError> {
        let entry = self.entry(id)?;
        entry.set_password(secret.expose()).map_err(failure)
    }

    fn delete(&self, id: &ProfileId) -> Result<(), StorageError> {
        match self.entry(id)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(failure(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "usa el llavero real de macOS"]
    fn the_keychain_keeps_changes_and_forgets() {
        // Un nombre propio: no toca los secretos de la aplicación.
        let secrets = SystemSecrets::with_service("DBViewer (pruebas)");
        let id = ProfileId(format!("prueba-{}", std::process::id()));
        let get = || {
            let secret = secrets.get(&id).unwrap();
            secret.map(|secret| secret.expose().to_owned())
        };
        assert_eq!(get(), None);
        for password in ["clave ñ", "otra", ""] {
            secrets.set(&id, &Secret::new(password)).unwrap();
            assert_eq!(get().as_deref(), Some(password));
        }
        secrets.delete(&id).unwrap();
        secrets.delete(&id).unwrap();
        assert_eq!(get(), None);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn without_a_keychain_nothing_is_saved() {
        let secrets = SystemSecrets::new();
        let id = ProfileId("a".into());
        assert!(secrets.set(&id, &Secret::new("clave")).is_err());
        assert!(secrets.get(&id).is_err());
    }
}
