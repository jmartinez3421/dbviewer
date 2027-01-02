//! Una pestaña: su sesión, la consulta en curso y los resultados recibidos.
//!
//! La interfaz llama a los métodos de [`Tab`], que nunca esperan, y lee
//! [`Snapshot`]. Una tarea en segundo plano es la única dueña de la sesión.

use std::{
    future::ready,
    io,
    ops::Range,
    pin::pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use dbv_core::{
    capabilities::{Language, Syntax, Transactions},
    connector::{
        BoxFuture, CancelOutcome, Canceller, Connector, Credentials, DbResult, Demand, ExecutionId,
        Request, Session, SessionState, StreamEvent, Target, Transaction,
    },
    edit::{Changer, Table},
    error::{DbError, ErrorKind},
    export::Output,
    results::{ResultSet, ResultStore, Status, StoreError},
};
use dbv_sql::secret::defines_secret;
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot, watch},
    task::spawn_blocking,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{
    arrange::{Arranged, Arrangement, arrange},
    connections::{connect, finished},
    export::{Export, Format, Inserts, Layout},
    history::{Entry, History},
};

/// Filas que se leen por delante de la última visible.
const AHEAD: u64 = 1_000;

/// Tiempo que se da al servidor para cancelar antes de cerrar la conexión.
const GRACE: Duration = Duration::from_secs(5);

const RECONNECTED: &str = "Es una conexión nueva: se perdieron las variables, las tablas \
                           temporales y la transacción que hubiera en la anterior.";

const MAX_NOTICES: usize = 100;

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    Idle,
    Connecting,
    Running,
    /// Hay más filas, pero nadie las ha pedido todavía.
    Paused,
    Cancelling,
    /// Se está cerrando la transacción. No se puede cancelar: no se sabría cómo acabó.
    Ending(End),
    Finished(Outcome),
}

impl Phase {
    /// Hay algo que se puede cancelar.
    pub fn is_cancellable(&self) -> bool {
        matches!(self, Self::Connecting | Self::Running | Self::Paused)
    }

    /// Se puede ejecutar otra consulta, que sustituye a la actual.
    pub fn is_runnable(&self) -> bool {
        matches!(self, Self::Idle | Self::Paused | Self::Finished(_))
    }
}

/// Cómo se cierra una transacción.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Commit,
    Rollback,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done {
        affected: Option<u64>,
        duration: Duration,
    },
    Cancelled,
    /// Se dejó de leer por un límite propio. Las filas recibidas se conservan.
    Stopped(String),
    Failed(DbError),
    Ended(End),
    /// Se hicieron todos los cambios. En una transacción ya abierta o en modo manual,
    /// quedan pendientes de confirmar.
    Applied {
        changes: usize,
        duration: Duration,
    },
    /// Una sentencia no encontró su fila, o encontró varias: no se hizo ningún cambio.
    Conflict {
        statement: usize,
    },
}

/// Estado visible de la pestaña. Copiarlo es barato: las filas se comparten.
#[derive(Clone)]
pub struct Snapshot {
    execution: ExecutionId,
    pub phase: Phase,
    pub results: Vec<Arc<ResultSet>>,
    /// Sentencia de la que salió cada resultado.
    pub sources: Vec<usize>,
    pub notices: Vec<String>,
    /// Sentencia en curso o, al terminar, la última que se ejecutó. Empieza en cero.
    pub statement: usize,
    /// `None` si nunca se llegó a conectar.
    pub session: Option<SessionState>,
    /// `None` si no se ha conectado o si el servidor no las admite.
    transactions: Option<Transactions>,
    /// Cambios que se quedaron hechos aunque otro posterior no se hiciera, porque no se
    /// podían deshacer.
    pub kept: usize,
}

impl Snapshot {
    /// Varios cambios se hacen todos o ninguno.
    pub fn is_atomic(&self) -> bool {
        let savepoints = |transactions: Transactions| transactions.savepoints;
        self.transactions
            .is_some_and(|all| !self.in_transaction() || savepoints(all))
    }

    /// Hay una transacción sin cerrar, aunque haya fallado.
    pub fn in_transaction(&self) -> bool {
        matches!(
            self.session,
            Some(SessionState::InTransaction | SessionState::FailedTransaction)
        )
    }

    /// La transacción se puede cerrar así ahora mismo.
    pub fn can_end(&self, end: End) -> bool {
        let failed = self.session == Some(SessionState::FailedTransaction);
        self.phase.is_runnable() && self.in_transaction() && (end == End::Rollback || !failed)
    }
}

