//! Datos propios de la aplicación, en un archivo SQLite.
//!
//! Siempre se puede abrir. Un archivo dañado se aparta, sin borrarlo, y se
//! recupera la última copia; si tampoco sirve, se empieza de cero.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use dbv_core::{
    favorites::{Favorite, FavoriteStore, Naming},
    files::{FolderState, FolderStore},
    history::{Ending, HistoryStore, Past},
    panes::PaneStore,
    profile::{Profile, ProfileId, ProfileStore, StorageError},
    settings::SettingStore,
    tabs::{SavedFile, SavedTab, TabStore},
};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension as _, Row, params};

/// Versión del formato. Cada cambio añade un paso a [`migrate`].
const VERSION: u32 = 8;

/// Consultas que se conservan entre todas las conexiones.
const MAX_HISTORY: u32 = 10_000;
const MAX_HISTORY_AGE: Duration = Duration::from_secs(90 * 24 * 3600);

/// Cuánto se puede recuperar una pestaña cerrada.
const MAX_CLOSED_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// Cada cuánto renuevan la copia los cambios que no son del usuario.
const BACKUP_EVERY: Duration = Duration::from_secs(3600);

pub struct Workspace {
    db: Mutex<Connection>,
    /// `None` si los datos solo están en memoria.
    backup: Option<PathBuf>,
}

/// Por qué no se puede usar un archivo.
enum Problem {
    Damaged(String),
    /// El archivo está bien, pero no se puede usar: hay que dejarlo como está.
    Unusable(String),
}

impl From<rusqlite::Error> for Problem {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
                Self::Damaged(error.to_string())
            }
            _ => Self::Unusable(error.to_string()),
        }
    }
}

impl Workspace {
    /// Abre o crea el archivo. Devuelve un aviso para el usuario si algo no fue bien.
    pub fn open(path: &Path) -> (Self, Option<String>) {
        let backup = with_suffix(path, ".copia");
        let (error, set_aside) = match open_file(path, &backup) {
            Ok(db) => return (Self::new(db, Some(backup)), None),
            Err(Problem::Unusable(error)) => (error, None),
            Err(Problem::Damaged(error)) => (error, set_aside(path).ok()),
        };
        let Some(set_aside) = set_aside else {
            let warning = format!(
                "No se pudo abrir {}: {error}. Los cambios de esta sesión no se guardarán.",
                path.display()
            );
            return (Self::in_memory(), Some(warning));
        };
        let recovered = is_sound(&backup) && fs::copy(&backup, path).is_ok();
        let workspace = match open_file(path, &backup) {
            Ok(db) => Self::new(db, Some(backup)),
            Err(_) => Self::in_memory(),
        };
        let result = if workspace.backup.is_none() {
            "Los cambios de esta sesión no se guardarán"
        } else if recovered {
            "Se recuperó la última copia"
        } else {
            "No había ninguna copia, así que se empieza de cero"
        };
        let warning = format!(
            "El archivo de conexiones estaba dañado. {result}. El original está en {}.",
            set_aside.display()
        );
        (workspace, Some(warning))
    }

    /// Sin archivo: todo se pierde al cerrar.
    pub fn in_memory() -> Self {
        let mut db = Connection::open_in_memory().expect("SQLite en memoria");
        migrate(&mut db, 0).expect("formato propio");
        Self::new(db, None)
    }

    fn new(db: Connection, backup: Option<PathBuf>) -> Self {
        Self {
            db: Mutex::new(db),
            backup,
        }
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Aplica un cambio y renueva la copia. El cambio ya está guardado aunque la
    /// copia falle; la siguiente lo volverá a intentar.
    fn change<T>(
        &self,
        change: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let db = self.db();
        let changed = change(&db)?;
        if let Some(backup) = &self.backup {
            let _ = copy(&db, backup);
        }
        Ok(changed)
    }

    /// Como [`change`](Self::change), pero la copia solo se renueva de vez en cuando:
    /// estos cambios son muy frecuentes.
    fn record<T>(
        &self,
        record: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let db = self.db();
        let recorded = record(&db)?;
        if let Some(backup) = &self.backup {
            let written = fs::metadata(backup).and_then(|file| file.modified());
            if !written.is_ok_and(|at| at.elapsed().is_ok_and(|age| age < BACKUP_EVERY)) {
                let _ = copy(&db, backup);
            }
        }
        Ok(recorded)
    }
}

fn open_file(path: &Path, backup: &Path) -> Result<Connection, Problem> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory).map_err(|error| Problem::Unusable(error.to_string()))?;
    }
    let mut db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(2))?;
    // Lo que se borra del historial no debe quedar en el archivo.
    db.pragma_update(None, "secure_delete", true)?;
    check(&db)?;
    let version: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > VERSION {
        return Err(Problem::Unusable(
            "lo creó una versión más nueva de Ferroquery".into(),
        ));
    }
    if version < VERSION {
        if version > 0 {
            copy(&db, backup).map_err(|error| Problem::Unusable(error.to_string()))?;
        }
        migrate(&mut db, version)?;
    }
    Ok(db)
}

