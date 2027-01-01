//! Conexiones, secretos e historial en memoria, para probar sin disco ni llavero.

use std::{
    collections::HashMap,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use dbv_core::{
    connector::Secret,
    history::{Ending, HistoryStore, Past},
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

#[derive(Default)]
pub struct MemoryHistory(Mutex<Vec<(ProfileId, Past)>>);

impl HistoryStore for MemoryHistory {
    fn start(&self, id: &ProfileId, text: &str, at: SystemTime) -> Result<i64, StorageError> {
        let mut entries = lock(&self.0);
        let past = Past {
            text: text.to_owned(),
            started: at,
            ending: None,
        };
        entries.push((id.clone(), past));
        Ok(entries.len() as i64 - 1)
    }

    fn finish(&self, entry: i64, ending: Ending, duration: Duration) -> Result<(), StorageError> {
        if let Some((_, past)) = lock(&self.0).get_mut(entry as usize) {
            past.ending = Some((ending, duration));
        }
        Ok(())
    }

    /// No quita las repetidas.
    fn search(
        &self,
        id: &ProfileId,
        filter: &str,
        limit: usize,
    ) -> Result<Vec<Past>, StorageError> {
        let entries = lock(&self.0);
        let own = entries.iter().rev().filter(|(owner, _)| owner == id);
        let found = own.filter(|(_, past)| past.text.contains(filter));
        Ok(found.take(limit).map(|(_, past)| past.clone()).collect())
    }

    fn clear(&self, id: &ProfileId) -> Result<(), StorageError> {
        lock(&self.0).retain(|(owner, _)| owner != id);
        Ok(())
    }
}