/// Al descartarla se abandona la consulta y se cierra la sesión.
pub struct Tab {
    /// Cada sentencia va en una transacción, que hay que cerrar.
    manual: AtomicBool,
    history: Option<History>,
    server: Arc<Server>,
    runtime: Handle,
    jobs: mpsc::UnboundedSender<Job>,
    current: Mutex<Run>,
    visible: watch::Sender<Visible>,
    snapshot: watch::Sender<Snapshot>,
}

/// Con qué se abre una sesión.
struct Server {
    connector: Arc<dyn Connector>,
    syntax: Syntax,
    target: Target,
    credentials: Credentials,
}

impl Server {
    async fn connect(&self) -> DbResult<Box<dyn Session>> {
        connect(&*self.connector, &self.target, &self.credentials).await
    }

    /// Describe una tabla con una conexión aparte, que se cierra al terminar.
    async fn table(&self, origin: &[String]) -> DbResult<Table> {
        let mut session = self.connect().await?;
        let table = session.table(origin).await;
        session.close().await;
        table
    }
}

/// Filas que se están mostrando.
#[derive(Debug, Clone, Default)]
struct Visible {
    result: usize,
    rows: Range<u64>,
    /// Filas sueltas ya leídas, cuando se muestran en otro orden.
    scattered: Arc<[u32]>,
    /// Exportaciones que necesitan el resultado entero.
    all: usize,
}

/// Mientras exista, el resultado se lee sin esperar a que se muestre.
pub struct ReadAll(watch::Sender<Visible>);

impl ReadAll {
    fn start(visible: &watch::Sender<Visible>) -> Self {
        visible.send_modify(|visible| visible.all += 1);
        Self(visible.clone())
    }
}

impl Drop for ReadAll {
    fn drop(&mut self) {
        self.0.send_modify(|visible| visible.all -= 1);
    }
}

#[derive(Clone)]
struct Run {
    execution: ExecutionId,
    cancel: CancellationToken,
    /// Nadie espera ya esta consulta: otra la sustituye o la pestaña se cerró.
    abandon: CancellationToken,
}

struct Job {
    run: Run,
    work: Work,
}

enum Work {
    Script(Script),
    End(End),
    Describe {
        origin: Vec<String>,
        reply: oneshot::Sender<DbResult<Table>>,
    },
}

struct Script {
    entry: Option<Entry>,
    statements: Vec<String>,
    /// Abre una transacción si no la hay.
    manual: bool,
    /// Son cambios de una fila cada uno: o se hacen todos o ninguno.
    changes: bool,
}

impl Tab {
    /// No conecta hasta la primera consulta.
    pub fn open(
        runtime: &Handle,
        connector: Arc<dyn Connector>,
        target: Target,
        credentials: Credentials,
        store: Arc<ResultStore>,
    ) -> Self {
        let (jobs, queue) = mpsc::unbounded_channel();
        let run = Run {
            execution: ExecutionId(0),
            cancel: CancellationToken::new(),
            abandon: CancellationToken::new(),
        };
        let snapshot = watch::Sender::new(Snapshot {
            execution: run.execution,
            phase: Phase::Idle,
            results: Vec::new(),
            sources: Vec::new(),
            notices: Vec::new(),
            statement: 0,
            session: None,
            transactions: None,
            kept: 0,
        });
        let visible = watch::Sender::new(Visible::default());
        runtime.spawn(bring_visible(visible.subscribe(), snapshot.clone()));
        let server = Arc::new(Server {
            syntax: connector.syntax(),
            connector,
            target,
            credentials,
        });
        let worker = Worker {
            server: server.clone(),
            store,
            snapshot: snapshot.clone(),
            visible: visible.subscribe(),
        };
        runtime.spawn(worker.work(queue));
        Self {
            manual: AtomicBool::new(false),
            history: None,
            server,
            runtime: runtime.clone(),
            jobs,
            current: Mutex::new(run),
            visible,
            snapshot,
        }
    }

    /// Apunta en `history` lo que se ejecute.
    pub fn with_history(mut self, history: History) -> Self {
        self.history = Some(history);
        self
    }

    /// Cómo se escriben los scripts de este motor.
    pub fn syntax(&self) -> &Syntax {
        &self.server.syntax
    }