fn check(db: &Connection) -> Result<(), Problem> {
    let result: String = db.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    match result.as_str() {
        "ok" => Ok(()),
        _ => Err(Problem::Damaged(result)),
    }
}

/// Cada paso es atómico: si falla, el archivo queda como estaba.
fn migrate(db: &mut Connection, from: u32) -> rusqlite::Result<()> {
    let transaction = db.transaction()?;
    if from < 1 {
        transaction.execute_batch(
            "CREATE TABLE profile (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                data TEXT NOT NULL
            ) STRICT",
        )?;
    }
    if from < 2 {
        transaction.execute_batch(
            "CREATE TABLE history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                profile TEXT NOT NULL,
                text TEXT NOT NULL,
                started INTEGER NOT NULL,
                ending TEXT,
                duration INTEGER
            ) STRICT;
            CREATE INDEX history_by_profile ON history (profile, id)",
        )?;
    }
    if from < 3 {
        transaction.execute_batch(
            "CREATE TABLE tab (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                key TEXT NOT NULL UNIQUE,
                profile TEXT NOT NULL,
                title TEXT NOT NULL,
                text TEXT NOT NULL,
                changed INTEGER NOT NULL,
                closed INTEGER
            ) STRICT",
        )?;
    }
    if from < 4 {
        transaction.execute_batch(
            "CREATE TABLE pane (
                name TEXT PRIMARY KEY,
                size INTEGER NOT NULL
            ) STRICT",
        )?;
    }
    if from < 5 {
        transaction.execute_batch(
            "CREATE TABLE setting (
                name TEXT PRIMARY KEY,
                value TEXT NOT NULL
            ) STRICT",
        )?;
    }
    if from < 6 {
        transaction.execute_batch(
            "CREATE TABLE favorite (
                profile TEXT NOT NULL,
                name TEXT NOT NULL COLLATE NOCASE,
                text TEXT NOT NULL,
                PRIMARY KEY (profile, name)
            ) STRICT",
        )?;
    }
    if from < 7 {
        transaction.execute_batch("ALTER TABLE tab ADD COLUMN database TEXT")?;
    }
    if from < 8 {
        transaction.execute_batch(
            "CREATE TABLE folder (
                profile TEXT PRIMARY KEY,
                data TEXT NOT NULL
            ) STRICT;
            ALTER TABLE tab ADD COLUMN file TEXT;
            ALTER TABLE tab ADD COLUMN base INTEGER;
            ALTER TABLE tab ADD COLUMN dirty INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    transaction.pragma_update(None, "user_version", VERSION)?;
    transaction.commit()
}

/// Sustituye la copia de una vez: nunca queda a medias.
fn copy(db: &Connection, backup: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let partial = with_suffix(backup, ".nueva");
    db.backup("main", &partial, None::<fn(rusqlite::backup::Progress)>)?;
    Ok(fs::rename(partial, backup)?)
}

fn is_sound(path: &Path) -> bool {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .is_ok_and(|db| check(&db).is_ok())
}

fn set_aside(path: &Path) -> std::io::Result<PathBuf> {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let seconds = now.map_or(0, |now| now.as_secs());
    let aside = with_suffix(path, &format!(".dañado-{seconds}"));
    // Un diario a medias pertenece al archivo dañado, no al que lo sustituya.
    let journal = with_suffix(path, "-journal");
    if journal.exists() {
        fs::rename(journal, with_suffix(&aside, "-journal"))?;
    }
    fs::rename(path, &aside)?;
    Ok(aside)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
}

fn failure(error: impl std::fmt::Display) -> StorageError {
    StorageError(format!(
        "No se pudieron guardar o leer las conexiones: {error}"
    ))
}

impl ProfileStore for Workspace {
    fn list(&self) -> Result<Vec<Profile>, StorageError> {
        let db = self.db();
        let mut statement = db
            .prepare("SELECT data FROM profile ORDER BY name COLLATE NOCASE, id")
            .map_err(failure)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(failure)?;
        rows.map(|data| serde_json::from_str(&data.map_err(failure)?).map_err(failure))
            .collect()
    }

    fn save(&self, profile: &Profile) -> Result<(), StorageError> {
        let data = serde_json::to_string(profile).map_err(failure)?;
        self.change(|db| {
            db.execute(
                "INSERT INTO profile (id, name, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT (id) DO UPDATE SET name = ?2, data = ?3",
                params![profile.id.0, profile.name, data],
            )
        })
        .map(drop)
        .map_err(failure)
    }

