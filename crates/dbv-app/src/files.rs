//! Archivos de consultas de una conexión: la carpeta, su orden y su contenido.
//!
//! Cada operación lee el disco y devuelve cómo ha quedado todo, así que nunca se
//! trabaja sobre una copia antigua.

use std::{
    collections::BTreeSet,
    mem,
    path::{Path, PathBuf},
    sync::Arc,
};

use dbv_core::{
    capabilities::Language,
    connector::BoxFuture,
    files::{Disk, DiskError, Entry, FolderState, Stamp},
    migrate::Script,
    profile::{ProfileId, StorageError},
    tabs::Journal,
};

use crate::journal::Queue;

/// Un archivo o una carpeta a la vista.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Desde la carpeta de la conexión, con `/`.
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub folder: bool,
    pub open: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub root: PathBuf,
    /// La carpeta está en el disco.
    pub exists: bool,
    /// Estaba, pero ya no se encuentra.
    pub lost: bool,
    pub rows: Vec<Row>,
    /// Alguna carpeta que no se pudo leer.
    pub failure: Option<String>,
}

/// Dónde queda lo que se mueve a una carpeta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// Donde le toque.
    Any,
    Before(String),
    Last,
}

/// Lo que había en un archivo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contents {
    pub text: String,
    pub print: u64,
    pub stamp: Stamp,
    /// En la que se usó por última vez, si se sabe.
    pub database: Option<String>,
}

/// Cómo está un archivo desde la última vez que se miró.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Look {
    Same,
    Missing,
    Changed(Contents),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Saved {
    Done(Stamp),
    /// Otro programa lo cambió. No se ha escrito nada.
    Changed,
}