    /// Cómo se cambian filas sueltas, si el motor lo admite.
    pub fn changer(&self) -> Option<&'static dyn Changer> {
        self.server.connector.changer()
    }

    /// Las filas se pueden escribir como sentencias `insert`.
    pub fn has_inserts(&self) -> bool {
        self.server.connector.change_sql().is_some()
    }

    /// Guarda documentos en lugar de filas.
    pub fn has_documents(&self) -> bool {
        self.changer().is_some_and(|all| all.documents().is_some())
    }

    /// Describe la tabla de la que salió un resultado. No interrumpe su lectura: si la
    /// sesión está ocupada, usa otra conexión.
    pub fn table(&self, origin: Vec<String>) -> BoxFuture<'static, DbResult<Table>> {
        let current = self.current();
        let server = self.server.clone();
        // Solo la propia sesión ve las tablas temporales o sin confirmar.
        if matches!(self.snapshot.borrow().phase, Phase::Finished(_)) {
            let (reply, described) = oneshot::channel();
            let job = Job {
                run: current.clone(),
                work: Work::Describe { origin, reply },
            };
            let _ = self.jobs.send(job);
            return Box::pin(async move {
                let gone = |_| Err(DbError::connection_lost());
                described.await.unwrap_or_else(gone)
            });
        }
        let task = self
            .runtime
            .spawn(async move { server.table(&origin).await });
        Box::pin(finished(task))
    }

    /// Hace varios cambios de una fila: todos o ninguno, si [`Snapshot::is_atomic`]. Si no,
    /// se detiene en el primero que no se pueda hacer. Conserva los resultados a la
    /// vista, aunque deja de leer el que estuviera a medias. Devuelve `false`, sin hacer
    /// nada, si hay una sentencia en marcha.
    pub fn apply(&self, statements: Vec<String>) -> bool {
        let mut current = self.current();
        let phase = self.snapshot().phase;
        if statements.is_empty() || !phase.is_runnable() {
            return false;
        }
        self.replace(&mut current);
        self.snapshot.send_modify(|snapshot| {
            snapshot.execution = current.execution;
            snapshot.phase = Phase::Running;
            snapshot.notices.clear();
            snapshot.statement = 0;
            snapshot.kept = 0;
        });
        let source = statements.join(separator(self.syntax()));
        let job = Job {
            run: current.clone(),
            work: Work::Script(Script {
                entry: self.record(&source, &statements),
                statements,
                manual: self.is_manual(),
                changes: true,
            }),
        };
        self.jobs.send(job).is_ok()
    }

    /// En modo manual, lo que se ejecute queda pendiente hasta llamar a [`Tab::end`].
    /// Cambiar de modo no toca la transacción que ya estuviera abierta.
    pub fn set_manual(&self, manual: bool) {
        self.manual.store(manual, Ordering::Relaxed);
    }

    pub fn is_manual(&self) -> bool {
        self.manual.load(Ordering::Relaxed)
    }

    /// Cierra la transacción abierta y conserva los resultados a la vista. Devuelve
    /// `false`, sin hacer nada, si no la hay, si falló y se quiere confirmar o si hay
    /// una sentencia en marcha.
    pub fn end(&self, end: End) -> bool {
        let mut current = self.current();
        let previous = self.snapshot();
        if !previous.can_end(end) {
            return false;
        }
        self.replace(&mut current);
        self.snapshot.send_modify(|snapshot| {
            snapshot.execution = current.execution;
            snapshot.phase = Phase::Ending(end);
            snapshot.notices.clear();
        });
        let job = Job {
            run: current.clone(),
            work: Work::End(end),
        };
        self.jobs.send(job).is_ok()
    }

    /// Abandona lo que hubiera en marcha y prepara lo siguiente.
    fn replace(&self, current: &mut Run) {
        current.abandon.cancel();
        *current = Run {
            execution: ExecutionId(current.execution.0 + 1),
            cancel: CancellationToken::new(),
            abandon: CancellationToken::new(),
        };
    }

    /// Ejecuta una sentencia y descarta los resultados anteriores. Devuelve
    /// `false`, sin hacer nada, si hay otra en marcha.
    pub fn run(&self, text: &str) -> bool {
        self.run_script(text, vec![text.to_owned()])
    }

    /// Ejecuta varias sentencias en orden y se detiene en la primera que falla. Los
    /// resultados se leen enteros antes de seguir, salvo el de la última, que se lee
    /// a medida que se muestra. `source` es el texto del que salieron.
    pub fn run_script(&self, source: &str, statements: Vec<String>) -> bool {
        let mut current = self.current();
        let previous = self.snapshot();
        if !previous.phase.is_runnable() {
            return false;
        }
        self.replace(&mut current);
        self.show(0, 0..0);
        let connected = previous.session.is_some_and(|s| s != SessionState::Lost);
        self.snapshot.send_replace(Snapshot {
            execution: current.execution,
            phase: if connected {
                Phase::Running
            } else {
                Phase::Connecting
            },
            results: Vec::new(),
            sources: Vec::new(),
            notices: Vec::new(),
            statement: 0,
            session: previous.session,
            transactions: previous.transactions,
            kept: 0,
        });
        let job = Job {
            run: current.clone(),
            work: Work::Script(Script {
                entry: self.record(source, &statements),
                statements,
                manual: self.is_manual(),
                changes: false,
            }),
        };
        self.jobs.send(job).is_ok()
    }

    fn record(&self, source: &str, statements: &[String]) -> Option<Entry> {
        let secret = |text: &String| defines_secret(text, self.syntax());
        let history = self.history.as_ref()?;
        (!statements.iter().any(secret)).then(|| history.start(source))?
    }

    /// Pide detener la consulta. La instantánea lo refleja en el acto.
    pub fn cancel(&self) {
        let current = self.current();
        let cancelling = self.snapshot.send_if_modified(|snapshot| {
            let cancellable = snapshot.phase.is_cancellable();
            if cancellable {
                snapshot.phase = Phase::Cancelling;
            }
            cancellable
        });
        if cancelling {
            current.cancel.cancel();
        }
    }

    /// Indica qué filas se ven: se leen del servidor si aún no han llegado y se
    /// traen de disco si no están en memoria.
    pub fn show(&self, result: usize, rows: Range<u64>) {
        self.visible.send_modify(|visible| {
            visible.result = result;
            visible.rows = rows;
            visible.scattered = Arc::default();
        });
    }

    /// Como [`Tab::show`], pero con filas que ya se recibieron y en cualquier orden.
    /// No lee más del servidor.
    pub fn show_scattered(&self, result: usize, rows: Arc<[u32]>) {
        self.visible.send_modify(|visible| {
            visible.result = result;
            visible.rows = 0..0;
            visible.scattered = rows;
        });
    }

    /// Lee el resultado entero mientras se conserve lo que devuelve.
    pub fn read_all(&self) -> ReadAll {
        ReadAll::start(&self.visible)
    }

    /// Ordena y filtra lo que se haya leído de un resultado. Abandonar el futuro detiene
    /// el trabajo.
    pub fn arrange(
        &self,
        set: Arc<ResultSet>,
        arrangement: Arrangement,
    ) -> BoxFuture<'static, Result<Arranged, String>> {
        let cancel = CancellationToken::new();
        let (guard, cancel) = (cancel.clone().drop_guard(), cancel);
        let work = move || arrange(&set, &arrangement, &cancel);
        let task = self.runtime.spawn_blocking(work);
        Box::pin(async move {
            let arranged = finished(task).await;
            drop(guard);
            // Solo se cancela al descartar este futuro.
            arranged.map(Option::unwrap_or_default)
        })
    }

    /// Escribe un resultado en el archivo que cree `open`. Si aún no se ha leído
    /// entero, lo lee. `None` si no existe ese resultado o el motor no usa ese formato.
    pub fn export(
        &self,
        result: usize,
        format: Format,
        open: impl FnOnce() -> io::Result<Box<dyn Output>> + Send + 'static,
    ) -> Option<Export> {
        let set = self.snapshot.borrow().results.get(result).cloned()?;
        let layout = self.layout(set.clone(), format)?;
        let unread = matches!(set.view(0..0).status, Status::Receiving | Status::Paused);
        let reading = unread.then(|| ReadAll::start(&self.visible));
        let changes = self.snapshot.subscribe();
        let export = Export::start(&self.runtime, set, changes, layout, open, reading);
        Some(export)
    }

    fn layout(
        &self,
        set: Arc<ResultSet>,
        format: Format,
    ) -> Option<BoxFuture<'static, Result<Layout, String>>> {
        let name = match format {
            Format::Csv => return Some(Box::pin(ready(Ok(Layout::csv(set.columns()))))),
            Format::Json => {
                let documents = self.changer().and_then(Changer::documents);
                let layout = Layout::json(set.columns(), documents);
                return Some(Box::pin(ready(Ok(layout))));
            }
            Format::Sql { table } => table,
        };
        let sql = self.server.connector.change_sql()?;
        let namespace = self.server.connector.namespace(&self.server.target);
        let origins = set.columns().iter().filter_map(|c| c.origin.as_ref());
        let mut origins = origins.map(|origin| &origin.table);
        let origin = origins.next();
        let origin = origin.filter(|first| origins.all(|other| other == *first));
        let described = origin.map(|origin| self.table(origin.clone()));
        Some(Box::pin(async move {
            let table = match described {
                // Puede ser una vista, o una tabla que ya no existe.
                Some(described) => described.await.ok(),
                None => None,
            };
            let rows = Inserts::new(sql, set.columns(), table.as_ref(), &name, &namespace);
            rows.map(Layout::Sql)
        }))
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.borrow().clone()
    }

    /// Avisa de cada cambio, también cuando llegan filas.
    pub fn changes(&self) -> watch::Receiver<Snapshot> {
        self.snapshot.subscribe()
    }

    fn current(&self) -> MutexGuard<'_, Run> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        self.current().abandon.cancel();
    }
}