    fn delete(&self, id: &ProfileId) -> Result<(), StorageError> {
        self.change(|db| {
            let transaction = db.unchecked_transaction()?;
            transaction.execute("DELETE FROM history WHERE profile = ?1", [&id.0])?;
            transaction.execute("DELETE FROM tab WHERE profile = ?1", [&id.0])?;
            transaction.execute("DELETE FROM favorite WHERE profile = ?1", [&id.0])?;
            transaction.execute("DELETE FROM folder WHERE profile = ?1", [&id.0])?;
            transaction.execute("DELETE FROM profile WHERE id = ?1", [&id.0])?;
            transaction.commit()
        })
        .map_err(failure)
    }
}

fn history_failure(error: impl std::fmt::Display) -> StorageError {
    StorageError(format!("No se pudo guardar o leer el historial: {error}"))
}

fn tab_failure(error: impl std::fmt::Display) -> StorageError {
    StorageError(format!(
        "No se pudieron guardar o leer las pestañas: {error}"
    ))
}

fn millis(time: Duration) -> i64 {
    i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
}

fn since_epoch(at: SystemTime) -> Duration {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
}

impl HistoryStore for Workspace {
    fn start(&self, id: &ProfileId, text: &str, at: SystemTime) -> Result<i64, StorageError> {
        let at = since_epoch(at);
        self.record(|db| {
            let transaction = db.unchecked_transaction()?;
            transaction.execute(
                "INSERT INTO history (profile, text, started) VALUES (?1, ?2, ?3)",
                params![id.0, text, millis(at)],
            )?;
            let entry = transaction.last_insert_rowid();
            transaction.execute(
                "DELETE FROM history WHERE started < ?1 OR id <=
                 (SELECT id FROM history ORDER BY id DESC LIMIT 1 OFFSET ?2)",
                params![millis(at.saturating_sub(MAX_HISTORY_AGE)), MAX_HISTORY],
            )?;
            transaction.commit()?;
            Ok(entry)
        })
        .map_err(history_failure)
    }

    fn finish(&self, entry: i64, ending: Ending, duration: Duration) -> Result<(), StorageError> {
        let ending = match ending {
            Ending::Done => "done",
            Ending::Failed => "failed",
            Ending::Cancelled => "cancelled",
        };
        self.record(|db| {
            db.execute(
                "UPDATE history SET ending = ?2, duration = ?3 WHERE id = ?1",
                params![entry, ending, millis(duration)],
            )
        })
        .map(drop)
        .map_err(history_failure)
    }

    fn search(
        &self,
        id: &ProfileId,
        filter: &str,
        limit: usize,
    ) -> Result<Vec<Past>, StorageError> {
        let db = self.db();
        let pattern = filter
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        // Con `max`, SQLite toma las demás columnas de esa misma fila.
        let mut statement = db
            .prepare(
                "SELECT max(id) AS last, text, started, ending, duration FROM history
                 WHERE profile = ?1 AND text LIKE '%' || ?2 || '%' ESCAPE '\\'
                 GROUP BY text ORDER BY last DESC LIMIT ?3",
            )
            .map_err(history_failure)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = statement
            .query_map(params![id.0, pattern, limit], |row| {
                let time = |millis: i64| Duration::from_millis(millis.try_into().unwrap_or(0));
                let ending = match row.get::<_, Option<String>>(3)?.as_deref() {
                    Some("done") => Some(Ending::Done),
                    Some("failed") => Some(Ending::Failed),
                    Some("cancelled") => Some(Ending::Cancelled),
                    _ => None,
                };
                let duration = time(row.get::<_, Option<i64>>(4)?.unwrap_or(0));
                Ok(Past {
                    text: row.get(1)?,
                    started: SystemTime::UNIX_EPOCH + time(row.get(2)?),
                    ending: ending.map(|ending| (ending, duration)),
                })
            })
            .map_err(history_failure)?;
        rows.collect::<Result<_, _>>().map_err(history_failure)
    }

    /// También desaparecen de la copia.
    fn clear(&self, id: &ProfileId) -> Result<(), StorageError> {
        self.change(|db| db.execute("DELETE FROM history WHERE profile = ?1", [&id.0]))
            .map(drop)
            .map_err(history_failure)
    }
}

/// Lo que lee [`saved_tab`].
const TAB: &str = "key, title, text, database, file, base, dirty";

fn saved_tab(row: &Row<'_>) -> rusqlite::Result<SavedTab> {
    let file = row.get::<_, Option<String>>(4)?.map(|path| {
        Ok::<_, rusqlite::Error>(SavedFile {
            path: path.into(),
            // SQLite solo tiene enteros con signo.
            base: row.get::<_, Option<i64>>(5)?.map(i64::cast_unsigned),
            dirty: row.get(6)?,
        })
    });
    Ok(SavedTab {
        key: row.get(0)?,
        title: row.get(1)?,
        text: row.get(2)?,
        database: row.get(3)?,
        file: file.transpose()?,
    })
}