/// Huella de un texto. Se guarda en disco: no puede cambiar entre versiones.
pub fn fingerprint(text: &str) -> u64 {
    // FNV-1a. Solo detecta cambios: no protege de nadie.
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[derive(Clone)]
pub struct Files {
    queue: Queue,
    disk: Arc<dyn Disk>,
    profile: ProfileId,
    /// Da nombre a la carpeta si no se elige otra.
    name: String,
    language: Language,
}

type Reply<T> = BoxFuture<'static, Result<T, StorageError>>;

impl Files {
    pub(crate) fn new(
        queue: Queue,
        disk: Arc<dyn Disk>,
        profile: ProfileId,
        name: String,
        language: Language,
    ) -> Self {
        Self {
            queue,
            disk,
            profile,
            name,
            language,
        }
    }

    /// Terminaciones de los archivos que se ven. La primera es la de los nuevos.
    fn extensions(&self) -> &'static [&'static str] {
        match self.language {
            Language::Sql => &[".sql"],
            Language::MongoDb => &[".js", ".mongodb"],
            Language::Redis => &[".redis"],
        }
    }

    fn is_listed(&self, entry: &Entry) -> bool {
        entry.folder || self.has_extension(&entry.name)
    }

    fn has_extension(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        self.extensions().iter().any(|end| name.ends_with(end))
    }

    pub fn list(&self) -> Reply<Listing> {
        self.change(|_, _| Ok(())).map_first()
    }

    /// Abre o cierra una carpeta.
    pub fn toggle(&self, path: &str) -> Reply<Listing> {
        let path = path.to_owned();
        self.change(move |_, folder| {
            if !folder.state.open.remove(&path) {
                folder.state.open.insert(path);
            }
            Ok(())
        })
        .map_first()
    }

    /// Usa otra carpeta, que ya existe. Lo que hubiera en la anterior se queda en ella.
    pub fn choose(&self, root: PathBuf) -> Reply<Listing> {
        self.change(move |_, folder| {
            if folder.root != root {
                folder.state = FolderState::default();
                folder.root = root;
            }
            Ok(())
        })
        .map_first()
    }

    /// Crea un archivo y devuelve su ruta en el disco. Añade la terminación si falta.
    pub fn create(&self, parent: &str, name: &str, text: &str) -> Reply<(Listing, PathBuf)> {
        let (parent, text) = (parent.to_owned(), text.to_owned());
        let name = self.file_name(name);
        self.change(move |files, folder| {
            let name = name?;
            let path = folder.at(&join(&parent, &name));
            let created = files.disk.create(&path, &text);
            created.map_err(|error| explain(error, &name))?;
            folder.reveal(&parent);
            Ok(path)
        })
    }

    pub fn create_folder(&self, parent: &str, name: &str) -> Reply<Listing> {
        let (parent, name) = (parent.to_owned(), check_name(name));
        self.change(move |files, folder| {
            let name = name?;
            let path = join(&parent, &name);
            let created = files.disk.create_folder(&folder.at(&path));
            created.map_err(|error| explain(error, &name))?;
            folder.reveal(&parent);
            folder.state.open.insert(path);
            Ok(())
        })
        .map_first()
    }

    /// Devuelve las rutas en el disco de antes y de después.
    pub fn rename(
        &self,
        path: &str,
        is_folder: bool,
        name: &str,
    ) -> Reply<(Listing, (PathBuf, PathBuf))> {
        let from = path.to_owned();
        let name = match is_folder {
            true => check_name(name),
            false => self.file_name(name),
        };
        self.change(move |files, folder| {
            let name = name?;
            let (parent, old) = split(&from);
            let to = join(parent, &name);
            let paths = (folder.at(&from), folder.at(&to));
            let renamed = files.disk.rename(&paths.0, &paths.1);
            renamed.map_err(|error| explain(error, &name))?;
            if let Some(order) = folder.state.order.get_mut(parent) {
                for known in order.iter_mut().filter(|known| *known == old) {
                    known.clone_from(&name);
                }
            }
            folder.moved(&from, &to);
            Ok(paths)
        })
    }

    /// Lleva algo a una carpeta, o lo cambia de sitio en la suya. Devuelve las rutas en
    /// el disco de antes y de después.
    pub fn relocate(
        &self,
        path: &str,
        parent: &str,
        place: Place,
    ) -> Reply<(Listing, (PathBuf, PathBuf))> {
        let (from, parent) = (path.to_owned(), parent.to_owned());
        self.change(move |files, folder| {
            let (old_parent, name) = split(&from);
            if is_within(&parent, &from) {
                let message = "Una carpeta no se puede meter dentro de sí misma.";
                return Err(StorageError(message.into()));
            }
            let to = join(&parent, name);
            let paths = (folder.at(&from), folder.at(&to));
            if old_parent != parent {
                let moved = files.disk.rename(&paths.0, &paths.1);
                moved.map_err(|error| explain(error, name))?;
                if let Some(order) = folder.state.order.get_mut(old_parent) {
                    order.retain(|known| known != name);
                }
                folder.moved(&from, &to);
            }
            if place != Place::Any && place != Place::Before(name.to_owned()) {
                let entries = files.entries(folder, &parent);
                let entries = entries.map_err(|error| explain(error, &parent))?;
                let names = entries.into_iter().map(|entry| entry.name);
                let mut names: Vec<_> = names.filter(|known| known != name).collect();
                let index = match &place {
                    Place::Before(next) => names.iter().position(|known| known == next),
                    _ => None,
                };
                names.insert(index.unwrap_or(names.len()), name.to_owned());
                folder.state.order.insert(parent, names);
            }
            Ok(paths)
        })
    }

    /// Lleva algo a la papelera. Devuelve la ruta que tenía en el disco.
    pub fn discard(&self, path: &str) -> Reply<(Listing, PathBuf)> {
        let path = path.to_owned();
        self.change(move |files, folder| {
            let (parent, name) = split(&path);
            let gone = folder.at(&path);
            match files.disk.discard(&gone) {
                // Alguien se adelantó.
                Ok(()) | Err(DiskError::Missing) => {}
                Err(error) => return Err(explain(error, name)),
            }
            if let Some(order) = folder.state.order.get_mut(parent) {
                order.retain(|known| known != name);
            }
            folder.state.open.retain(|open| !is_within(open, &path));
            folder.state.order.retain(|key, _| !is_within(key, &path));
            let databases = &mut folder.state.databases;
            databases.retain(|known, _| !is_within(known, &path));
            Ok(gone)
        })
    }

    pub fn read(&self, path: &Path) -> Reply<Contents> {
        let (this, path) = (self.clone(), path.to_owned());
        self.queue.ask(move |store| {
            let read = contents(&*this.disk, &path);
            let mut contents = read.map_err(|error| explain(error, &label(&path)))?;
            let mut state = store.folder(&this.profile)?;
            let known = state.relative(&path);
            contents.database = known.and_then(|path| state.databases.remove(&path));
            Ok(contents)
        })
    }

    /// Recuerda en qué base de datos se usa un archivo, si está en la carpeta.
    pub fn set_database(&self, path: &Path, name: String) -> Reply<()> {
        let (profile, path) = (self.profile.clone(), path.to_owned());
        self.queue.ask(move |store| {
            let mut state = store.folder(&profile)?;
            let Some(path) = state.relative(&path) else {
                return Ok(());
            };
            if state.databases.insert(path, name.clone()).as_ref() == Some(&name) {
                return Ok(());
            }
            store.save_folder(&profile, &state)
        })
    }

    /// Guarda consultas de otra aplicación, con sus carpetas. Devuelve cuántas y los
    /// motivos de las que no se pudieron.
    pub(crate) fn add_all(&self, scripts: Vec<Script>) -> Reply<(usize, Vec<String>)> {
        let added = self.change(move |files, folder| {
            let (mut count, mut failures) = (0, Vec::new());
            for mut script in scripts {
                // DBeaver guarda como `.sql` los de todos los motores.
                if !files.has_extension(&script.path) {
                    let stem = script.path.trim_end_matches(".sql");
                    script.path = format!("{stem}{}", files.extensions()[0]);
                }
                match add(&*files.disk, &folder.root, &script) {
                    Ok(path) => {
                        count += 1;
                        if let Some(database) = &script.database {
                            let databases = &mut folder.state.databases;
                            databases.insert(path, database.clone());
                        }
                    }
                    Err(error) => failures.push(error.0),
                }
            }
            Ok((count, failures))
        });
        Box::pin(async move { added.await.map(|(_, added)| added) })
    }

    /// Mira si un archivo ha cambiado. Solo lo lee si puede que sí.
    pub fn look(&self, path: &Path, known: Option<Stamp>) -> Reply<Look> {
        let (disk, path) = (self.disk.clone(), path.to_owned());
        self.queue.ask(move |_| {
            let look = disk.stamp(&path).and_then(|stamp| match known {
                Some(known) if known == stamp => Ok(Look::Same),
                _ => contents(&*disk, &path).map(Look::Changed),
            });
            match look {
                Err(DiskError::Missing) => Ok(Look::Missing),
                look => look.map_err(|error| explain(error, &label(&path))),
            }
        })
    }

    /// Guarda un texto si en el archivo sigue lo que se leyó, que es `base`. Si ya no
    /// existe, lo vuelve a crear.
    pub fn save(&self, path: &Path, text: &str, base: Option<u64>) -> Reply<Saved> {
        let (disk, path, text) = (self.disk.clone(), path.to_owned(), text.to_owned());
        self.queue.ask(move |_| {
            let saved = match contents(&*disk, &path) {
                Ok(found) if found.text == text => Ok(found.stamp),
                Ok(found) if Some(found.print) != base => return Ok(Saved::Changed),
                Ok(_) => disk.replace(&path, &text),
                Err(DiskError::Missing) => disk.create(&path, &text),
                Err(error) => Err(error),
            };
            let saved = saved.map_err(|error| explain(error, &label(&path)))?;
            Ok(Saved::Done(saved))
        })
    }

    fn file_name(&self, name: &str) -> Result<String, StorageError> {
        let mut name = check_name(name)?;
        if !self.has_extension(&name) {
            name.push_str(self.extensions()[0]);
        }
        Ok(name)
    }

    /// Hace un cambio, lo apunta y lee cómo queda.
    fn change<T: Send + 'static>(
        &self,
        change: impl FnOnce(&Self, &mut Folder) -> Result<T, StorageError> + Send + 'static,
    ) -> Reply<(Listing, T)> {
        let this = self.clone();
        self.queue.ask(move |store| {
            let saved = store.folder(&this.profile)?;
            let mut folder = Folder {
                root: this.root(store, &saved)?,
                state: saved.clone(),
            };
            let changed = change(&this, &mut folder)?;
            let listing = this.read_all(&folder);
            // Hasta que existe, puede cambiar con el nombre de la conexión.
            if listing.exists {
                folder.state.root = Some(folder.root);
            }
            if folder.state != saved {
                store.save_folder(&this.profile, &folder.state)?;
            }
            Ok((listing, changed))
        })
    }

    fn root(&self, store: &dyn Journal, state: &FolderState) -> Result<PathBuf, StorageError> {
        if let Some(root) = &state.root {
            return Ok(root.clone());
        }
        let used = store.other_roots(&self.profile)?;
        let used: BTreeSet<_> = used
            .iter()
            .map(|root| root.to_string_lossy().to_lowercase())
            .collect();
        let name = folder_name(&self.name);
        let mut root = self.disk.home().join(&name);
        let mut count = 1;
        while used.contains(&root.to_string_lossy().to_lowercase()) {
            count += 1;
            root = self.disk.home().join(format!("{name} {count}"));
        }
        Ok(root)
    }

    /// Lo que se ve de una carpeta, en su orden.
    fn entries(&self, folder: &Folder, path: &str) -> Result<Vec<Entry>, DiskError> {
        let mut entries = self.disk.entries(&folder.at(path))?;
        entries.retain(|entry| self.is_listed(entry));
        let order = folder.state.order.get(path).map_or(&[][..], Vec::as_slice);
        entries.sort_by_cached_key(|entry| {
            let place = order.iter().position(|name| *name == entry.name);
            let place = place.unwrap_or(usize::MAX);
            (
                place,
                !entry.folder,
                entry.name.to_lowercase(),
                entry.name.clone(),
            )
        });
        Ok(entries)
    }

    fn read_all(&self, folder: &Folder) -> Listing {
        let mut listing = Listing {
            root: folder.root.clone(),
            ..Listing::default()
        };
        match self.entries(folder, "") {
            Ok(entries) => {
                listing.exists = true;
                self.read_into(&mut listing, folder, "", entries, 0);
            }
            Err(DiskError::Missing) => listing.lost = folder.state.root.is_some(),
            Err(error) => listing.failure = Some(explain(error, &label(&folder.root)).0),
        }
        listing
    }

    fn read_into(
        &self,
        listing: &mut Listing,
        folder: &Folder,
        parent: &str,
        entries: Vec<Entry>,
        depth: usize,
    ) {
        for entry in entries {
            let path = join(parent, &entry.name);
            let open = entry.folder && folder.state.open.contains(&path);
            let inside = open.then(|| self.entries(folder, &path));
            listing.rows.push(Row {
                path: path.clone(),
                name: entry.name.clone(),
                depth,
                folder: entry.folder,
                open,
            });
            match inside {
                Some(Ok(entries)) => self.read_into(listing, folder, &path, entries, depth + 1),
                Some(Err(error)) => listing.failure = Some(explain(error, &entry.name).0),
                None => {}
            }
        }
    }
}