/// Trae de disco las páginas visibles. Solo atiende a la última petición, así que
/// un desplazamiento rápido no acumula lecturas.
async fn bring_visible(mut visible: watch::Receiver<Visible>, snapshot: watch::Sender<Snapshot>) {
    while visible.changed().await.is_ok() {
        let Visible {
            result,
            rows,
            scattered,
            ..
        } = visible.borrow_and_update().clone();
        let set = snapshot.borrow().results.get(result).cloned();
        let Some(set) = set else { continue };
        let mut missing = set.view(rows).missing;
        for row in scattered.iter().map(|row| u64::from(*row)) {
            for id in set.view(row..row + 1).missing {
                if !missing.contains(&id) {
                    missing.push(id);
                }
            }
        }
        if missing.is_empty() {
            continue;
        }
        let loaded = spawn_blocking(move || missing.into_iter().try_for_each(|id| set.load(id)));
        let problem = match loaded.await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error.to_string()),
            Err(error) => Some(error.to_string()),
        };
        snapshot.send_if_modified(|snapshot| match problem {
            Some(problem) => add_notice(snapshot, problem),
            None => true,
        });
    }
}

/// Un aviso repetido no cuenta como cambio.
fn add_notice(snapshot: &mut Snapshot, notice: String) -> bool {
    let new = snapshot.notices.len() < MAX_NOTICES && !snapshot.notices.contains(&notice);
    if new {
        snapshot.notices.push(notice);
    }
    new
}

