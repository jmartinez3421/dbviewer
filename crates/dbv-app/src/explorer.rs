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
        BoxFuture, Connector, Credentials, Cursor, DbResult, KeyKind, ObjectKind, Program,
        ProgramKind, Session, SessionState, Target,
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

/// Sesiones que se conservan para no volver a conectar, cada una en su base de datos. Los
/// servidores suelen limitar las conexiones de un usuario.
const MAX_SESSIONS: usize = 3;

/// Nombres desde la raíz hasta un objeto. Si cada sesión está atada a una base de datos, el
/// primero es siempre el de la base de datos, aunque el árbol solo enseñe una.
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
    /// Agrupa las funciones o los procedimientos de un esquema.
    Folder {
        kind: ProgramKind,
        count: usize,
        open: bool,
    },
    Program(Program),
    Loading,
    Empty,
    /// Algo que hay que saber de lo que se ve encima.
    Note(String),
    Failed(String),
}

/// Al descartarlo se abandona lo que se esté leyendo y se cierra la sesión.
pub struct Explorer {
    connector: Arc<dyn Connector>,
    tree: Arc<Mutex<Tree>>,
    jobs: mpsc::UnboundedSender<Job>,
    changes: watch::Sender<()>,
    closed: CancellationToken,
    runtime: Handle,
    syntax: Syntax,
    namespace: Vec<String>,
    /// La de la conexión, si cada sesión está atada a una.
    database: Option<String>,
}

/// Consulta los mismos objetos que el árbol, sin abrirlos en él.
#[derive(Clone)]
pub(crate) struct Catalog {
    tree: Arc<Mutex<Tree>>,
    jobs: mpsc::UnboundedSender<Job>,
    changes: watch::Sender<()>,
    closed: CancellationToken,
    /// Base de datos en la que se buscan, si cada sesión está atada a una.
    root: Path,
}

#[derive(Default)]
struct Tree {
    /// Desde dónde se enseña.
    root: Path,
    /// Las rutas empiezan por la base de datos.
    separate: bool,
    /// Lo último que se leyó era de esta base de datos.
    reading: Option<String>,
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
    /// Su contenido está en el nivel de [`folder`], que se lee a la vez.
    Folder(ProgramKind),
    Program(Program),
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
        /// `None` si es una tabla, una vista o similar.
        program: Option<ProgramKind>,
        reply: oneshot::Sender<DbResult<String>>,
    },
}

/// Lo que se puede pedir a la sesión.
#[derive(Clone, Copy)]
enum Question<'a> {
    Databases,
    /// Con la ruta que entiende la sesión.
    Page(&'a Load, &'a [String]),
    Definition(&'a [String], Option<ProgramKind>),
}

enum Answer {
    Page(Vec<Item>, Option<Cursor>),
    Definition(String),
}

/// Página pendiente de un nivel.
struct Load {
    generation: u64,
    path: Path,
    part: Part,
    cursor: Option<Cursor>,
    /// Solo lo necesita el filtro: cede el paso a lo demás y se abandona al quitarlo.
    searching: bool,
}

/// Lo que se lee de un nivel.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Objects,
    /// Funciones y procedimientos, después de los objetos.
    Routines,
    /// El nivel detalla una tabla o similar, y no contiene otros objetos.
    Details,
}

