//! Árbol de objetos de una conexión.
//!
//! Tiene su propia sesión, así que se puede recorrer mientras una consulta ocupa la
//! de su pestaña. Cada nivel se lee al abrirlo por primera vez y se conserva en
//! memoria hasta que se actualiza.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use dbv_core::{
    capabilities::Syntax,
    connector::{
        BoxFuture, Connector, Credentials, Cursor, DbResult, KeyKind, ObjectKind, Session,
        SessionState, Target,
    },
    error::DbError,
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    complete::Completer,
    connections::{CONNECT_TIMEOUT, connect, connect_timed_out},
};

/// Lo que se espera a la base de datos para sugerir algo.
const PATIENCE: Duration = Duration::from_secs(2);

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
    Key {
        name: String,
        kind: KeyKind,
        definition: String,
    },
    Loading,
    Empty,
    Failed(String),
}

/// Al descartarlo se abandona lo que se esté leyendo y se cierra la sesión.
pub struct Explorer {
    tree: Arc<Mutex<Tree>>,
    jobs: mpsc::UnboundedSender<Job>,
    changes: watch::Sender<()>,
    closed: CancellationToken,
    runtime: Handle,
    syntax: Syntax,
    namespace: Vec<String>,
}

/// Consulta los mismos objetos que el árbol, sin abrirlos en él.
#[derive(Clone)]
pub(crate) struct Catalog {
    tree: Arc<Mutex<Tree>>,
    jobs: mpsc::UnboundedSender<Job>,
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
    Object {
        name: String,
        kind: ObjectKind,
    },
    /// Línea sin nada dentro: una columna, una clave o un índice.
    Detail(Content),
}

enum Status {
    Loading,
    Complete,
    Failed(String),
}

enum Job {
    Load(Load),
    Definition {
        path: Path,
        reply: oneshot::Sender<DbResult<String>>,
    },
}

