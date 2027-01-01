//! Conexiones y secretos en memoria, para probar sin disco ni llavero.

use std::{
    collections::HashMap,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use dbv_core::{
    connector::Secret,
    profile::{Profile, ProfileId, ProfileStore, SecretKind, SecretStore, StorageError},
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub struct MemoryProfiles(Mutex<Vec<Profile>>);

impl ProfileStore for MemoryProfiles {
    fn list(&self) -> Result<Vec<Profile>, StorageError> {
        let mut profiles = lock(&self.0).clone();
        profiles.sort_by_key(|profile| profile.name.to_lowercase());
        Ok(profiles)
    }

    fn save(&self, profile: &Profile) -> Result<(), StorageError> {
        let mut profiles = lock(&self.0);
        profiles.retain(|old| old.id != profile.id);
        profiles.push(profile.clone());
        Ok(())
    }

    fn delete(&self, id: &ProfileId) -> Result<(), StorageError> {
        lock(&self.0).retain(|old| old.id != *id);
        Ok(())
    }
}

#[derive(Default)]
pub struct MemorySecrets {
    secrets: Mutex<HashMap<(ProfileId, SecretKind), Secret>>,
    locked: AtomicBool,
}

impl MemorySecrets {
    /// Mientras está bloqueado, todas las operaciones fallan.
    pub fn set_locked(&self, locked: bool) {
        self.locked.store(locked, Ordering::Relaxed);
    }

    pub fn len(&self) -> usize {
        lock(&self.secrets).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn check(&self) -> Result<(), StorageError> {
        match self.locked.load(Ordering::Relaxed) {
            true => Err(StorageError("Llavero de prueba bloqueado.".into())),
            false => Ok(()),
        }
    }
}

impl SecretStore for MemorySecrets {
    fn get(&self, id: &ProfileId, kind: SecretKind) -> Result<Option<Secret>, StorageError> {
        self.check()?;
        Ok(lock(&self.secrets).get(&(id.clone(), kind)).cloned())
    }

    fn set(&self, id: &ProfileId, kind: SecretKind, secret: &Secret) -> Result<(), StorageError> {
        self.check()?;
        lock(&self.secrets).insert((id.clone(), kind), secret.clone());
        Ok(())
    }

    fn delete(&self, id: &ProfileId, kind: SecretKind) -> Result<(), StorageError> {
        self.check()?;
        lock(&self.secrets).remove(&(id.clone(), kind));
        Ok(())
    }
}