struct Worker {
    server: Arc<Server>,
    store: Arc<ResultStore>,
    snapshot: watch::Sender<Snapshot>,
    visible: watch::Receiver<Visible>,
}

impl Worker {
    async fn work(self, mut queue: mpsc::UnboundedReceiver<Job>) {
        let mut slot: Option<Box<dyn Session>> = None;
        while let Some(Job { run, work }) = queue.recv().await {
            if run.abandon.is_cancelled() {
                continue;
            }
            let outcome = match work {
                Work::Describe { origin, reply } => {
                    let described = self.describe(&mut slot, &run, &origin).await;
                    let _ = reply.send(described);
                    let session = slot.as_ref().map(|session| session.state());
                    self.update(&run, |snapshot| {
                        snapshot.session = session.or(snapshot.session);
                    });
                    continue;
                }
                Work::End(end) => self.end(&mut slot, &run, end).await,
                Work::Script(mut script) => {
                    let outcome = self.execute(&mut slot, &run, &script).await;
                    // Si otra la sustituyó a media lectura, no se sabe cómo habría acabado.
                    if let Some(entry) = script.entry.take_if(|_| !run.abandon.is_cancelled()) {
                        entry.finish(&outcome);
                    }
                    outcome
                }
            };
            let session = slot.as_ref().map(|session| session.state());
            self.update(&run, |snapshot| {
                snapshot.phase = Phase::Finished(outcome);
                snapshot.session = session.or(snapshot.session);
            });
        }
        if let Some(session) = slot {
            session.close().await;
        }
    }

    /// Cambia la instantánea, salvo que ya muestre otra consulta.
    fn update(&self, run: &Run, change: impl FnOnce(&mut Snapshot)) {
        self.snapshot.send_if_modified(|snapshot| {
            let current = snapshot.execution == run.execution;
            if current {
                change(snapshot);
            }
            current
        });
    }

    /// Cambia la fase, salvo que el usuario ya haya cancelado.
    fn enter(&self, run: &Run, phase: Phase) {
        self.update(run, |snapshot| {
            if snapshot.phase != Phase::Cancelling {
                snapshot.phase = phase;
            }
        });
    }

    async fn describe(
        &self,
        slot: &mut Option<Box<dyn Session>>,
        run: &Run,
        origin: &[String],
    ) -> DbResult<Table> {
        let free = |session: &&mut Box<dyn Session>| {
            let state = session.state();
            matches!(state, SessionState::Ready | SessionState::InTransaction)
        };
        let describing = async {
            match slot.as_mut().filter(free) {
                Some(session) => session.table(origin).await,
                None => self.server.table(origin).await,
            }
        };
        tokio::select! {
            biased;
            () = run.abandon.cancelled() => Err(DbError::connection_lost()),
            described = describing => described,
        }
    }

