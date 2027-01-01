//! Archivos exportados.

use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

use dbv_core::export::Output;
use tempfile::NamedTempFile;

/// Escribe al lado del destino y lo sustituye de una vez al terminar.
pub struct ExportFile {
    file: NamedTempFile,
    path: PathBuf,
}

impl ExportFile {
    pub fn create(path: &Path) -> io::Result<Self> {
        let directory = path.parent().unwrap_or(Path::new("."));
        Ok(Self {
            file: NamedTempFile::with_prefix_in(".dbviewer-", directory)?,
            path: path.to_owned(),
        })
    }
}

impl Write for ExportFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Output for ExportFile {
    fn finish(self: Box<Self>) -> io::Result<()> {
        self.file.as_file().sync_all()?;
        self.file.persist(&self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn the_previous_file_stays_until_the_new_one_is_ready() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("ventas.csv");
        fs::write(&path, "antes").unwrap();

        let mut abandoned = ExportFile::create(&path).unwrap();
        abandoned.write_all(b"a medias").unwrap();
        drop(abandoned);
        assert_eq!(fs::read_to_string(&path).unwrap(), "antes");

        let mut file = Box::new(ExportFile::create(&path).unwrap());
        file.write_all(b"nuevo").unwrap();
        file.finish().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "nuevo");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}
