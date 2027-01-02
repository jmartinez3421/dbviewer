//! Archivos de consultas en el disco del usuario.

use std::{
    fs::{self, File},
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
};

use dbv_core::files::{Disk, DiskError, Entry, Stamp};
use tempfile::NamedTempFile;

/// Más allá, el editor deja de ser cómodo.
const MAX_SIZE: u64 = 10 << 20;

type Discard = Box<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

pub struct LocalDisk {
    home: PathBuf,
    discard: Discard,
}

impl LocalDisk {
    /// `home` no hace falta que exista.
    pub fn new(home: PathBuf) -> Self {
        Self::with_discard(home, trash)
    }

    /// Con otra papelera.
    pub fn with_discard(
        home: PathBuf,
        discard: impl Fn(&Path) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            home,
            discard: Box::new(discard),
        }
    }
}

#[cfg(target_os = "macos")]
fn trash(path: &Path) -> Result<(), String> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};

    let path = path.to_str().ok_or("el nombre no es texto")?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| error.localizedDescription().to_string())
}

#[cfg(not(target_os = "macos"))]
fn trash(path: &Path) -> Result<(), String> {
    let output = std::process::Command::new("gio")
        .args(["trash", "--"])
        .arg(path)
        .output()
        .map_err(|_| "este sistema no tiene papelera")?;
    match output.status.success() {
        true => Ok(()),
        false => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
    }
}

fn failure(error: std::io::Error) -> DiskError {
    match error.kind() {
        ErrorKind::NotFound => DiskError::Missing,
        ErrorKind::AlreadyExists => DiskError::Taken,
        ErrorKind::PermissionDenied => {
            DiskError::Failed("El sistema no da permiso para usar ese archivo o carpeta.".into())
        }
        _ => DiskError::Failed(error.to_string()),
    }
}

fn stamp(file: &fs::Metadata) -> Stamp {
    Stamp {
        modified: file.modified().ok(),
        size: file.len(),
    }
}

/// Dos nombres pueden ser el mismo archivo: macOS no distingue las mayúsculas.
#[cfg(unix)]
fn is_same(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(not(unix))]
fn is_same(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    false
}

impl Disk for LocalDisk {
    fn home(&self) -> &Path {
        &self.home
    }