impl TabStore for Workspace {
    fn open_tabs(&self, id: &ProfileId) -> Result<(Vec<SavedTab>, usize), StorageError> {
        let db = self.db();
        let mut statement = db
            .prepare(&format!(
                "SELECT {TAB}, changed FROM tab
                 WHERE profile = ?1 AND closed IS NULL ORDER BY id"
            ))
            .map_err(tab_failure)?;
        let rows = statement
            .query_map([&id.0], |row| Ok((saved_tab(row)?, row.get::<_, i64>(7)?)))
            .map_err(tab_failure)?;
        let rows: Vec<_> = rows.collect::<Result<_, _>>().map_err(tab_failure)?;
        let last = rows.iter().enumerate().max_by_key(|(_, (_, at))| *at);
        let last = last.map_or(0, |(index, _)| index);
        Ok((rows.into_iter().map(|(tab, _)| tab).collect(), last))
    }

    fn save_tab(&self, id: &ProfileId, tab: &SavedTab, at: SystemTime) -> Result<(), StorageError> {
        let file = tab.file.as_ref();
        let save = |db: &Connection| {
            db.execute(
                "INSERT INTO tab
                 (key, profile, title, text, changed, database, file, base, dirty)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (key) DO UPDATE
                 SET title = ?3, text = ?4, changed = ?5, database = ?6,
                     file = ?7, base = ?8, dirty = ?9",
                params![
                    tab.key,
                    id.0,
                    tab.title,
                    tab.text,
                    millis(since_epoch(at)),
                    tab.database,
                    file.map(|file| file.path.to_string_lossy()),
                    file.and_then(|file| file.base).map(u64::cast_signed),
                    file.is_some_and(|file| file.dirty),
                ],
            )
        };
        self.record(save).map(drop).map_err(tab_failure)
    }

    fn close_tab(&self, key: &str, at: SystemTime) -> Result<(), StorageError> {
        let at = since_epoch(at);
        let close = |db: &Connection| {
            db.execute(
                "UPDATE tab SET closed = ?2 WHERE key = ?1",
                params![key, millis(at)],
            )?;
            let old = millis(at.saturating_sub(MAX_CLOSED_AGE));
            db.execute("DELETE FROM tab WHERE closed < ?1", [old])
        };
        self.record(close).map(drop).map_err(tab_failure)
    }

    fn reopen_tab(&self, id: &ProfileId) -> Result<Option<SavedTab>, StorageError> {
        let reopen = |db: &Connection| {
            db.query_row(
                &format!(
                    "UPDATE tab SET closed = NULL WHERE id =
                     (SELECT id FROM tab WHERE profile = ?1 AND closed IS NOT NULL
                      AND trim(text) <> '' ORDER BY closed DESC, id DESC LIMIT 1)
                     RETURNING {TAB}"
                ),
                [&id.0],
                saved_tab,
            )
            .optional()
        };
        self.record(reopen).map_err(tab_failure)
    }
}

fn favorite_failure(error: impl std::fmt::Display) -> StorageError {
    StorageError(format!(
        "No se pudieron guardar o leer los favoritos: {error}"
    ))
}

impl FavoriteStore for Workspace {
    fn favorites(&self, id: &ProfileId) -> Result<Vec<Favorite>, StorageError> {
        let db = self.db();
        let mut statement = db
            .prepare("SELECT name, text FROM favorite WHERE profile = ?1 ORDER BY name")
            .map_err(favorite_failure)?;
        let rows = statement
            .query_map([&id.0], |row| {
                Ok(Favorite {
                    name: row.get(0)?,
                    text: row.get(1)?,
                })
            })
            .map_err(favorite_failure)?;
        rows.collect::<Result<_, _>>().map_err(favorite_failure)
    }

    fn save_favorite(
        &self,
        id: &ProfileId,
        favorite: &Favorite,
        replace: bool,
    ) -> Result<Naming, StorageError> {
        let changed = self.change(|db| {
            db.execute(
                "INSERT INTO favorite (profile, name, text) VALUES (?1, ?2, ?3)
                 ON CONFLICT (profile, name) DO UPDATE SET name = ?2, text = ?3 WHERE ?4",
                params![id.0, favorite.name, favorite.text, replace],
            )
        });
        match changed.map_err(favorite_failure)? {
            0 => Ok(Naming::Taken),
            _ => Ok(Naming::Done),
        }
    }

