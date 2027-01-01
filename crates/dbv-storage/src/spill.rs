//! Páginas de resultados en archivos temporales cifrados.
//!
//! Cada resultado usa un archivo sin nombre, que el sistema borra al cerrarlo
//! aunque la aplicación termine de golpe. La clave solo existe en memoria.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use dbv_core::{
    page::Page,
    results::{Spill, SpillFactory, SpillRef, StoreError},
};

/// Crea archivos temporales cifrados con un límite de disco común.
pub struct EncryptedSpills {
    directory: PathBuf,
    quota: Arc<Quota>,
}

struct Quota {
    limit: u64,
    used: AtomicU64,
}

impl Quota {
    fn reserve(&self, bytes: u64) -> Result<(), StoreError> {
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes).filter(|total| *total <= self.limit)
            })
            .map(drop)
            .map_err(|_| StoreError::DiskLimit)
    }

    fn release(&self, bytes: u64) {
        self.used.fetch_sub(bytes, Ordering::Relaxed);
    }
}

impl EncryptedSpills {
    /// Límite por defecto para todos los resultados juntos: 2 GB.
    pub const DEFAULT_LIMIT: u64 = 2 * 1024 * 1024 * 1024;

    pub fn new(directory: impl Into<PathBuf>, limit: u64) -> Self {
        Self {
            directory: directory.into(),
            quota: Arc::new(Quota {
                limit,
                used: AtomicU64::new(0),
            }),
        }
    }

    /// Bytes que ocupan ahora los archivos temporales.
    pub fn used(&self) -> u64 {
        self.quota.used.load(Ordering::Relaxed)
    }
}

impl SpillFactory for EncryptedSpills {
    fn create(&self) -> Result<Box<dyn Spill>, StoreError> {
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(|error| StoreError::Io(error.to_string()))?;
        let file = tempfile::tempfile_in(&self.directory).map_err(io_error)?;
        Ok(Box::new(EncryptedFile {
            cipher: ChaCha20Poly1305::new(&key.into()),
            state: Mutex::new(FileState { file, end: 0 }),
            quota: self.quota.clone(),
        }))
    }
}

struct EncryptedFile {
    cipher: ChaCha20Poly1305,
    state: Mutex<FileState>,
    quota: Arc<Quota>,
}

struct FileState {
    file: File,
    end: u64,
}

impl EncryptedFile {
    fn lock(&self) -> MutexGuard<'_, FileState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// La posición no se repite dentro de un archivo y cada archivo tiene su clave,
/// así que sirve como nonce único.
fn nonce(offset: u64) -> Nonce {
    let mut bytes = [0; 12];
    bytes[4..].copy_from_slice(&offset.to_be_bytes());
    bytes.into()
}

impl Spill for EncryptedFile {
    fn write(&self, page: &Page) -> Result<SpillRef, StoreError> {
        let plain = postcard::to_stdvec(page).map_err(|error| StoreError::Io(error.to_string()))?;
        let mut state = self.lock();
        let offset = state.end;
        let sealed = self
            .cipher
            .encrypt(&nonce(offset), Payload::from(plain.as_slice()))
            .map_err(|_| StoreError::Io("no se pudo cifrar la página".into()))?;
        let len = sealed.len() as u64;
        self.quota.reserve(len)?;
        // Avanza antes de escribir: si la escritura falla a medias, la posición
        // no se reutiliza con otro contenido.
        state.end += len;
        state.file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        state.file.write_all(&sealed).map_err(io_error)?;
        Ok(SpillRef { offset, len })
    }

    fn read(&self, at: SpillRef) -> Result<Page, StoreError> {
        let mut sealed = vec![0; at.len as usize];
        {
            let mut state = self.lock();
            state
                .file
                .seek(SeekFrom::Start(at.offset))
                .map_err(io_error)?;
            state.file.read_exact(&mut sealed).map_err(io_error)?;
        }
        let plain = self
            .cipher
            .decrypt(&nonce(at.offset), Payload::from(sealed.as_slice()))
            .map_err(|_| StoreError::Io("la página guardada está dañada".into()))?;
        postcard::from_bytes(&plain).map_err(|error| StoreError::Io(error.to_string()))
    }
}

impl Drop for EncryptedFile {
    fn drop(&mut self) {
        let end = self.lock().end;
        self.quota.release(end);
    }
}

fn io_error(error: io::Error) -> StoreError {
    StoreError::Io(error.to_string())
}

#[cfg(test)]
mod tests {
    use dbv_core::{
        page::PageBuilder,
        value::{TemporalKind, Value},
    };

    use super::*;

    fn page(first_row: u64) -> Page {
        let mut builder = PageBuilder::new(first_row, 4);
        for n in 0..50 {
            builder.push_row([
                Value::Int(n),
                Value::Text(format!("secreto-{n}")),
                Value::Temporal {
                    kind: TemporalKind::Date,
                    text: "2026-01-01".into(),
                },
                Value::Document(vec![("a".into(), Value::List(vec![Value::Null]))]),
            ]);
        }
        builder.finish()
    }

    fn file(limit: u64) -> EncryptedFile {
        EncryptedFile {
            cipher: ChaCha20Poly1305::new(&[7; 32].into()),
            state: Mutex::new(FileState {
                file: tempfile::tempfile().unwrap(),
                end: 0,
            }),
            quota: Arc::new(Quota {
                limit,
                used: AtomicU64::new(0),
            }),
        }
    }

    fn contents(file: &EncryptedFile) -> Vec<u8> {
        let mut state = file.lock();
        let mut bytes = Vec::new();
        state.file.seek(SeekFrom::Start(0)).unwrap();
        state.file.read_to_end(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn pages_come_back_in_any_order() {
        let spill = file(u64::MAX);
        let first = spill.write(&page(0)).unwrap();
        let second = spill.write(&page(50)).unwrap();
        assert_eq!(spill.read(second).unwrap(), page(50));
        assert_eq!(spill.read(first).unwrap(), page(0));
    }

    #[test]
    fn the_file_does_not_reveal_the_data() {
        let spill = file(u64::MAX);
        spill.write(&page(0)).unwrap();
        let bytes = contents(&spill);
        assert!(!bytes.is_empty());
        assert!(!bytes.windows(7).any(|window| window == b"secreto"));
    }

    #[test]
    fn damaged_pages_are_rejected() {
        let spill = file(u64::MAX);
        let at = spill.write(&page(0)).unwrap();
        {
            let mut state = spill.lock();
            state.file.seek(SeekFrom::Start(10)).unwrap();
            state.file.write_all(&[0xFF; 4]).unwrap();
        }
        assert!(matches!(spill.read(at), Err(StoreError::Io(_))));
    }

    #[test]
    fn the_disk_limit_is_shared_and_returned() {
        let one = {
            let spill = file(u64::MAX);
            spill.write(&page(0)).unwrap().len
        };
        let spills = EncryptedSpills::new(std::env::temp_dir(), one);
        let first = spills.create().unwrap();
        first.write(&page(0)).unwrap();
        let second = spills.create().unwrap();
        assert_eq!(second.write(&page(0)), Err(StoreError::DiskLimit));
        drop(first);
        assert_eq!(spills.used(), 0);
        second.write(&page(0)).unwrap();
    }
}