    fn entries(&self, folder: &Path) -> Result<Vec<Entry>, DiskError> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(folder).map_err(failure)? {
            let entry = entry.map_err(failure)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let kind = entry.file_type().map_err(failure)?;
            // Un enlace es lo que haya al otro lado.
            let folder = match kind.is_symlink() {
                true => fs::metadata(entry.path()).is_ok_and(|target| target.is_dir()),
                false => kind.is_dir(),
            };
            entries.push(Entry { name, folder });
        }
        Ok(entries)
    }

    fn stamp(&self, path: &Path) -> Result<Stamp, DiskError> {
        fs::metadata(path).map(|file| stamp(&file)).map_err(failure)
    }

    fn read(&self, path: &Path) -> Result<(String, Stamp), DiskError> {
        // Antes que el contenido: si cambia entretanto, se volverá a leer.
        let stamp = self.stamp(path)?;
        if stamp.size > MAX_SIZE {
            let message = "Pesa más de 10 MB, demasiado para el editor. Puedes ejecutarlo con «Ejecutar un archivo SQL».";
            return Err(DiskError::Failed(message.into()));
        }
        match String::from_utf8(fs::read(path).map_err(failure)?) {
            Ok(text) => Ok((text, stamp)),
            Err(_) => Err(DiskError::Failed("No es un texto en UTF-8.".into())),
        }
    }

    fn create_folder(&self, path: &Path) -> Result<(), DiskError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(failure)?;
        }
        fs::create_dir(path).map_err(failure)
    }

    fn create(&self, path: &Path, text: &str) -> Result<Stamp, DiskError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(failure)?;
        }
        let mut file = File::create_new(path).map_err(failure)?;
        file.write_all(text.as_bytes()).map_err(failure)?;
        file.metadata().map(|file| stamp(&file)).map_err(failure)
    }

    fn replace(&self, path: &Path, text: &str) -> Result<Stamp, DiskError> {
        // Si es un enlace, cambia el archivo al que lleva.
        let path = fs::canonicalize(path).map_err(failure)?;
        let permissions = fs::metadata(&path).map_err(failure)?.permissions();
        if permissions.readonly() {
            return Err(DiskError::Failed("El archivo es de solo lectura.".into()));
        }
        let folder = path.parent().unwrap_or(&path);
        let mut file = NamedTempFile::new_in(folder).map_err(failure)?;
        file.write_all(text.as_bytes()).map_err(failure)?;
        file.as_file()
            .set_permissions(permissions)
            .map_err(failure)?;
        file.as_file().sync_all().map_err(failure)?;
        let file = file.persist(&path).map_err(|error| failure(error.error))?;
        file.metadata().map(|file| stamp(&file)).map_err(failure)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), DiskError> {
        let old = fs::symlink_metadata(from).map_err(failure)?;
        if fs::symlink_metadata(to).is_ok_and(|new| !is_same(&old, &new)) {
            return Err(DiskError::Taken);
        }
        fs::rename(from, to).map_err(failure)
    }

    fn discard(&self, path: &Path) -> Result<(), DiskError> {
        fs::symlink_metadata(path).map_err(failure)?;
        (self.discard)(path).map_err(DiskError::Failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk() -> (tempfile::TempDir, LocalDisk) {
        let directory = tempfile::tempdir().unwrap();
        let disk = LocalDisk::new(directory.path().join("Ferroquery"));
        (directory, disk)
    }

    #[test]
    fn nothing_is_replaced_without_asking() {
        let (_directory, disk) = disk();
        let (a, b) = (disk.home().join("ventas/a.sql"), disk.home().join("b.sql"));
        disk.create(&a, "uno").unwrap();
        disk.create(&b, "dos").unwrap();
        assert_eq!(disk.create(&a, "tres"), Err(DiskError::Taken));
        assert_eq!(disk.rename(&a, &b), Err(DiskError::Taken));
        let folder = disk.home().join("ventas");
        assert_eq!(disk.create_folder(&folder), Err(DiskError::Taken));
        // Una carpeta vacía tampoco desaparece debajo de otra.
        let empty = disk.home().join("vacía");
        disk.create_folder(&empty).unwrap();
        assert_eq!(disk.rename(&folder, &empty), Err(DiskError::Taken));
        assert_eq!(disk.read(&a).unwrap().0, "uno");
        assert_eq!(disk.read(&b).unwrap().0, "dos");
        assert_eq!(
            disk.replace(&folder.join("no"), ""),
            Err(DiskError::Missing)
        );
    }

    #[test]
    fn only_the_case_of_a_name_can_change() {
        let (_directory, disk) = disk();
        let (old, new) = (disk.home().join("a.sql"), disk.home().join("A.sql"));
        disk.create(&old, "uno").unwrap();
        disk.rename(&old, &new).unwrap();
        let names: Vec<_> = disk.entries(disk.home()).unwrap();
        assert_eq!(names[0].name, "A.sql");
    }

    #[test]
    fn hidden_files_are_not_listed() {
        let (_directory, disk) = disk();
        disk.create(&disk.home().join(".git/config"), "").unwrap();
        disk.create(&disk.home().join("a.sql"), "").unwrap();
        let expected = Entry {
            name: "a.sql".into(),
            folder: false,
        };
        assert_eq!(disk.entries(disk.home()).unwrap(), [expected]);
        let missing = disk.entries(&disk.home().join("nada"));
        assert_eq!(missing, Err(DiskError::Missing));
    }

    #[cfg(unix)]
    #[test]
    fn replacing_keeps_links_and_permissions() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let (_directory, disk) = disk();
        let (file, link) = (disk.home().join("a.sql"), disk.home().join("b.sql"));
        disk.create(&file, "uno").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&file, &link).unwrap();
        let stamp = disk.replace(&link, "dos").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(disk.read(&file).unwrap(), ("dos".into(), stamp));
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
    }

    #[test]
    fn what_is_not_text_is_not_read() {
        let (_directory, disk) = disk();
        let path = disk.home().join("a.sql");
        disk.create(&path, "").unwrap();
        fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        let Err(DiskError::Failed(reason)) = disk.read(&path) else {
            panic!("se leyó");
        };
        assert!(reason.contains("UTF-8"));
    }

    /// Deja un archivo en la papelera de verdad.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "usa la papelera del sistema"]
    fn discarded_files_go_to_the_trash() {
        let (_directory, disk) = disk();
        let path = disk.home().join("prueba de Ferroquery.sql");
        disk.create(&path, "").unwrap();
        disk.discard(&path).unwrap();
        assert_eq!(disk.stamp(&path), Err(DiskError::Missing));
        assert_eq!(disk.discard(&path), Err(DiskError::Missing));
    }
}
