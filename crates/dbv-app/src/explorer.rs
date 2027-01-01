//! Árbol de objetos de una conexión.
//!
//! Tiene su propia sesión, así que se puede recorrer mientras una consulta ocupa la
//! de su pestaña. Cada nivel se lee al abrirlo por primera vez y se conserva en
//! memoria hasta que se actualiza.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use dbv_core::connector::{
    Connector, Credentials, Cursor, DbResult, ObjectKind, Session, SessionState, Target,
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::connections::{CONNECT_TIMEOUT, connect, connect_timed_out};

/// Nombres desde la raíz hasta un objeto.
pub type Path = Vec<String>;

/// Línea visible del árbol.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Objeto de la línea o, si no es un objeto, el nivel al que pertenece.
    pub path: Path,
    pub depth: usize,
    pub content: Content,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    Object {
        name: String,
        kind: ObjectKind,
        open: bool,
    },
    Field {
        name: String,
        native_type: String,
    },
    Loading,
    Empty,
    Failed(String),
}

/// Al descartarlo se abandona lo que se esté leyendo y se cierra la sesión.
pub struct Explorer {
    tree: Arc<Mutex<Tree>>,
    loads: mpsc::UnboundedSender<Load>,
    changes: watch::Sender<()>,
    closed: CancellationToken,
}

#[derive(Default)]
struct Tree {
    levels: HashMap<Path, Level>,
    open: HashSet<Path>,
    /// En minúsculas.
    filter: String,
    /// Aumenta al actualizar: lo pedido antes ya no interesa.
    generation: u64,
}

struct Level {
    items: Vec<Item>,
    status: Status,
}

enum Item {
    Object { name: String, kind: ObjectKind },
    Field { name: String, native_type: String },
}

enum Status {
    Loading,
    Complete,
    Failed(String),
}

/// Página pendiente de un nivel.
struct Load {
    generation: u64,
    path: Path,
    /// El nivel contiene los campos de un objeto, y no otros objetos.
    fields: bool,
    cursor: Option<Cursor>,
}

impl Explorer {
    /// Conecta y lee el primer nivel.
    pub fn open(
        runtime: &Handle,
        connector: Arc<dyn Connector>,
        target: Target,
        credentials: Credentials,
    ) -> Self {
        let (loads, queue) = mpsc::unbounded_channel();
        let explorer = Self {
            tree: Arc::default(),
            loads,
            changes: watch::Sender::new(()),
            closed: CancellationToken::new(),
        };
        let worker = Worker {
            connector,
            target,
            credentials,
            tree: explorer.tree.clone(),
            changes: explorer.changes.clone(),
        };
        let closed = explorer.closed.clone();
        runtime.spawn(async move {
            let mut session = None;
            tokio::select! {
                () = closed.cancelled() => {}
                () = worker.work(queue, &mut session) => {}
            }
            if let Some(session) = session {
                session.close().await;
            }
        });
        explorer.refresh();
        explorer
    }

    /// Abre o cierra un objeto. Si no se había leído, o falló, lo lee.
    pub fn toggle(&self, path: &[String]) {
        let mut tree = lock(&self.tree);
        if !tree.open.remove(path) {
            tree.open.insert(path.to_vec());
            if let Some(load) = tree.start(path) {
                // Solo falla si el programa se está cerrando.
                let _ = self.loads.send(load);
            }
        }
        drop(tree);
        self.changes.send_replace(());
    }

    /// Muestra solo los objetos cuyo nombre contiene `text`, y los que los contienen.
    /// Busca en lo que ya se ha leído.
    pub fn filter(&self, text: &str) {
        lock(&self.tree).filter = text.trim().to_lowercase();
        self.changes.send_replace(());
    }

    /// Olvida lo leído y vuelve a leer lo que está abierto.
    pub fn refresh(&self) {
        let mut tree = lock(&self.tree);
        tree.generation += 1;
        tree.levels.clear();
        if let Some(load) = tree.start(&[]) {
            let _ = self.loads.send(load);
        }
        drop(tree);
        self.changes.send_replace(());
    }

    pub fn rows(&self) -> Vec<Row> {
        let tree = lock(&self.tree);
        let mut rows = Vec::new();
        tree.draw(&mut Vec::new(), &mut rows);
        rows
    }

    /// Avisa cuando [`Self::rows`] puede haber cambiado.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }
}

impl Drop for Explorer {
    fn drop(&mut self) {
        self.closed.cancel();
    }
}

impl Tree {
    /// Prepara la lectura de un nivel, si hace falta.
    fn start(&mut self, path: &[String]) -> Option<Load> {
        let level = self.levels.get(path);
        if level.is_some_and(|level| !matches!(level.status, Status::Failed(_))) {
            return None;
        }
        let fields = self.kind(path).is_some_and(|kind| !kind.is_container());
        let level = Level {
            items: Vec::new(),
            status: Status::Loading,
        };
        self.levels.insert(path.to_vec(), level);
        Some(Load {
            generation: self.generation,
            path: path.to_vec(),
            fields,
            cursor: None,
        })
    }

    fn kind(&self, path: &[String]) -> Option<ObjectKind> {
        let (last, parent) = path.split_last()?;
        let items = &self.levels.get(parent)?.items;
        items.iter().find_map(|item| match item {
            Item::Object { name, kind } if name == last => Some(*kind),
            _ => None,
        })
    }