    fn rename_favorite(
        &self,
        id: &ProfileId,
        from: &str,
        to: &str,
    ) -> Result<Naming, StorageError> {
        let renamed = self.change(|db| {
            db.execute(
                "UPDATE favorite SET name = ?3 WHERE profile = ?1 AND name = ?2",
                params![id.0, from, to],
            )
        });
        match renamed {
            Ok(_) => Ok(Naming::Done),
            Err(error) if error.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) => {
                Ok(Naming::Taken)
            }
            Err(error) => Err(favorite_failure(error)),
        }
    }

    fn delete_favorite(&self, id: &ProfileId, name: &str) -> Result<(), StorageError> {
        let delete = "DELETE FROM favorite WHERE profile = ?1 AND name = ?2";
        self.change(|db| db.execute(delete, [&id.0, name]))
            .map(drop)
            .map_err(favorite_failure)
    }
}

fn folder_failure(error: impl std::fmt::Display) -> StorageError {
    StorageError(format!(
        "No se pudo guardar o leer la carpeta de la conexión: {error}"
    ))
}

impl FolderStore for Workspace {
    fn folder(&self, id: &ProfileId) -> Result<FolderState, StorageError> {
        let query = "SELECT data FROM folder WHERE profile = ?1";
        let found = self
            .db()
            .query_row(query, [&id.0], |row| row.get::<_, String>(0));
        match found.optional().map_err(folder_failure)? {
            Some(data) => serde_json::from_str(&data).map_err(folder_failure),
            None => Ok(FolderState::default()),
        }
    }

    fn save_folder(&self, id: &ProfileId, state: &FolderState) -> Result<(), StorageError> {
        let data = serde_json::to_string(state).map_err(folder_failure)?;
        let save = |db: &Connection| {
            db.execute(
                "INSERT INTO folder (profile, data) VALUES (?1, ?2)
                 ON CONFLICT (profile) DO UPDATE SET data = ?2",
                [&id.0, &data],
            )
        };
        self.record(save).map(drop).map_err(folder_failure)
    }

    fn other_roots(&self, id: &ProfileId) -> Result<Vec<PathBuf>, StorageError> {
        let db = self.db();
        let mut statement = db
            .prepare("SELECT data FROM folder WHERE profile <> ?1")
            .map_err(folder_failure)?;
        let rows = statement
            .query_map([&id.0], |row| row.get::<_, String>(0))
            .map_err(folder_failure)?;
        let mut roots = Vec::new();
        for data in rows {
            let data = data.map_err(folder_failure)?;
            let state: FolderState = serde_json::from_str(&data).map_err(folder_failure)?;
            roots.extend(state.root);
        }
        Ok(roots)
    }
}

fn pane_failure(error: impl std::fmt::Display) -> StorageError {
    StorageError(format!(
        "No se pudieron guardar o leer los paneles: {error}"
    ))
}

impl PaneStore for Workspace {
    fn panes(&self) -> Result<Vec<(String, u32)>, StorageError> {
        let db = self.db();
        let mut statement = db
            .prepare("SELECT name, size FROM pane")
            .map_err(pane_failure)?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(pane_failure)?;
        rows.collect::<Result<_, _>>().map_err(pane_failure)
    }

    fn save_pane(&self, name: &str, size: u32) -> Result<(), StorageError> {
        let save = |db: &Connection| {
            db.execute(
                "INSERT INTO pane (name, size) VALUES (?1, ?2)
                 ON CONFLICT (name) DO UPDATE SET size = ?2",
                params![name, size],
            )
        };
        self.record(save).map(drop).map_err(pane_failure)
    }
}

fn setting_failure(error: impl std::fmt::Display) -> StorageError {
    StorageError(format!(
        "No se pudieron guardar o leer las preferencias: {error}"
    ))
}

impl SettingStore for Workspace {
    fn setting(&self, name: &str) -> Result<Option<String>, StorageError> {
        let query = "SELECT value FROM setting WHERE name = ?1";
        let found = self.db().query_row(query, [name], |row| row.get(0));
        found.optional().map_err(setting_failure)
    }

    fn save_setting(&self, name: &str, value: &str) -> Result<(), StorageError> {
        let save = |db: &Connection| {
            db.execute(
                "INSERT INTO setting (name, value) VALUES (?1, ?2)
                 ON CONFLICT (name) DO UPDATE SET value = ?2",
                params![name, value],
            )
        };
        self.record(save).map(drop).map_err(setting_failure)
    }
}

#[cfg(test)]
mod tests {
    use dbv_core::{connector::Target, profile::PasswordMode};

    use super::*;

    fn profile(id: &str, name: &str) -> Profile {
        Profile {
            id: ProfileId(id.into()),
            name: name.into(),
            engine: "postgres".into(),
            target: Target {
                host: "localhost".into(),
                port: 5432,
                options: [("tls".into(), "disable".into())].into(),
                ..Target::default()
            },
            password: PasswordMode::Saved,
            history: true,
            production: false,
            color: None,
        }
    }