/// La carpeta de la conexión mientras se trabaja con ella.
struct Folder {
    root: PathBuf,
    state: FolderState,
}

impl Folder {
    fn at(&self, path: &str) -> PathBuf {
        at(&self.root, path)
    }

    /// Abre una carpeta y las que la contienen.
    fn reveal(&mut self, mut path: &str) {
        while !path.is_empty() {
            self.state.open.insert(path.to_owned());
            path = split(path).0;
        }
    }

    /// Lo que se sabía de una carpeta sigue valiendo con su ruta nueva.
    fn moved(&mut self, from: &str, to: &str) {
        let renew = |path: String| match is_within(&path, from) {
            true => format!("{to}{}", &path[from.len()..]),
            false => path,
        };
        let state = &mut self.state;
        state.open = mem::take(&mut state.open).into_iter().map(renew).collect();
        let order = mem::take(&mut state.order).into_iter();
        state.order = order.map(|(path, names)| (renew(path), names)).collect();
        let databases = mem::take(&mut state.databases).into_iter();
        state.databases = databases.map(|(path, name)| (renew(path), name)).collect();
    }
}

/// Para quien solo necesita la lista.
trait MapFirst {
    fn map_first(self) -> Reply<Listing>;
}

impl MapFirst for Reply<(Listing, ())> {
    fn map_first(self) -> Reply<Listing> {
        Box::pin(async move { self.await.map(|(listing, ())| listing) })
    }
}