    /// Añade a `rows` las líneas de un nivel y de lo que tenga abierto.
    fn draw(&self, path: &mut Path, rows: &mut Vec<Row>) {
        let row = |path: &Path, content| Row {
            path: path.clone(),
            depth: path.len(),
            content,
        };
        let Some(level) = self.levels.get(path) else {
            rows.push(row(path, Content::Loading));
            return;
        };
        for item in &level.items {
            match item {
                Item::Field { name, native_type } => {
                    let (name, native_type) = (name.clone(), native_type.clone());
                    rows.push(row(path, Content::Field { name, native_type }));
                }
                Item::Object { name, kind } => {
                    path.push(name.clone());
                    self.draw_object(path, name, *kind, rows);
                    path.pop();
                }
            }
        }
        match &level.status {
            Status::Loading => rows.push(row(path, Content::Loading)),
            Status::Failed(message) => rows.push(row(path, Content::Failed(message.clone()))),
            Status::Complete if level.items.is_empty() && self.filter.is_empty() => {
                rows.push(row(path, Content::Empty));
            }
            Status::Complete => {}
        }
    }

    fn draw_object(&self, path: &mut Path, name: &str, kind: ObjectKind, rows: &mut Vec<Row>) {
        let at = rows.len();
        let mut open = self.open.contains(path);
        let matches = self.filter.is_empty() || name.to_lowercase().contains(&self.filter);
        let read = self.levels.contains_key(path);
        // Al filtrar se abren los niveles leídos, para enseñar lo que coincide.
        let searched = !self.filter.is_empty() && kind.is_container() && read;
        if searched {
            self.draw(path, rows);
            open = rows.len() > at;
        } else if !matches && !kind.is_container() {
            return;
        } else if open {
            self.draw(path, rows);
        }
        if searched && !open && !matches {
            return;
        }
        let object = Content::Object {
            name: name.to_owned(),
            kind,
            open,
        };
        let row = Row {
            path: path.clone(),
            depth: path.len() - 1,
            content: object,
        };
        rows.insert(at, row);
    }
}

struct Worker {
    connector: Arc<dyn Connector>,
    target: Target,
    credentials: Credentials,
    tree: Arc<Mutex<Tree>>,
    changes: watch::Sender<()>,
}

impl Worker {
    /// Los niveles se turnan página a página: uno muy largo no retrasa a los demás.
    async fn work(
        &self,
        mut queue: mpsc::UnboundedReceiver<Load>,
        session: &mut Option<Box<dyn Session>>,
    ) {
        let mut pending = VecDeque::new();
        loop {
            while let Ok(load) = queue.try_recv() {
                pending.push_back(load);
            }
            let load = match pending.pop_front() {
                Some(load) => load,
                None => match queue.recv().await {
                    Some(load) => load,
                    None => return,
                },
            };
            if load.generation != lock(&self.tree).generation {
                continue;
            }
            let page = self.read(session, &load).await;
            pending.extend(self.store(load, page));
            self.changes.send_replace(());
        }
    }

    async fn read(
        &self,
        slot: &mut Option<Box<dyn Session>>,
        load: &Load,
    ) -> DbResult<(Vec<Item>, Option<Cursor>)> {
        loop {
            let reused = slot.is_some();
            let session = match slot {
                Some(session) => session,
                None => {
                    let opened = connect(&*self.connector, &self.target, &self.credentials);
                    slot.insert(opened.await?)
                }
            };
            let page = timeout(CONNECT_TIMEOUT, read_page(session.as_mut(), load)).await;
            let lost = session.state() == SessionState::Lost;
            if page.is_err() || lost {
                *slot = None;
            }
            match page {
                // El servidor pudo cerrarla mientras no se usaba.
                Ok(Err(_)) if lost && reused => {}
                Ok(page) => return page,
                Err(_) => return Err(connect_timed_out()),
            }
        }
    }

    /// Guarda una página. Devuelve lo que queda por leer.
    fn store(&self, load: Load, page: DbResult<(Vec<Item>, Option<Cursor>)>) -> Vec<Load> {
        let mut tree = lock(&self.tree);
        if load.generation != tree.generation {
            return Vec::new();
        }
        let Some(level) = tree.levels.get_mut(&load.path) else {
            return Vec::new();
        };
        let (items, next) = match page {
            Ok(page) => page,
            Err(error) => {
                level.status = Status::Failed(error.to_string());
                return Vec::new();
            }
        };
        let names = items.iter().filter_map(|item| match item {
            Item::Object { name, .. } => {
                Some([load.path.as_slice(), std::slice::from_ref(name)].concat())
            }
            Item::Field { .. } => None,
        });
        let children: Vec<Path> = names.collect();
        level.items.extend(items);
        if next.is_none() {
            level.status = Status::Complete;
        }
        // Tras actualizar, los objetos que siguen abiertos se leen al reaparecer.
        let mut loads = Vec::new();
        for path in children {
            if tree.open.contains(&path) {
                loads.extend(tree.start(&path));
            }
        }
        if next.is_some() {
            loads.push(Load {
                cursor: next,
                ..load
            });
        }
        loads
    }
}

async fn read_page(
    session: &mut dyn Session,
    load: &Load,
) -> DbResult<(Vec<Item>, Option<Cursor>)> {
    if load.fields {
        let fields = session.fields(&load.path).await?;
        let items = fields.into_iter().map(|field| Item::Field {
            name: field.name,
            native_type: field.native_type,
        });
        return Ok((items.collect(), None));
    }
    let listing = session.list(&load.path, load.cursor.clone()).await?;
    let items = listing.objects.into_iter().map(|object| Item::Object {
        name: object.name,
        kind: object.kind,
    });
    Ok((items.collect(), listing.next))
}

fn lock(tree: &Mutex<Tree>) -> MutexGuard<'_, Tree> {
    tree.lock().unwrap_or_else(PoisonError::into_inner)
}
