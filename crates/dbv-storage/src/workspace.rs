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

use dbv_core::profile::{Profile, ProfileId, ProfileStore, StorageError};
use rusqlite::{Connection, ErrorCode, OpenFlags, params};

/// Versión del formato. Cada cambio añade un paso a [`migrate`].
const VERSION: u32 = 1;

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
    fn change(
        &self,
        change: impl FnOnce(&Connection) -> rusqlite::Result<usize>,
    ) -> Result<(), StorageError> {
        let db = self.db();
        change(&db).map_err(failure)?;
        if let Some(backup) = &self.backup {
            let _ = copy(&db, backup);
        }
        Ok(())
    }
}

fn open_file(path: &Path, backup: &Path) -> Result<Connection, Problem> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory).map_err(|error| Problem::Unusable(error.to_string()))?;
    }
    let mut db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(2))?;
    check(&db)?;
    let version: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > VERSION {
        return Err(Problem::Unusable(
            "lo creó una versión más nueva de DBViewer".into(),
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
    }

    fn delete(&self, id: &ProfileId) -> Result<(), StorageError> {
        self.change(|db| db.execute("DELETE FROM profile WHERE id = ?1", [&id.0]))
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
}