fn contents(disk: &dyn Disk, path: &Path) -> Result<Contents, DiskError> {
    let (mut text, stamp) = disk.read(path)?;
    // La marca con la que empiezan algunos archivos de Windows no es parte del texto.
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    Ok(Contents {
        print: fingerprint(&text),
        text,
        stamp,
        database: None,
    })
}

/// Crea un archivo con sus carpetas y devuelve su ruta desde `root`. Si ya hay otro
/// distinto con ese nombre, le añade un número; si es el mismo, lo deja.
fn add(disk: &dyn Disk, root: &Path, script: &Script) -> Result<String, StorageError> {
    let parts = script.path.split('/').map(folder_name);
    let path = parts.collect::<Vec<_>>().join("/");
    let (stem, end) = match path.rfind('.') {
        Some(dot) => path.split_at(dot),
        None => (path.as_str(), ""),
    };
    let mut count = 1;
    loop {
        let path = match count {
            1 => path.clone(),
            _ => format!("{stem} {count}{end}"),
        };
        let full = at(root, &path);
        match disk.create(&full, &script.text) {
            Ok(_) => return Ok(path),
            Err(DiskError::Taken) => {
                let same = disk.read(&full).is_ok_and(|(text, _)| text == script.text);
                if same {
                    return Ok(path);
                }
            }
            Err(error) => return Err(explain(error, &path)),
        }
        count += 1;
    }
}

