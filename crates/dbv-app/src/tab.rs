//! Una pestaña: su sesión, la consulta en curso y los resultados recibidos.
//!
//! La interfaz llama a los métodos de [`Tab`], que nunca esperan, y lee
//! [`Snapshot`]. Una tarea en segundo plano es la única dueña de la sesión.

use std::{
    ops::Range,
    pin::pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use dbv_core::{
    capabilities::Syntax,
    connector::{
        CancelOutcome, Canceller, Connector, Credentials, Demand, ExecutionId, Request, Session,
        SessionState, StreamEvent, Target,
    },
    error::{DbError, ErrorKind},
    results::{ResultSet, ResultStore, Status, StoreError},
};
use dbv_sql::secret::defines_secret;
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    task::spawn_blocking,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::connections::connect;
use crate::history::{Entry, History};

/// Filas que se leen por delante de la última visible.
const AHEAD: u64 = 1_000;

/// Tiempo que se da al servidor para cancelar antes de cerrar la conexión.
const GRACE: Duration = Duration::from_secs(5);

const MAX_NOTICES: usize = 100;

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    Idle,
    Connecting,
    Running,
    /// Hay más filas, pero nadie las ha pedido todavía.
    Paused,
    Cancelling,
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
}

/// Estado visible de la pestaña. Copiarlo es barato: las filas se comparten.
#[derive(Clone)]
pub struct Snapshot {
    execution: ExecutionId,
    pub phase: Phase,
    pub results: Vec<Arc<ResultSet>>,
    pub notices: Vec<String>,
    /// Sentencia en curso o, al terminar, la última que se ejecutó. Empieza en cero.
    pub statement: usize,
    /// `None` si nunca se llegó a conectar.
    pub session: Option<SessionState>,
}

/// Al descartarla se abandona la consulta y se cierra la sesión.
pub struct Tab {
    history: Option<History>,
    syntax: Syntax,
    jobs: mpsc::UnboundedSender<Job>,
    current: Mutex<Run>,
    visible: watch::Sender<Visible>,
    snapshot: watch::Sender<Snapshot>,
}

/// Filas que se están mostrando.
#[derive(Debug, Clone, Default)]
struct Visible {
    result: usize,
    rows: Range<u64>,
}

#[derive(Clone)]
struct Run {
    execution: ExecutionId,
    cancel: CancellationToken,
    /// Nadie espera ya esta consulta: otra la sustituye o la pestaña se cerró.
    abandon: CancellationToken,
}

struct Job {
    entry: Option<Entry>,
    run: Run,
    statements: Vec<String>,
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
            notices: Vec::new(),
            statement: 0,
            session: None,
        });
        let visible = watch::Sender::new(Visible::default());
        runtime.spawn(bring_visible(visible.subscribe(), snapshot.clone()));
        let syntax = connector.syntax();
        let worker = Worker {
            connector,
            target,
            credentials,
            store,
            snapshot: snapshot.clone(),
            visible: visible.subscribe(),
        };
        runtime.spawn(worker.work(queue));
        Self {
            history: None,
            syntax,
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
        &self.syntax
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
        current.abandon.cancel();
        *current = Run {
            execution: ExecutionId(current.execution.0 + 1),
            cancel: CancellationToken::new(),
            abandon: CancellationToken::new(),
        };
        self.visible.send_replace(Visible::default());
        let connected = previous.session.is_some_and(|s| s != SessionState::Lost);
        self.snapshot.send_replace(Snapshot {
            execution: current.execution,
            phase: if connected {
                Phase::Running
            } else {
                Phase::Connecting
            },
            results: Vec::new(),
            notices: Vec::new(),
            statement: 0,
            session: previous.session,
        });
        let job = Job {
            entry: self.record(source, &statements),
            run: current.clone(),
            statements,
        };
        self.jobs.send(job).is_ok()
    }

    fn record(&self, source: &str, statements: &[String]) -> Option<Entry> {
        let secret = |text: &String| defines_secret(text, &self.syntax);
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
        self.visible.send_replace(Visible { result, rows });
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
        let Visible { result, rows } = visible.borrow_and_update().clone();
        let set = snapshot.borrow().results.get(result).cloned();
        let Some(set) = set else { continue };
        let missing = set.view(rows).missing;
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
    connector: Arc<dyn Connector>,
    target: Target,
    credentials: Credentials,
    store: Arc<ResultStore>,
    snapshot: watch::Sender<Snapshot>,
    visible: watch::Receiver<Visible>,
}

impl Worker {
    async fn work(self, mut queue: mpsc::UnboundedReceiver<Job>) {
        let mut slot: Option<Box<dyn Session>> = None;
        while let Some(mut job) = queue.recv().await {
            if job.run.abandon.is_cancelled() {
                continue;
            }
            let outcome = self.execute(&mut slot, &job).await;
            // Si otra la sustituyó a media lectura, no se sabe cómo habría acabado.
            if let Some(entry) = job.entry.take_if(|_| !job.run.abandon.is_cancelled()) {
                entry.finish(&outcome);
            }
            let session = slot.as_ref().map(|session| session.state());
            self.update(&job.run, |snapshot| {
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

    /// Deja en `slot` la sesión si se puede volver a usar.
    async fn execute(&self, slot: &mut Option<Box<dyn Session>>, job: &Job) -> Outcome {
        let run = &job.run;
        let usable = slot.take_if(|s| s.state() != SessionState::Lost);
        let mut session = match usable {
            Some(session) => session,
            None => {
                *slot = None;
                let opened = tokio::select! {
                    biased;
                    () = run.abandon.cancelled() => return Outcome::Cancelled,
                    () = run.cancel.cancelled() => return Outcome::Cancelled,
                    opened = connect(&*self.connector, &self.target, &self.credentials) => opened,
                };
                match opened {
                    Ok(session) => session,
                    Err(error) => return Outcome::Failed(error),
                }
            }
        };
        self.update(run, |snapshot| snapshot.session = Some(session.state()));
        self.enter(run, Phase::Running);
        let canceller = session.canceller();
        let outcome = {
            let mut reading = pin!(self.read(session.as_mut(), job));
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

    async fn read(&self, session: &mut dyn Session, job: &Job) -> Outcome {
        let mut results = 0;
        let (mut total, mut elapsed) = (None, Duration::ZERO);
        for (index, text) in job.statements.iter().enumerate() {
            // Una cancelación pudo llegar tarde para la sentencia anterior.
            if job.run.cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            self.update(&job.run, |snapshot| snapshot.statement = index);
            let last = index + 1 == job.statements.len();
            match self
                .read_statement(session, job, text, &mut results, last)
                .await
            {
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

    async fn read_statement(
        &self,
        session: &mut dyn Session,
        job: &Job,
        text: &str,
        results: &mut usize,
        last: bool,
    ) -> Outcome {
        let mut current: Option<Arc<ResultSet>> = None;
        let receiving = self.receive(session, &job.run, text, results, &mut current, last);
        let outcome = receiving.await;
        if let Some(set) = current {
            set.set_status(match &outcome {
                Outcome::Done { .. } => Status::Complete,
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
                    self.update(run, |snapshot| snapshot.results.push(set));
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
            end.saturating_add(AHEAD) > rows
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