    /// Lo que quedaba por leer ya no llegará.
    fn stop_reading(&self, reason: &str) {
        for set in &self.snapshot.borrow().results {
            if matches!(set.view(0..0).status, Status::Paused | Status::Receiving) {
                set.set_status(Status::Partial(reason.into()));
            }
        }
    }

    async fn end(&self, slot: &mut Option<Box<dyn Session>>, run: &Run, end: End) -> Outcome {
        self.stop_reading("Se dejó de leer al cerrar la transacción.");
        let Some(mut session) = slot.take() else {
            return Outcome::Failed(DbError::connection_lost());
        };
        let command = match end {
            End::Commit => Transaction::Commit,
            End::Rollback => Transaction::Rollback,
        };
        let ended = tokio::select! {
            ended = session.transaction(command) => ended,
            // La pestaña se cerró. Un servidor que no responde no debe retenerla.
            () = async { run.abandon.cancelled().await; sleep(GRACE).await } => {
                return Outcome::Cancelled;
            }
        };
        *slot = Some(session);
        match ended {
            Ok(_) => Outcome::Ended(end),
            Err(error) => Outcome::Failed(error),
        }
    }

    /// Deja en `slot` la sesión si se puede volver a usar.
    async fn execute(
        &self,
        slot: &mut Option<Box<dyn Session>>,
        run: &Run,
        script: &Script,
    ) -> Outcome {
        let usable = slot.take_if(|s| s.state() != SessionState::Lost);
        let mut session = match usable {
            Some(session) => session,
            None => {
                *slot = None;
                let opened = tokio::select! {
                    biased;
                    () = run.abandon.cancelled() => return Outcome::Cancelled,
                    () = run.cancel.cancelled() => return Outcome::Cancelled,
                    opened = self.server.connect() => opened,
                };
                match opened {
                    Ok(session) => {
                        self.update(run, |snapshot| {
                            if snapshot.session == Some(SessionState::Lost) {
                                add_notice(snapshot, RECONNECTED.into());
                            }
                        });
                        session
                    }
                    Err(error) => return Outcome::Failed(error),
                }
            }
        };
        self.show_state(run, session.as_ref());
        self.enter(run, Phase::Running);
        let canceller = session.canceller();
        let outcome = {
            let session = session.as_mut();
            let mut reading = pin!(async {
                match script.changes {
                    true => self.apply(session, run, script).await,
                    false => self.read(session, run, script).await,
                }
            });
            tokio::select! {
                // Cancelar va antes que seguir leyendo: si no, podrían colarse páginas.
                biased;
                () = run.abandon.cancelled() => Some(Outcome::Cancelled),
                () = run.cancel.cancelled() => tokio::select! {
                    biased;
                    _ = timeout(GRACE, stop(&*canceller, run.execution)) => None,
                    outcome = &mut reading => Some(outcome),
                },
                outcome = &mut reading => Some(outcome),
            }
        };
        if let Some(outcome) = outcome {
            *slot = Some(session);
            return outcome;
        }
        drop(session);
        self.update(run, |snapshot| {
            snapshot.session = Some(SessionState::Lost);
            let notice = "El servidor no confirmó la cancelación, así que se cerró la conexión.";
            add_notice(snapshot, notice.into());
        });
        Outcome::Cancelled
    }

    async fn read(&self, session: &mut dyn Session, run: &Run, script: &Script) -> Outcome {
        let mut results = 0;
        let (mut total, mut elapsed) = (None, Duration::ZERO);
        for (index, text) in script.statements.iter().enumerate() {
            self.update(run, |snapshot| snapshot.statement = index);
            if script.manual && session.state() == SessionState::Ready {
                if let Err(error) = session.transaction(Transaction::Begin).await {
                    return failure(error);
                }
                self.show_state(run, session);
            }
            // Una cancelación pudo llegar tarde para la sentencia anterior.
            if run.cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            let last = index + 1 == script.statements.len();
            let outcome = self.read_statement(session, run, text, &mut results, last);
            let outcome = outcome.await;
            self.show_state(run, session);
            match outcome {
                Outcome::Done { affected, duration } => {
                    total = affected.map(|n| n + total.unwrap_or(0)).or(total);
                    elapsed += duration;
                }
                outcome => return outcome,
            }
        }
        Outcome::Done {
            affected: total,
            duration: elapsed,
        }
    }