/// Guarda consultas en una carpeta que no es de ninguna conexión.
pub(crate) fn save_loose(disk: &dyn Disk, root: &Path, scripts: &[Script]) -> (usize, Vec<String>) {
    let (mut count, mut failures) = (0, Vec::new());
    for script in scripts {
        match add(disk, root, script) {
            Ok(_) => count += 1,
            Err(error) => failures.push(error.0),
        }
    }
    (count, failures)
}

fn at(root: &Path, path: &str) -> PathBuf {
    let mut full = root.to_owned();
    full.extend(path.split('/').filter(|part| !part.is_empty()));
    full
}

fn join(parent: &str, name: &str) -> String {
    match parent.is_empty() {
        true => name.to_owned(),
        false => format!("{parent}/{name}"),
    }
}

/// La carpeta que contiene algo y su nombre.
pub fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// Es esa misma carpeta o está dentro.
pub fn is_within(path: &str, folder: &str) -> bool {
    let rest = path.strip_prefix(folder);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn label(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

fn explain(error: DiskError, name: &str) -> StorageError {
    StorageError(match error {
        DiskError::Missing => format!("«{name}» ya no está en el disco."),
        DiskError::Taken => format!("Ya hay algo que se llama «{name}» en esa carpeta."),
        DiskError::Failed(reason) => format!("No se pudo usar «{name}». {reason}"),
    })
}

fn check_name(name: &str) -> Result<String, StorageError> {
    let name = name.trim();
    let problem = if name.is_empty() {
        "Escribe un nombre."
    } else if name.starts_with('.') {
        "El nombre no puede empezar por un punto: no se vería."
    } else if name.contains(['/', ':', '\\', '\0']) {
        "El nombre no puede tener barras ni dos puntos."
    } else {
        return Ok(name.to_owned());
    };
    Err(StorageError(problem.into()))
}

/// Nombre de conexión que sirve como nombre de carpeta.
fn folder_name(name: &str) -> String {
    let name = name.replace(['/', ':', '\\', '\0'], "-");
    match name.trim().trim_start_matches('.').trim() {
        "" => "Conexión".to_owned(),
        name => name.to_owned(),
    }
}