/// Nombre interno del nivel que agrupa una clase de programas. Ningún motor admite el
/// carácter nulo en un nombre, así que no coincide con el de una tabla.
fn folder(kind: ProgramKind) -> String {
    format!("\0{kind:?}")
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
        let database = connector.database(&target);
        let mut tree = Tree {
            separate: database.is_some(),
            ..Tree::default()
        };
        let own: Path = database.iter().cloned().collect();
        match database.is_some() && target.shows_all_databases() {
            // La de la conexión se abre sola: es la que más se usa.
            true => drop(tree.open.insert(own)),
            false => tree.root = own,
        }
        let explorer = Self {
            connector: connector.clone(),
            tree: Arc::new(Mutex::new(tree)),
            jobs,
            changes: watch::Sender::new(()),
            closed: CancellationToken::new(),
            runtime: runtime.clone(),
            syntax: connector.syntax(),
            namespace: connector.namespace(&target),
            database: database.clone(),
        };
        let worker = Worker {
            connector,
            target,
            credentials,
            database,
            tree: explorer.tree.clone(),
            changes: explorer.changes.clone(),
        };
        let closed = explorer.closed.clone();
        runtime.spawn(async move {
            let mut sessions = Vec::new();
            tokio::select! {
                () = closed.cancelled() => {}
                () = worker.work(queue, &mut sessions) => {}
            }
            for (_, session) in sessions {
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
    /// Lee los niveles que falten, salvo los internos del motor.
    pub fn filter(&self, text: &str) {
        let mut tree = lock(&self.tree);
        tree.filter = text.trim().to_lowercase();
        for path in tree.containers() {
            if let Some(load) = tree.search(&path, &*self.connector) {
                let _ = self.jobs.send(Job::Load(load));
            }
        }
        drop(tree);
        self.changes.send_replace(());
    }

    /// Olvida lo leído y vuelve a leer lo que está abierto.
    pub fn refresh(&self) {
        let mut tree = lock(&self.tree);
        tree.generation += 1;
        tree.levels.clear();
        let root = tree.root.clone();
        if let Some(load) = tree.start(&root) {
            let _ = self.jobs.send(Job::Load(load));
        }
        drop(tree);
        self.changes.send_replace(());
    }

    pub fn rows(&self) -> Vec<Row> {
        let tree = lock(&self.tree);
        let mut rows = Vec::new();
        tree.draw(&mut tree.root.clone(), &mut rows);
        for row in &mut rows {
            row.depth -= tree.root.len();
        }
        rows
    }

    /// Enseña todas las bases de datos, y cada una necesita su conexión.
    pub fn shows_databases(&self) -> bool {
        let tree = lock(&self.tree);
        tree.separate && tree.root.is_empty()
    }

    /// Bases de datos que se pueden elegir. Solo las hay si [`Self::shows_databases`] y ya
    /// se han leído.
    pub fn databases(&self) -> Vec<String> {
        if !self.shows_databases() {
            return Vec::new();
        }
        let tree = lock(&self.tree);
        let items = tree.levels.get([].as_slice()).map(|level| &level.items);
        let names = items.into_iter().flatten().filter_map(|item| match item {
            Item::Object { name, .. } => Some(name.clone()),
            _ => None,
        });
        names.collect()
    }

    /// Lee el texto que crea un objeto.
    pub fn definition(&self, path: &[String]) -> BoxFuture<'static, DbResult<String>> {
        self.define(path, None)
    }

    /// Lee el texto que crea una función, un procedimiento o un disparador.
    pub fn source(
        &self,
        path: &[String],
        kind: ProgramKind,
    ) -> BoxFuture<'static, DbResult<String>> {
        self.define(path, Some(kind))
    }

    fn define(
        &self,
        path: &[String],
        program: Option<ProgramKind>,
    ) -> BoxFuture<'static, DbResult<String>> {
        let (reply, answer) = oneshot::channel();
        let path = path.to_vec();
        let _ = self.jobs.send(Job::Definition {
            path,
            program,
            reply,
        });
        Box::pin(async move {
            answer
                .await
                .unwrap_or_else(|_| Err(DbError::connection_lost()))
        })
    }

    /// Sugerencias para escribir, con los objetos de esta conexión.
    pub fn completer(&self) -> Completer {
        self.completer_in(None)
    }

    /// Como [`Self::completer`], con los objetos de otra base de datos.
    pub fn completer_in(&self, database: Option<&str>) -> Completer {
        // Si una sesión llega a todas, no hay nada que elegir.
        let own = self.database.as_deref();
        let root = own.map(|own| database.unwrap_or(own).to_owned());
        let catalog = Catalog {
            tree: self.tree.clone(),
            jobs: self.jobs.clone(),
            changes: self.changes.clone(),
            closed: self.closed.clone(),
            root: root.into_iter().collect(),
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
            _ => None,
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
        let path = [self.root.as_slice(), path].concat();
        let tree = lock(&self.tree);
        let level = tree.levels.get(&path);
        level.is_some_and(|level| matches!(level.status, Status::Complete))
    }

    pub(crate) fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// Lo que se conoce de un nivel. Si no se había leído, lo lee. Tras un fallo no
    /// insiste: se reintenta desde el árbol.
    async fn level<T>(&self, path: &[String], pick: impl Fn(&Item) -> Option<T>) -> Vec<T> {
        let path = [self.root.as_slice(), path].concat();
        let mut changes = self.changes.subscribe();
        let ready = async {
            while !self.read(&path) {
                tokio::select! {
                    () = self.closed.cancelled() => return,
                    changed = changes.changed() => if changed.is_err() { return },
                }
            }
        };
        // Con lo que haya llegado en ese tiempo ya se puede ayudar.
        let _ = timeout(PATIENCE, ready).await;
        let tree = lock(&self.tree);
        let items = tree.levels.get(&path).map(|level| level.items.iter());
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
        let part = match self.kind(path) {
            Some(kind) if !kind.is_container() => Part::Details,
            _ => Part::Objects,
        };
        let level = Level {
            items: Vec::new(),
            status: Status::Loading,
        };
        self.levels.insert(path.to_vec(), level);
        Some(Load {
            generation: self.generation,
            path: path.to_vec(),
            part,
            cursor: None,
            searching: false,
        })
    }

    /// Prepara la lectura de un contenedor si el filtro tiene que buscar en él. Los que
    /// fallaron no se reintentan con cada letra.
    fn search(&mut self, path: &[String], connector: &dyn Connector) -> Option<Load> {
        // Las sugerencias pudieron leer otras bases de datos que aquí no se enseñan.
        let hidden = !path.starts_with(&self.root);
        if self.filter.is_empty() || hidden || self.levels.contains_key(path) {
            return None;
        }
        if connector.is_internal(self.inside(path).1) {
            return None;
        }
        let load = self.start(path)?;
        Some(Load {
            searching: true,
            ..load
        })
    }

    /// Separa la base de datos de una ruta de lo que hay dentro de ella.
    fn inside<'a>(&self, path: &'a [String]) -> (Option<&'a String>, &'a [String]) {
        match path.split_first() {
            Some((database, rest)) if self.separate => (Some(database), rest),
            _ => (None, path),
        }
    }

    /// Contenedores que se conocen, leídos o no.
    fn containers(&self) -> Vec<Path> {
        let inside = |(path, level): (&Path, &Level)| {
            let containers = level.items.iter().filter_map(|item| match item {
                Item::Object { name, kind } if kind.is_container() => {
                    Some([path.as_slice(), std::slice::from_ref(name)].concat())
                }
                _ => None,
            });
            containers.collect::<Vec<_>>()
        };
        self.levels.iter().flat_map(inside).collect()
    }

    /// Elige lo siguiente que hay que leer. Lo que solo busca el filtro va al final.
    fn next(&mut self, pending: &mut VecDeque<Load>) -> Option<Load> {
        let wanted = |load: &Load| !load.searching || self.open.contains(&load.path);
        let at = pending.iter().position(wanted);
        // Ir saltando de una base de datos a otra obligaría a reconectar cada vez.
        let same = |load: &Load| self.inside(&load.path).0 == self.reading.as_ref();
        let at = at.or_else(|| pending.iter().position(same)).unwrap_or(0);
        let load = pending.remove(at)?;
        if load.generation != self.generation {
            return None;
        }
        if self.filter.is_empty() && !wanted(&load) {
            // Se leerá cuando haga falta.
            self.levels.remove(&load.path);
            return None;
        }
        self.reading = self.inside(&load.path).0.cloned();
        Some(load)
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
                Item::Folder(kind) => {
                    path.push(folder(*kind));
                    self.draw_folder(path, *kind, rows);
                    path.pop();
                }
                Item::Program(program) => {
                    // Las columnas tampoco se filtran: un disparador es parte de su tabla.
                    let searched = program.kind != ProgramKind::Trigger;
                    if searched && !self.matches(&program.name) {
                        continue;
                    }
                    let parents = path.iter().filter(|name| !name.starts_with('\0'));
                    let name = std::iter::once(&program.name);
                    rows.push(Row {
                        path: parents.chain(name).cloned().collect(),
                        depth: path.len(),
                        content: Content::Program(program.clone()),
                    });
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

    fn matches(&self, name: &str) -> bool {
        self.filter.is_empty() || name.to_lowercase().contains(&self.filter)
    }

    /// Al filtrar solo aparece si dentro hay algo que coincide.
    fn draw_folder(&self, path: &mut Path, kind: ProgramKind, rows: &mut Vec<Row>) {
        let at = rows.len();
        let filtering = !self.filter.is_empty();
        let open = filtering || self.open.contains(path);
        if open {
            self.draw(path, rows);
        }
        if filtering && rows.len() == at {
            return;
        }
        let count = self.levels.get(path).map_or(0, |level| level.items.len());
        let row = Row {
            path: path.clone(),
            depth: path.len() - 1,
            content: Content::Folder { kind, count, open },
        };
        rows.insert(at, row);
    }

    fn draw_object(&self, path: &mut Path, name: &str, kind: ObjectKind, rows: &mut Vec<Row>) {
        let at = rows.len();
        let mut open = self.open.contains(path);
        let matches = self.matches(name);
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
    /// La del destino, si cada sesión está atada a una.
    database: Option<String>,
    tree: Arc<Mutex<Tree>>,
    changes: watch::Sender<()>,
}

/// Sesiones abiertas y su base de datos. La última es la que se usó hace menos.
type Sessions = Vec<(Option<String>, Box<dyn Session>)>;

impl Worker {
    /// Los niveles se turnan página a página: uno muy largo no retrasa a los demás.
    async fn work(&self, mut queue: mpsc::UnboundedReceiver<Job>, sessions: &mut Sessions) {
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
                Some(Job::Definition {
                    path,
                    program,
                    reply,
                }) => {
                    let (database, path) = self.inside(&path);
                    let question = Question::Definition(path, program);
                    let answer = self.ask(sessions, database, question).await;
                    let _ = reply.send(answer.map(|answer| match answer {
                        Answer::Definition(text) => text,
                        Answer::Page(..) => unreachable!("se pidió el DDL"),
                    }));
                    continue;
                }
                None => {}
            }
            let next = lock(&self.tree).next(&mut pending);
            let Some(load) = next else {
                self.changes.send_replace(());
                continue;
            };
            let (database, inside) = self.inside(&load.path);
            let question = match self.database.is_some() && load.path.is_empty() {
                true => Question::Databases,
                false => Question::Page(&load, inside),
            };
            let answer = self.ask(sessions, database, question).await;
            pending.extend(self.store(load, answer));
            self.changes.send_replace(());
        }
    }

    /// Separa la base de datos en la que hay que preguntar. Lo que no es de ninguna se
    /// pregunta en la de la conexión.
    fn inside<'a>(&'a self, path: &'a [String]) -> (Option<&'a str>, &'a [String]) {
        match (&self.database, path.split_first()) {
            (Some(_), Some((database, rest))) => (Some(database), rest),
            (own, _) => (own.as_deref(), path),
        }
    }

    async fn ask(
        &self,
        sessions: &mut Sessions,
        database: Option<&str>,
        question: Question<'_>,
    ) -> DbResult<Answer> {
        loop {
            let known = sessions
                .iter()
                .position(|(of, _)| of.as_deref() == database);
            let reused = known.is_some();
            let mut session = match known {
                Some(at) => sessions.remove(at).1,
                None => {
                    if sessions.len() == MAX_SESSIONS {
                        // Despedirse no debe retrasar lo que se ha pedido.
                        tokio::spawn(sessions.remove(0).1.close());
                    }
                    let other = database.filter(|name| self.database.as_deref() != Some(name));
                    let target = other.map(|name| self.target.with_database(name));
                    let target = target.as_ref().unwrap_or(&self.target);
                    connect(&*self.connector, target, &self.credentials).await?
                }
            };
            let answer = timeout(CONNECT_TIMEOUT, answer(session.as_mut(), question)).await;
            let lost = session.state() == SessionState::Lost;
            if answer.is_ok() && !lost {
                sessions.push((database.map(str::to_owned), session));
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
        if load.part == Part::Routines {
            // Si no se pueden leer, los objetos ya leídos siguen valiendo.
            level.status = Status::Complete;
            let folders = match answer {
                Ok(Answer::Page(items, _)) => folders(items),
                Ok(Answer::Definition(_)) => unreachable!("se pidió una página"),
                Err(error) => {
                    let failed = Content::Failed(error.to_string());
                    level.items.push(Item::Detail(failed));
                    return Vec::new();
                }
            };
            level
                .items
                .extend(folders.iter().map(|(kind, _)| Item::Folder(*kind)));
            for (kind, items) in folders {
                let status = Status::Complete;
                let path = [load.path.as_slice(), &[folder(kind)]].concat();
                tree.levels.insert(path, Level { items, status });
            }
            return Vec::new();
        }
        let (items, next) = match answer {
            Ok(Answer::Page(items, next)) => (items, next),
            Ok(Answer::Definition(_)) => unreachable!("se pidió una página"),
            Err(error) => {
                level.status = Status::Failed(error.to_string());
                return Vec::new();
            }
        };
        let names = items.iter().filter_map(|item| match item {
            Item::Object { name, kind } => {
                let path = [load.path.as_slice(), std::slice::from_ref(name)].concat();
                Some((path, kind.is_container()))
            }
            _ => None,
        });
        let children: Vec<(Path, bool)> = names.collect();
        level.items.extend(items);
        let inside = !self.inside(&load.path).1.is_empty();
        let routines = next.is_none() && load.part == Part::Objects && inside;
        if next.is_none() && !routines {
            level.status = Status::Complete;
        }
        // Tras actualizar, los objetos que siguen abiertos se leen al reaparecer.
        let mut loads = Vec::new();
        for (path, container) in children {
            if tree.open.contains(&path) {
                loads.extend(tree.start(&path));
            } else if container {
                loads.extend(tree.search(&path, &*self.connector));
            }
        }
        if next.is_some() {
            loads.push(Load {
                cursor: next,
                ..load
            });
        } else if routines {
            loads.push(Load {
                part: Part::Routines,
                cursor: None,
                ..load
            });
        }
        loads
    }
}

/// Separa los programas por clases. Las que no tienen ninguno no aparecen.
fn folders(items: Vec<Item>) -> Vec<(ProgramKind, Vec<Item>)> {
    let (functions, procedures) = items.into_iter().partition(
        |item| matches!(item, Item::Program(program) if program.kind == ProgramKind::Function),
    );
    let mut folders = vec![
        (ProgramKind::Function, functions),
        (ProgramKind::Procedure, procedures),
    ];
    folders.retain(|(_, items): &(_, Vec<_>)| !items.is_empty());
    folders
}

async fn answer(session: &mut dyn Session, question: Question<'_>) -> DbResult<Answer> {
    let (load, path) = match question {
        Question::Page(load, path) => (load, path),
        Question::Databases => {
            let databases = session.databases().await?.into_iter();
            let items = databases.map(|name| Item::Object {
                name,
                kind: ObjectKind::Catalog,
            });
            return Ok(Answer::Page(items.collect(), None));
        }
        Question::Definition(path, program) => {
            let text = match program {
                Some(kind) => session.source(kind, path).await,
                None => session.definition(path).await,
            };
            return text.map(Answer::Definition);
        }
    };
    if load.part == Part::Routines {
        let routines = session.routines(path).await?;
        let items = routines.into_iter().map(Item::Program).collect();
        return Ok(Answer::Page(items, None));
    }
    if load.part == Part::Details {
        let fields = session.fields(path).await?;
        let keys = session.keys(path).await?;
        let triggers = session.triggers(path).await?;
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
            fields
                .chain(keys)
                .map(Item::Detail)
                .chain(triggers.into_iter().map(Item::Program))
                .collect(),
            None,
        ));
    }
    let listing = session.list(path, load.cursor.clone()).await?;
    let items = listing.objects.into_iter().map(|object| Item::Object {
        name: object.name,
        kind: object.kind,
    });
    let note = listing.note.map(|note| Item::Detail(Content::Note(note)));
    Ok(Answer::Page(items.chain(note).collect(), listing.next))
}

fn lock(tree: &Mutex<Tree>) -> MutexGuard<'_, Tree> {
    tree.lock().unwrap_or_else(PoisonError::into_inner)
}