/// Lo que se puede pedir a la sesión.
#[derive(Clone, Copy)]
enum Question<'a> {
    Page(&'a Load),
    Definition(&'a [String]),
}

enum Answer {
    Page(Vec<Item>, Option<Cursor>),
    Definition(String),
}

/// Página pendiente de un nivel.
struct Load {
    generation: u64,
    path: Path,
    /// El nivel detalla una tabla o similar, y no contiene otros objetos.
    details: bool,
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
        let (jobs, queue) = mpsc::unbounded_channel();
        let explorer = Self {
            tree: Arc::default(),
            jobs,
            changes: watch::Sender::new(()),
            closed: CancellationToken::new(),
            runtime: runtime.clone(),
            syntax: connector.syntax(),
            namespace: connector.namespace(&target),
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
                let _ = self.jobs.send(Job::Load(load));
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
            let _ = self.jobs.send(Job::Load(load));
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

    /// Lee el texto que crea un objeto.
    pub fn definition(&self, path: &[String]) -> BoxFuture<'static, DbResult<String>> {
        let (reply, answer) = oneshot::channel();
        let path = path.to_vec();
        let _ = self.jobs.send(Job::Definition { path, reply });
        Box::pin(async move {
            answer
                .await
                .unwrap_or_else(|_| Err(DbError::connection_lost()))
        })
    }

    /// Sugerencias para escribir, con los objetos de esta conexión.
    pub fn completer(&self) -> Completer {
        let catalog = Catalog {
            tree: self.tree.clone(),
            jobs: self.jobs.clone(),
            changes: self.changes.clone(),
            closed: self.closed.clone(),
        };
        Completer::new(
            self.runtime.clone(),
            catalog,
            self.syntax,
            self.namespace.clone(),
        )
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

impl Catalog {
    /// Objetos que contiene otro, o los de la raíz.
    pub(crate) async fn objects(&self, path: &[String]) -> Vec<(String, ObjectKind)> {
        let object = |item: &Item| match item {
            Item::Object { name, kind } => Some((name.clone(), *kind)),
            Item::Detail(_) => None,
        };
        self.level(path, object).await
    }

    /// Columnas de un objeto, con su tipo. Antes hay que leer el que lo contiene.
    pub(crate) async fn fields(&self, path: &[String]) -> Vec<(String, String)> {
        let field = |item: &Item| match item {
            Item::Detail(Content::Field { name, native_type }) => {
                Some((name.clone(), native_type.clone()))
            }
            _ => None,
        };
        self.level(path, field).await
    }

    /// Claves e índices de un objeto, con su definición.
    pub(crate) async fn keys(&self, path: &[String]) -> Vec<(KeyKind, String)> {
        let key = |item: &Item| match item {
            Item::Detail(Content::Key {
                kind, definition, ..
            }) => Some((*kind, definition.clone())),
            _ => None,
        };
        self.level(path, key).await
    }

    /// Indica si se conoce todo lo que hay en un nivel. Si no, que falte algo no quiere
    /// decir que no exista.
    pub(crate) fn is_complete(&self, path: &[String]) -> bool {
        let tree = lock(&self.tree);
        let level = tree.levels.get(path);
        level.is_some_and(|level| matches!(level.status, Status::Complete))
    }

    pub(crate) fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// Lo que se conoce de un nivel. Si no se había leído, lo lee. Tras un fallo no
    /// insiste: se reintenta desde el árbol.
    async fn level<T>(&self, path: &[String], pick: impl Fn(&Item) -> Option<T>) -> Vec<T> {
        let mut changes = self.changes.subscribe();
        let ready = async {
            while !self.read(path) {
                tokio::select! {
                    () = self.closed.cancelled() => return,
                    changed = changes.changed() => if changed.is_err() { return },
                }
            }
        };
        // Con lo que haya llegado en ese tiempo ya se puede ayudar.
        let _ = timeout(PATIENCE, ready).await;
        let tree = lock(&self.tree);
        let items = tree.levels.get(path).map(|level| level.items.iter());
        items.into_iter().flatten().filter_map(pick).collect()
    }

    /// Indica si un nivel ya no está pendiente, y pide leerlo si falta.
    fn read(&self, path: &[String]) -> bool {
        let mut tree = lock(&self.tree);
        if let Some(level) = tree.levels.get(path) {
            return !matches!(level.status, Status::Loading);
        }
        if let Some(load) = tree.start(path) {
            let _ = self.jobs.send(Job::Load(load));
        }
        false
    }
}

impl Tree {
    /// Prepara la lectura de un nivel, si hace falta.
    fn start(&mut self, path: &[String]) -> Option<Load> {
        let level = self.levels.get(path);
        if level.is_some_and(|level| !matches!(level.status, Status::Failed(_))) {
            return None;
        }
        let details = self.kind(path).is_some_and(|kind| !kind.is_container());
        let level = Level {
            items: Vec::new(),
            status: Status::Loading,
        };
        self.levels.insert(path.to_vec(), level);
        Some(Load {
            generation: self.generation,
            path: path.to_vec(),
            details,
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
                Item::Detail(content) => rows.push(row(path, content.clone())),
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
        mut queue: mpsc::UnboundedReceiver<Job>,
        session: &mut Option<Box<dyn Session>>,
    ) {
        let mut pending = VecDeque::new();
        loop {
            let job = match pending.is_empty() {
                true => match queue.recv().await {
                    Some(job) => Some(job),
                    None => return,
                },
                false => queue.try_recv().ok(),
            };
            match job {
                Some(Job::Load(load)) => {
                    pending.push_back(load);
                    continue;
                }
                Some(Job::Definition { path, reply }) => {
                    let answer = self.ask(session, Question::Definition(&path)).await;
                    let _ = reply.send(answer.map(|answer| match answer {
                        Answer::Definition(text) => text,
                        Answer::Page(..) => unreachable!("se pidió el DDL"),
                    }));
                    continue;
                }
                None => {}
            }
            let Some(load) = pending.pop_front() else {
                continue;
            };
            if load.generation != lock(&self.tree).generation {
                continue;
            }
            let answer = self.ask(session, Question::Page(&load)).await;
            pending.extend(self.store(load, answer));
            self.changes.send_replace(());
        }
    }

    async fn ask(
        &self,
        slot: &mut Option<Box<dyn Session>>,
        question: Question<'_>,
    ) -> DbResult<Answer> {
        loop {
            let reused = slot.is_some();
            let session = match slot {
                Some(session) => session,
                None => {
                    let opened = connect(&*self.connector, &self.target, &self.credentials);
                    slot.insert(opened.await?)
                }
            };
            let answer = timeout(CONNECT_TIMEOUT, answer(session.as_mut(), question)).await;
            let lost = session.state() == SessionState::Lost;
            if answer.is_err() || lost {
                *slot = None;
            }
            match answer {
                // El servidor pudo cerrarla mientras no se usaba.
                Ok(Err(_)) if lost && reused => {}
                Ok(answer) => return answer,
                Err(_) => return Err(connect_timed_out()),
            }
        }
    }

    /// Guarda una página. Devuelve lo que queda por leer.
    fn store(&self, load: Load, answer: DbResult<Answer>) -> Vec<Load> {
        let mut tree = lock(&self.tree);
        if load.generation != tree.generation {
            return Vec::new();
        }
        let Some(level) = tree.levels.get_mut(&load.path) else {
            return Vec::new();
        };
        let (items, next) = match answer {
            Ok(Answer::Page(items, next)) => (items, next),
            Ok(Answer::Definition(_)) => unreachable!("se pidió una página"),
            Err(error) => {
                level.status = Status::Failed(error.to_string());
                return Vec::new();
            }
        };
        let names = items.iter().filter_map(|item| match item {
            Item::Object { name, .. } => {
                Some([load.path.as_slice(), std::slice::from_ref(name)].concat())
            }
            Item::Detail(_) => None,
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

async fn answer(session: &mut dyn Session, question: Question<'_>) -> DbResult<Answer> {
    let load = match question {
        Question::Page(load) => load,
        Question::Definition(path) => {
            return session.definition(path).await.map(Answer::Definition);
        }
    };
    if load.details {
        let fields = session.fields(&load.path).await?;
        let keys = session.keys(&load.path).await?;
        let fields = fields.into_iter().map(|field| Content::Field {
            name: field.name,
            native_type: field.native_type,
        });
        let keys = keys.into_iter().map(|key| Content::Key {
            name: key.name,
            kind: key.kind,
            definition: key.definition,
        });
        return Ok(Answer::Page(
            fields.chain(keys).map(Item::Detail).collect(),
            None,
        ));
    }
    let listing = session.list(&load.path, load.cursor.clone()).await?;
    let items = listing.objects.into_iter().map(|object| Item::Object {
        name: object.name,
        kind: object.kind,
    });
    Ok(Answer::Page(items.collect(), listing.next))
}

fn lock(tree: &Mutex<Tree>) -> MutexGuard<'_, Tree> {
    tree.lock().unwrap_or_else(PoisonError::into_inner)
}