    /// Hace todos los cambios en una transacción propia o, si ya hay una, desde un punto
    /// al que se pueda volver. Si no hay ni una cosa ni otra, los hace de uno en uno.
    async fn apply(&self, session: &mut dyn Session, run: &Run, script: &Script) -> Outcome {
        const SAVEPOINT: &str = "dbviewer_cambios";
        self.stop_reading("Se dejó de leer al aplicar los cambios.");
        let started = Instant::now();
        let nested = session.state() != SessionState::Ready;
        let transactions = session.capabilities().transactions;
        // En modo manual es mejor fallar que guardar algo que no se pueda revertir.
        let loose = match transactions {
            Some(transactions) => nested && !transactions.savepoints,
            None => !script.manual,
        };
        if loose {
            let outcome = self.change_rows(session, run, script).await;
            self.show_state(run, session);
            return match outcome {
                Some(outcome) => {
                    let undone = session.state() == SessionState::FailedTransaction;
                    self.update(run, |snapshot| {
                        snapshot.kept = if undone { 0 } else { snapshot.statement };
                    });
                    outcome
                }
                None => Outcome::Applied {
                    changes: script.statements.len(),
                    duration: started.elapsed(),
                },
            };
        }
        let (begin, undo) = match nested {
            true => (
                Transaction::Savepoint(SAVEPOINT.into()),
                Transaction::RollbackTo(SAVEPOINT.into()),
            ),
            false => (Transaction::Begin, Transaction::Rollback),
        };
        if let Err(error) = session.transaction(begin).await {
            return failure(error);
        }
        self.show_state(run, session);
        let mut outcome = self.change_rows(session, run, script).await;
        let commits = !nested && !script.manual;
        if outcome.is_none() && commits && !self.start_commit(run) {
            outcome = Some(Outcome::Cancelled);
        }
        if let Some(outcome) = outcome {
            if session.state() != SessionState::Lost
                && let Err(error) = session.transaction(undo).await
            {
                return Outcome::Failed(error);
            }
            self.show_state(run, session);
            return outcome;
        }
        if commits && let Err(error) = session.transaction(Transaction::Commit).await {
            // El servidor pudo comprobar algo al final y revertirla, o dejarla abierta.
            if matches!(
                session.state(),
                SessionState::InTransaction | SessionState::FailedTransaction
            ) {
                let _ = session.transaction(Transaction::Rollback).await;
            }
            return Outcome::Failed(error);
        }
        Outcome::Applied {
            changes: script.statements.len(),
            duration: started.elapsed(),
        }
    }

    /// A partir de aquí ya no se puede cancelar. Devuelve `false` si se canceló antes.
    fn start_commit(&self, run: &Run) -> bool {
        let mut started = false;
        self.update(run, |snapshot| {
            started = snapshot.phase != Phase::Cancelling;
            if started {
                snapshot.phase = Phase::Ending(End::Commit);
            }
        });
        started
    }

    /// `None` si cada sentencia cambió exactamente una fila.
    async fn change_rows(
        &self,
        session: &mut dyn Session,
        run: &Run,
        script: &Script,
    ) -> Option<Outcome> {
        for (index, text) in script.statements.iter().enumerate() {
            if run.cancel.is_cancelled() {
                return Some(Outcome::Cancelled);
            }
            self.update(run, |snapshot| snapshot.statement = index);
            match self.change_row(session, run, text).await {
                Ok(Some(1)) => {}
                Ok(_) => return Some(Outcome::Conflict { statement: index }),
                Err(error) => return Some(failure(error)),
            }
        }
        None
    }

    async fn change_row(
        &self,
        session: &mut dyn Session,
        run: &Run,
        text: &str,
    ) -> DbResult<Option<u64>> {
        let request = Request {
            execution: run.execution,
            text: text.to_owned(),
        };
        let mut stream = session.execute(request).await?;
        let mut rows = None;
        loop {
            match stream.next(Demand::default()).await? {
                StreamEvent::Done { affected, .. } => rows = affected,
                StreamEvent::Notice(notice) => self.update(run, |snapshot| {
                    add_notice(snapshot, notice);
                }),
                StreamEvent::Finished(_) => return Ok(rows),
                _ => {}
            }
        }
    }

    fn show_state(&self, run: &Run, session: &dyn Session) {
        self.update(run, |snapshot| {
            snapshot.session = Some(session.state());
            snapshot.transactions = session.capabilities().transactions;
        });
    }

    async fn read_statement(
        &self,
        session: &mut dyn Session,
        run: &Run,
        text: &str,
        results: &mut usize,
        last: bool,
    ) -> Outcome {
        let mut current: Option<Arc<ResultSet>> = None;
        let receiving = self.receive(session, run, text, results, &mut current, last);
        let outcome = receiving.await;
        if let Some(set) = current {
            set.set_status(match &outcome {
                Outcome::Done { .. }
                | Outcome::Ended(_)
                | Outcome::Applied { .. }
                | Outcome::Conflict { .. } => Status::Complete,
                Outcome::Cancelled => Status::Partial("Consulta cancelada.".into()),
                Outcome::Stopped(reason) => Status::Partial(reason.clone()),
                Outcome::Failed(error) => Status::Failed(error.clone()),
            });
        }
        outcome
    }