    fn open(path: &Path) -> Workspace {
        let (workspace, warning) = Workspace::open(path);
        assert_eq!(warning, None);
        workspace
    }

    fn names(workspace: &Workspace) -> Vec<String> {
        let profiles = workspace.list().unwrap();
        profiles.into_iter().map(|profile| profile.name).collect()
    }

    /// Carpeta con un archivo que contiene «uno», y nada abierto.
    fn saved() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nueva/datos.sqlite");
        open(&path).save(&profile("1", "uno")).unwrap();
        (directory, path)
    }

    #[test]
    fn profiles_saved_before_there_were_colors_are_read() {
        let mut old = serde_json::to_value(profile("1", "uno")).unwrap();
        old.as_object_mut().unwrap().remove("color").unwrap();
        let old: Profile = serde_json::from_value(old).unwrap();
        assert_eq!(old, profile("1", "uno"));
    }

    #[test]
    fn profiles_survive_a_restart() {
        let (_directory, path) = saved();
        assert_eq!(open(&path).list().unwrap(), [profile("1", "uno")]);
    }

    #[test]
    fn saving_again_replaces_and_deleting_forgets() {
        let workspace = Workspace::in_memory();
        workspace.save(&profile("1", "zeta")).unwrap();
        workspace.save(&profile("2", "Beta")).unwrap();
        workspace.save(&profile("1", "alfa")).unwrap();
        assert_eq!(names(&workspace), ["alfa", "Beta"]);
        workspace.delete(&ProfileId("1".into())).unwrap();
        workspace.delete(&ProfileId("1".into())).unwrap();
        assert_eq!(names(&workspace), ["Beta"]);
    }

    #[test]
    fn a_damaged_file_is_set_aside_and_the_copy_recovered() {
        let (_directory, path) = saved();
        fs::write(&path, b"esto no es una base de datos, desde luego").unwrap();
        let (workspace, warning) = Workspace::open(&path);
        assert!(warning.unwrap().contains("última copia"));
        assert_eq!(names(&workspace), ["uno"]);
        let files = fs::read_dir(path.parent().unwrap()).unwrap();
        let aside = files
            .map(|file| file.unwrap())
            .find(|file| file.file_name().to_string_lossy().contains("dañado"))
            .unwrap();
        assert!(fs::read(aside.path()).unwrap().starts_with(b"esto no es"));
        drop(workspace);
        assert_eq!(names(&open(&path)), ["uno"]);
    }

    #[test]
    fn without_a_sound_copy_it_starts_empty() {
        let (_directory, path) = saved();
        for file in [path.clone(), with_suffix(&path, ".copia")] {
            fs::write(file, b"esto no es una base de datos, desde luego").unwrap();
        }
        let (workspace, warning) = Workspace::open(&path);
        assert!(warning.unwrap().contains("de cero"));
        workspace.save(&profile("2", "dos")).unwrap();
        drop(workspace);
        assert_eq!(names(&open(&path)), ["dos"]);
    }

    #[test]
    fn a_newer_file_is_left_alone() {
        let (_directory, path) = saved();
        let db = Connection::open(&path).unwrap();
        db.pragma_update(None, "user_version", VERSION + 1).unwrap();
        drop(db);
        let before = fs::read(&path).unwrap();
        let (workspace, warning) = Workspace::open(&path);
        assert!(warning.unwrap().contains("más nueva"));
        workspace.save(&profile("2", "dos")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn a_place_that_cannot_be_written_does_not_prevent_starting() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("archivo");
        fs::write(&file, "").unwrap();
        let (workspace, warning) = Workspace::open(&file.join("datos.sqlite"));
        assert!(warning.unwrap().contains("no se guardarán"));
        workspace.save(&profile("1", "uno")).unwrap();
        assert_eq!(names(&workspace), ["uno"]);
    }

    fn texts(workspace: &Workspace, id: &str, filter: &str) -> Vec<String> {
        let found = workspace.search(&ProfileId(id.into()), filter, 100);
        found.unwrap().into_iter().map(|past| past.text).collect()
    }

    #[test]
    fn the_history_is_searched_without_repeating() {
        let workspace = Workspace::in_memory();
        let (one, two) = (ProfileId("1".into()), ProfileId("2".into()));
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let first = workspace.start(&one, "select 'a_b'", now).unwrap();
        let wait = Duration::from_millis(12);
        workspace.finish(first, Ending::Failed, wait).unwrap();
        workspace.start(&one, "SELECT 'acb'", now).unwrap();
        workspace.start(&two, "select 2", now).unwrap();
        let again = workspace.start(&one, "select 'a_b'", now).unwrap();
        workspace.finish(again, Ending::Done, wait).unwrap();

        assert_eq!(texts(&workspace, "1", ""), ["select 'a_b'", "SELECT 'acb'"]);
        assert_eq!(texts(&workspace, "1", "A_B"), ["select 'a_b'"]);
        let found = workspace.search(&one, "", 1).unwrap();
        let expected = Past {
            text: "select 'a_b'".into(),
            started: now,
            ending: Some((Ending::Done, wait)),
        };
        assert_eq!(found, [expected]);
        workspace.delete(&one).unwrap();
        assert!(texts(&workspace, "1", "").is_empty());
        assert_eq!(texts(&workspace, "2", ""), ["select 2"]);
    }

    #[test]
    fn old_history_is_forgotten() {
        let workspace = Workspace::in_memory();
        let id = ProfileId("1".into());
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let old = now - MAX_HISTORY_AGE - Duration::from_secs(1);
        workspace.start(&id, "vieja", old).unwrap();
        let insert = "WITH RECURSIVE n(n) AS (VALUES (0) UNION ALL SELECT n + 1 FROM n LIMIT ?1)
             INSERT INTO history (profile, text, started) SELECT '1', 'nueva ' || n, ?2 FROM n";
        let inserted = params![MAX_HISTORY, millis(Duration::from_secs(1_800_000_000))];
        workspace.db().execute(insert, inserted).unwrap();
        workspace.start(&id, "última", now).unwrap();
        assert!(texts(&workspace, "1", "vieja").is_empty());
        let count = |workspace: &Workspace| {
            let all = workspace.search(&id, "", usize::MAX).unwrap();
            (all.len(), all.last().unwrap().text.clone())
        };
        assert_eq!(count(&workspace), (MAX_HISTORY as usize, "nueva 1".into()));
    }

    #[test]
    fn cleared_history_leaves_no_trace_on_disk() {
        let (_directory, path) = saved();
        let workspace = open(&path);
        let id = ProfileId("1".into());
        let text = "select 'muy reservado'";
        workspace.start(&id, text, SystemTime::now()).unwrap();
        workspace.save(&profile("1", "uno")).unwrap();
        let files = [path.clone(), with_suffix(&path, ".copia")];
        let found = |file| {
            let bytes = fs::read(file).unwrap();
            bytes.windows(9).any(|part| part == b"reservado")
        };
        assert!(files.iter().all(found));
        workspace.clear(&id).unwrap();
        assert!(!files.iter().any(found));
    }

    #[test]
    fn a_file_from_the_first_version_is_updated() {
        let (_directory, path) = saved();
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "DROP TABLE history; DROP TABLE tab; DROP TABLE pane; DROP TABLE setting;
             DROP TABLE favorite; DROP TABLE folder;
             PRAGMA user_version = 1",
        )
        .unwrap();
        // Como lo escribía aquella versión.
        db.execute(
            "UPDATE profile SET data = json_remove(data, '$.history')",
            [],
        )
        .unwrap();
        drop(db);
        let workspace = open(&path);
        assert_eq!(workspace.list().unwrap(), [profile("1", "uno")]);
        workspace
            .start(&ProfileId("1".into()), "select 1", SystemTime::now())
            .unwrap();
        assert_eq!(texts(&workspace, "1", ""), ["select 1"]);
    }

    fn tab(key: &str, text: &str) -> SavedTab {
        SavedTab {
            key: key.into(),
            title: "Consulta".into(),
            text: text.into(),
            database: None,
            file: None,
        }
    }

    #[test]
    fn folders_survive_a_restart_and_are_forgotten_with_their_connection() {
        let (_directory, path) = saved();
        let (one, two) = (ProfileId("1".into()), ProfileId("2".into()));
        let workspace = open(&path);
        assert_eq!(workspace.folder(&one).unwrap(), FolderState::default());
        let state = FolderState {
            root: Some("/consultas/uno".into()),
            order: [("".into(), vec!["b.sql".into(), "a.sql".into()])].into(),
            open: ["informes".into()].into(),
            databases: [("a.sql".into(), "ventas".into())].into(),
        };
        workspace.save_folder(&one, &state).unwrap();
        drop(workspace);

        let workspace = open(&path);
        assert_eq!(workspace.folder(&one).unwrap(), state);
        let roots = workspace.other_roots(&two).unwrap();
        assert_eq!(roots, [PathBuf::from("/consultas/uno")]);
        assert!(workspace.other_roots(&one).unwrap().is_empty());
        workspace.delete(&one).unwrap();
        assert!(workspace.other_roots(&two).unwrap().is_empty());
    }

    #[test]
    fn favorites_survive_a_restart_and_keep_their_names_apart() {
        let (_directory, path) = saved();
        let (one, two) = (ProfileId("1".into()), ProfileId("2".into()));
        let favorite = |name: &str, text: &str| Favorite {
            name: name.into(),
            text: text.into(),
        };
        let workspace = open(&path);
        let save = |id, name, text, replace| {
            let saved = workspace.save_favorite(id, &favorite(name, text), replace);
            saved.unwrap()
        };
        assert_eq!(save(&one, "ventas", "select 1", false), Naming::Done);
        assert_eq!(save(&one, "Altas", "select 2", false), Naming::Done);
        assert_eq!(save(&two, "ventas", "select 3", false), Naming::Done);
        assert_eq!(save(&one, "Ventas", "select 4", false), Naming::Taken);
        let all = workspace.favorites(&one).unwrap();
        assert_eq!(
            all,
            [
                favorite("Altas", "select 2"),
                favorite("ventas", "select 1")
            ]
        );
        assert_eq!(save(&one, "Ventas", "select 4", true), Naming::Done);

        let rename = |from, to| workspace.rename_favorite(&one, from, to).unwrap();
        assert_eq!(rename("Altas", "VENTAS"), Naming::Taken);
        assert_eq!(rename("Altas", "altas"), Naming::Done);
        workspace.delete_favorite(&one, "nada").unwrap();
        drop(workspace);

        let workspace = open(&path);
        let all = workspace.favorites(&one).unwrap();
        assert_eq!(
            all,
            [
                favorite("altas", "select 2"),
                favorite("Ventas", "select 4")
            ]
        );
        workspace.delete_favorite(&one, "altas").unwrap();
        assert_eq!(workspace.favorites(&one).unwrap().len(), 1);
        workspace.delete(&one).unwrap();
        assert!(workspace.favorites(&one).unwrap().is_empty());
        assert_eq!(workspace.favorites(&two).unwrap().len(), 1);
    }

    #[test]
    fn panes_survive_a_restart() {
        let (_directory, path) = saved();
        let workspace = open(&path);
        workspace.save_pane("editor", 200).unwrap();
        workspace.save_pane("editor", 300).unwrap();
        drop(workspace);
        assert_eq!(open(&path).panes().unwrap(), [("editor".into(), 300)]);
    }

    #[test]
    fn settings_survive_a_restart() {
        let (_directory, path) = saved();
        let workspace = open(&path);
        assert_eq!(workspace.setting("tema").unwrap(), None);
        workspace.save_setting("tema", "claro").unwrap();
        workspace.save_setting("tema", "oscuro").unwrap();
        drop(workspace);
        assert_eq!(open(&path).setting("tema").unwrap(), Some("oscuro".into()));
    }

    #[test]
    fn open_tabs_survive_a_restart() {
        let (_directory, path) = saved();
        let id = ProfileId("1".into());
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let workspace = open(&path);
        workspace.save_tab(&id, &tab("a", "uno"), at(1)).unwrap();
        workspace.save_tab(&id, &tab("b", "dos"), at(2)).unwrap();
        workspace.save_tab(&id, &tab("c", "tres"), at(3)).unwrap();
        workspace
            .save_tab(&id, &tab("b", "dos y medio"), at(4))
            .unwrap();
        let other = SavedTab {
            database: Some("otra".into()),
            file: Some(SavedFile {
                path: "/consultas/uno/c.sql".into(),
                base: Some(u64::MAX - 1),
                dirty: true,
            }),
            ..tab("c", "tres")
        };
        workspace.save_tab(&id, &other, at(3)).unwrap();
        workspace.close_tab("a", at(5)).unwrap();
        drop(workspace);

        let workspace = open(&path);
        let (tabs, last) = workspace.open_tabs(&id).unwrap();
        assert_eq!(tabs, [tab("b", "dos y medio"), other]);
        assert_eq!(last, 0);
        let second = ProfileId("2".into());
        assert_eq!(workspace.open_tabs(&second).unwrap(), (Vec::new(), 0));
        workspace.delete(&id).unwrap();
        assert!(workspace.open_tabs(&id).unwrap().0.is_empty());
    }

    #[test]
    fn a_closed_tab_can_be_reopened_for_a_week() {
        let workspace = Workspace::in_memory();
        let id = ProfileId("1".into());
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        for (key, text) in [("a", "uno"), ("b", "dos"), ("c", " ")] {
            workspace.save_tab(&id, &tab(key, text), start).unwrap();
            workspace.close_tab(key, start).unwrap();
        }
        // La vacía no interesa.
        assert_eq!(workspace.reopen_tab(&id).unwrap(), Some(tab("b", "dos")));
        assert_eq!(workspace.open_tabs(&id).unwrap().0, [tab("b", "dos")]);
        let late = start + MAX_CLOSED_AGE + Duration::from_secs(1);
        workspace.close_tab("b", late).unwrap();
        assert_eq!(workspace.reopen_tab(&id).unwrap(), Some(tab("b", "dos")));
        assert_eq!(workspace.reopen_tab(&id).unwrap(), None);
    }
}
