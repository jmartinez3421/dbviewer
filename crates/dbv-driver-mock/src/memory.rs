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
    panes::PaneStore,
    profile::{Profile, ProfileId, ProfileStore, SecretKind, SecretStore, StorageError},
    settings::SettingStore,
    tabs::{SavedTab, TabStore},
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

/// Historial, pestañas y paneles.
#[derive(Default)]
pub struct MemoryJournal {
    history: Mutex<Vec<(ProfileId, Past)>>,
    /// La última parte indica si está cerrada.
    tabs: Mutex<Vec<(ProfileId, SavedTab, bool)>>,
    panes: Mutex<HashMap<String, u32>>,
    settings: Mutex<HashMap<String, String>>,
}

impl HistoryStore for MemoryJournal {
    fn start(&self, id: &ProfileId, text: &str, at: SystemTime) -> Result<i64, StorageError> {
        let mut entries = lock(&self.history);
        let past = Past {
            text: text.to_owned(),
            started: at,
            ending: None,
        };
        entries.push((id.clone(), past));
        Ok(entries.len() as i64 - 1)
    }

    fn finish(&self, entry: i64, ending: Ending, duration: Duration) -> Result<(), StorageError> {
        if let Some((_, past)) = lock(&self.history).get_mut(entry as usize) {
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
        let entries = lock(&self.history);
        let own = entries.iter().rev().filter(|(owner, _)| owner == id);
        let found = own.filter(|(_, past)| past.text.contains(filter));
        Ok(found.take(limit).map(|(_, past)| past.clone()).collect())
    }

    fn clear(&self, id: &ProfileId) -> Result<(), StorageError> {
        lock(&self.history).retain(|(owner, _)| owner != id);
        Ok(())
    }
}

impl TabStore for MemoryJournal {
    fn open_tabs(&self, id: &ProfileId) -> Result<(Vec<SavedTab>, usize), StorageError> {
        let tabs = lock(&self.tabs);
        let open = tabs
            .iter()
            .filter(|(owner, _, closed)| owner == id && !closed);
        Ok((open.map(|(_, tab, _)| tab.clone()).collect(), 0))
    }

    fn save_tab(&self, id: &ProfileId, tab: &SavedTab, _: SystemTime) -> Result<(), StorageError> {
        let mut tabs = lock(&self.tabs);
        match tabs.iter_mut().find(|(_, old, _)| old.key == tab.key) {
            Some((_, old, _)) => *old = tab.clone(),
            None => tabs.push((id.clone(), tab.clone(), false)),
        }
        Ok(())
    }

    fn close_tab(&self, key: &str, _: SystemTime) -> Result<(), StorageError> {
        let mut tabs = lock(&self.tabs);
        let found = tabs.iter_mut().find(|(_, tab, _)| tab.key == key);
        if let Some((_, _, closed)) = found {
            *closed = true;
        }
        Ok(())
    }

    fn reopen_tab(&self, id: &ProfileId) -> Result<Option<SavedTab>, StorageError> {
        let mut tabs = lock(&self.tabs);
        let mut closed = tabs.iter_mut().rev();
        let found = closed.find(|(owner, _, closed)| owner == id && *closed);
        Ok(found.map(|(_, tab, closed)| {
            *closed = false;
            tab.clone()
        }))
    }
}

impl SettingStore for MemoryJournal {
    fn setting(&self, name: &str) -> Result<Option<String>, StorageError> {
        Ok(lock(&self.settings).get(name).cloned())
    }

    fn save_setting(&self, name: &str, value: &str) -> Result<(), StorageError> {
        lock(&self.settings).insert(name.to_owned(), value.to_owned());
        Ok(())
    }
}

impl PaneStore for MemoryJournal {
    fn panes(&self) -> Result<Vec<(String, u32)>, StorageError> {
        Ok(lock(&self.panes).clone().into_iter().collect())
    }

    fn save_pane(&self, name: &str, size: u32) -> Result<(), StorageError> {
        lock(&self.panes).insert(name.to_owned(), size);
        Ok(())
    }
}