    /// Lee todo o, si es la última sentencia, lo que se vaya pidiendo. Al salir,
    /// `current` es el resultado que quedó a medias, si lo hay.
    async fn receive(
        &self,
        session: &mut dyn Session,
        run: &Run,
        text: &str,
        results: &mut usize,
        current: &mut Option<Arc<ResultSet>>,
        last: bool,
    ) -> Outcome {
        let request = Request {
            execution: run.execution,
            text: text.to_owned(),
        };
        let mut stream = match session.execute(request).await {
            Ok(stream) => stream,
            Err(error) => return failure(error),
        };
        let mut done = None;
        loop {
            match stream.next(Demand::default()).await {
                Ok(StreamEvent::SetStart { columns }) => {
                    let set = self.store.create(columns);
                    *current = Some(set.clone());
                    *results += 1;
                    self.update(run, |snapshot| {
                        snapshot.results.push(set);
                        snapshot.sources.push(snapshot.statement);
                    });
                }
                Ok(StreamEvent::Page(page)) => {
                    let Some(set) = current.clone() else {
                        return unexpected("El conector entregó filas sin columnas.");
                    };
                    let rows = page.first_row() + page.rows() as u64;
                    if let Err(error) = append(set.clone(), page).await {
                        return Outcome::Stopped(error.to_string());
                    }
                    self.update(run, |_| ());
                    if last {
                        self.wait_for_demand(run, &set, *results - 1, rows).await;
                    }
                }
                Ok(StreamEvent::SetEnd { .. }) => {
                    if let Some(set) = current.take() {
                        set.set_status(Status::Complete);
                    }
                }
                Ok(StreamEvent::Notice(notice)) => self.update(run, |snapshot| {
                    add_notice(snapshot, notice);
                }),
                Ok(StreamEvent::Done { affected, duration }) => {
                    done = Some(Outcome::Done { affected, duration });
                }
                Ok(StreamEvent::Finished(_)) => {
                    return done.unwrap_or_else(|| {
                        unexpected("El conector terminó sin indicar el resultado.")
                    });
                }
                Err(error) => return failure(error),
            }
        }
    }

    /// Espera a que se muestren filas cercanas a las `rows` ya recibidas. Al
    /// cancelar hay que seguir leyendo para llegar al final del flujo.
    async fn wait_for_demand(&self, run: &Run, set: &ResultSet, result: usize, rows: u64) {
        let wanted = |visible: &Visible| {
            let end = if visible.result == result {
                visible.rows.end
            } else {
                0
            };
            visible.all > 0 || end.saturating_add(AHEAD) > rows
        };
        let mut visible = self.visible.clone();
        if wanted(&visible.borrow()) || run.cancel.is_cancelled() {
            return;
        }
        set.set_status(Status::Paused);
        self.enter(run, Phase::Paused);
        tokio::select! {
            _ = visible.wait_for(wanted) => {}
            () = run.cancel.cancelled() => {}
        }
        set.set_status(Status::Receiving);
        self.enter(run, Phase::Running);
    }
}

/// Insiste hasta que el servidor acepta: la orden puede llegar antes de que la
/// consulta empiece. Solo termina si el motor no sabe cancelar.
async fn stop(canceller: &dyn Canceller, execution: ExecutionId) {
    loop {
        match canceller.cancel(execution).await {
            Ok(CancelOutcome::Unsupported) => return,
            Ok(CancelOutcome::Accepted) => std::future::pending().await,
            Ok(CancelOutcome::AlreadyFinished) | Err(_) => sleep(Duration::from_millis(50)).await,
        }
    }
}

async fn append(set: Arc<ResultSet>, page: dbv_core::page::Page) -> Result<(), StoreError> {
    let appended = spawn_blocking(move || set.append(page)).await;
    appended.unwrap_or_else(|error| Err(StoreError::Io(error.to_string())))
}

fn failure(error: DbError) -> Outcome {
    match error.kind {
        ErrorKind::Cancelled => Outcome::Cancelled,
        _ => Outcome::Failed(error),
    }
}

fn unexpected(message: &str) -> Outcome {
    let error = DbError::new(ErrorKind::Internal, message, SessionState::Ready);
    Outcome::Failed(error)
}
/// Lo que va entre dos sentencias.
pub fn separator(syntax: &Syntax) -> &'static str {
    match syntax.language {
        Language::Redis => "\n",
        _ => ";\n",
    }
}
