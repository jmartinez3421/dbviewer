//! Envía al servidor lo que se lee de un archivo.

use std::{
    future::pending,
    mem,
    ops::Range,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use dbv_core::{
    connector::{
        Canceller, DbResult, Demand, ExecutionId, Request, Session, SessionState, StreamEvent,
        Transaction,
    },
    edit::{ChangeSql, Insert, literal},
    error::{DbError, ErrorKind},
};
use tokio::{
    sync::{mpsc, watch},
    task::spawn_blocking,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

use super::{
    End, Importer, Progress, Rows, Script,
    file::{ABANDONED, Field, Layout, Problem, each_row},
};
use crate::{
    connections::connect,
    export::{INSERT_BYTES, INSERT_ROWS},
};

const SAVEPOINT: &str = "dbviewer_importar";

const NOTHING: &str = "No se ha importado nada.";

/// Veces que se pide cancelar antes de cerrar la conexión, y cada cuánto.
const ATTEMPTS: usize = 50;
const PAUSE: Duration = Duration::from_millis(100);

pub(crate) enum Work {
    Rows(Rows),
    Script(Arc<Script>),
}

/// Filas ya escritas como van en la sentencia, con su sitio en el archivo.
struct Batch {
    rows: Vec<String>,
    places: Vec<u64>,
}

pub(crate) async fn import(
    importer: &Importer,
    work: Work,
    cancel: &CancellationToken,
    progress: &watch::Sender<Progress>,
) -> End {
    let partial = matches!(&work, Work::Script(script) if !script.is_revertible());
    let opened = tokio::select! {
        biased;
        () = cancel.cancelled() => return End::Cancelled { partial: false },
        opened = connect(&*importer.connector, &importer.target, &importer.credentials) => opened,
    };
    let mut session = match opened {
        Ok(session) => session,
        Err(error) => return End::Failed(format!("{error} {NOTHING}")),
    };
    let canceller = session.canceller();
    let (execution, committing) = (AtomicU64::new(0), AtomicBool::new(false));
    let end = {
        let mut runner = Runner {
            session: session.as_mut(),
            execution: &execution,
            committing: &committing,
            cancel,
            progress,
        };
        let mut working = pin!(async {
            match work {
                Work::Rows(rows) => runner.rows(rows, importer.sql).await,
                Work::Script(script) => runner.script(&script).await,
            }
        });
        tokio::select! {
            biased;
            end = &mut working => Some(end),
            () = async {
                cancel.cancelled().await;
                interrupt(&*canceller, &execution, &committing).await;
            } => None,
        }
    };
    match end {
        Some(end) => {
            session.close().await;
            end
        }
        // El servidor no contesta. Al cerrar la conexión revierte lo que no se confirmó.
        None => End::Cancelled { partial },
    }
}

/// Insiste, porque la orden puede llegar entre dos sentencias. Termina cuando ya no merece
/// la pena esperar más.
async fn interrupt(canceller: &dyn Canceller, execution: &AtomicU64, committing: &AtomicBool) {
    for _ in 0..ATTEMPTS {
        if committing.load(Ordering::Relaxed) {
            // Cortar ahora dejaría sin saber si se guardó.
            return pending().await;
        }
        let current = ExecutionId(execution.load(Ordering::Relaxed));
        let _ = timeout(PAUSE * 10, canceller.cancel(current)).await;
        sleep(PAUSE).await;
    }
}

struct Runner<'a> {
    session: &'a mut dyn Session,
    execution: &'a AtomicU64,
    committing: &'a AtomicBool,
    cancel: &'a CancellationToken,
    progress: &'a watch::Sender<Progress>,
}

impl Runner<'_> {
    /// Ejecuta una sentencia y descarta lo que devuelva.
    async fn execute(&mut self, text: &str) -> DbResult<()> {
        let execution = self.execution.fetch_add(1, Ordering::Relaxed) + 1;
        let request = Request {
            execution: ExecutionId(execution),
            text: text.to_owned(),
        };
        let mut stream = self.session.execute(request).await?;
        loop {
            if let StreamEvent::Finished(_) = stream.next(Demand::default()).await? {
                return Ok(());
            }
        }
    }

    async fn rollback(&mut self) {
        let open = matches!(
            self.session.state(),
            SessionState::InTransaction | SessionState::FailedTransaction
        );
        if open {
            // Si falla, la conexión se cierra y el efecto es el mismo.
            let _ = self.session.transaction(Transaction::Rollback).await;
        }
    }

    /// Devuelve cómo acabó: a partir de aquí ya no se puede cancelar.
    async fn commit(&mut self) -> End {
        if self.cancel.is_cancelled() {
            self.rollback().await;
            return End::Cancelled { partial: false };
        }
        self.committing.store(true, Ordering::Relaxed);
        self.progress
            .send_modify(|progress| progress.committing = true);
        match self.session.transaction(Transaction::Commit).await {
            Ok(_) => End::Done,
            Err(error) if error.kind == ErrorKind::OutcomeUnknown => End::Failed(error.to_string()),
            Err(error) => {
                self.rollback().await;
                End::Failed(format!("{error} {NOTHING}"))
            }
        }
    }

    async fn rows(&mut self, rows: Rows, sql: &'static dyn ChangeSql) -> End {
        let layout = rows.sheet.layout;
        let chosen = rows.places.iter().flatten();
        let chosen: Vec<_> = chosen.map(|place| &rows.table.columns[*place]).collect();
        let overriding = chosen.iter().any(|column| column.numbered);
        let names = chosen.iter().map(|column| column.name.as_str());
        let insert = Insert::new(sql, &rows.table.path, names, overriding);
        if let Err(error) = self.session.transaction(Transaction::Begin).await {
            return End::Failed(format!("{error} {NOTHING}"));
        }
        // Al salir se descarta `batches`, y quien lee el archivo se detiene.
        let (sender, mut batches) = mpsc::channel(2);
        let reading = spawn_blocking(move || write_rows(&rows, sql, &sender));
        while let Some(batch) = batches.recv().await {
            if self.cancel.is_cancelled() {
                break;
            }
            if let Err(end) = self.send(&insert, &batch, layout).await {
                self.rollback().await;
                return end;
            }
            let sent = batch.rows.len() as u64;
            self.progress.send_modify(|progress| progress.done += sent);
        }
        drop(batches);
        // Solo se confirma si el archivo se leyó hasta el final.
        let read = reading.await;
        if !self.cancel.is_cancelled() {
            let problem = match read {
                Ok(Ok(())) => None,
                Ok(Err(problem)) => Some(problem.0),
                Err(error) => Some(error.to_string()),
            };
            if let Some(problem) = problem {
                self.rollback().await;
                return End::Failed(format!("{problem} {NOTHING}"));
            }
        }
        self.commit().await
    }

    /// Añade unas filas. Si alguna falla, averigua cuál.
    async fn send(&mut self, insert: &Insert, batch: &Batch, layout: Layout) -> Result<(), End> {
        let savepoint = Transaction::Savepoint(SAVEPOINT.into());
        let sent = match self.session.transaction(savepoint).await {
            Ok(_) => self.execute(&insert.statement(&batch.rows)).await,
            Err(error) => Err(error),
        };
        let sent = match sent {
            Ok(()) => {
                let release = Transaction::Release(SAVEPOINT.into());
                self.session.transaction(release).await.map(|_| ())
            }
            Err(error) => Err(error),
        };
        let Err(error) = sent else { return Ok(()) };
        if error.kind == ErrorKind::Cancelled || self.cancel.is_cancelled() {
            return Err(End::Cancelled { partial: false });
        }
        let found = match error.session {
            SessionState::Lost => None,
            _ => self.find(insert, &batch.rows).await,
        };
        if self.cancel.is_cancelled() {
            return Err(End::Cancelled { partial: false });
        }
        let (first, last) = (batch.places[0], batch.places[batch.places.len() - 1]);
        let (place, error) = match found {
            Some((row, error)) => (layout.place(batch.places[row]), error),
            None if first == last => (layout.place(first), error),
            None => (format!("{} a {last}", layout.place(first)), error),
        };
        Err(End::Failed(format!("{place}: {error} {NOTHING}")))
    }

    /// Busca la primera fila que falla partiendo el lote por la mitad. Las que van delante
    /// se quedan puestas, porque el fallo puede depender de ellas.
    async fn find(&mut self, insert: &Insert, rows: &[String]) -> Option<(usize, DbError)> {
        let mut left: Range<usize> = 0..rows.len();
        loop {
            let undo = Transaction::RollbackTo(SAVEPOINT.into());
            self.session.transaction(undo).await.ok()?;
            let middle = left.start + left.len().div_ceil(2);
            let tried = self
                .execute(&insert.statement(&rows[left.start..middle]))
                .await;
            match tried {
                Err(error) if left.len() == 1 => return Some((left.start, error)),
                Err(_) => left.end = middle,
                Ok(()) if middle == left.end => return None,
                Ok(()) => {
                    let savepoint = Transaction::Savepoint(SAVEPOINT.into());
                    self.session.transaction(savepoint).await.ok()?;
                    left.start = middle;
                }
            }
        }
    }

    async fn script(&mut self, script: &Script) -> End {
        let whole = script.is_revertible();
        if whole && let Err(error) = self.session.transaction(Transaction::Begin).await {
            return End::Failed(format!("{error} {NOTHING}"));
        }
        for index in 0..script.len() {
            let sent = match self.cancel.is_cancelled() {
                true => Err(None),
                false => self.execute(script.statement(index)).await.map_err(Some),
            };
            let Err(error) = sent else {
                self.progress.send_modify(|progress| progress.done += 1);
                continue;
            };
            self.rollback().await;
            let partial = !whole && index > 0;
            let Some(error) = error.filter(|error| error.kind != ErrorKind::Cancelled) else {
                return End::Cancelled { partial };
            };
            let kept = match partial {
                true => {
                    "Lo anterior ya se ha ejecutado y no se ha revertido, salvo lo que el archivo \
                     dejara sin confirmar."
                }
                false => NOTHING,
            };
            let line = script.line(index, error.position.unwrap_or(0));
            return End::Failed(format!("Línea {line}: {error} {kept}"));
        }
        if whole {
            return self.commit().await;
        }
        if self.session.state() != SessionState::Ready {
            self.rollback().await;
            return End::Failed(
                "El archivo abre una transacción y no la confirma, así que se ha revertido.".into(),
            );
        }
        End::Done
    }
}

/// Lee el archivo y prepara las filas. Se detiene si ya nadie las espera.
fn write_rows(
    rows: &Rows,
    sql: &dyn ChangeSql,
    batches: &mpsc::Sender<Batch>,
) -> Result<(), Problem> {
    let layout = rows.sheet.layout;
    let mut batch = (Vec::new(), Vec::new(), 0);
    let send = |(rows, places, _): (Vec<String>, Vec<u64>, usize)| {
        let sent = batches.blocking_send(Batch { rows, places });
        sent.map_err(|_| Problem(ABANDONED.into()))
    };
    let mut count = 0;
    each_row(&rows.open, layout, |place, fields| {
        let mut values = Vec::with_capacity(fields.len());
        for (index, target) in rows.places.iter().enumerate() {
            let Some(target) = target else { continue };
            let column = &rows.table.columns[*target];
            // Un objeto puede no tener aún todos los campos.
            let value = fields.get(index).unwrap_or(&Field::Missing).value(column);
            let value = literal(sql, column, &value)
                .map_err(|problem| Problem(format!("{}: {problem}", layout.place(place))))?;
            values.push(value);
        }
        if fields.len() > rows.places.len() {
            return Err(Problem("El archivo ha cambiado desde que se leyó.".into()));
        }
        count += 1;
        let row = format!("({})", values.join(", "));
        batch.2 += row.len();
        batch.0.push(row);
        batch.1.push(place);
        if batch.0.len() >= INSERT_ROWS || batch.2 >= INSERT_BYTES {
            send(mem::take(&mut batch))?;
        }
        Ok(())
    })?;
    if !batch.0.is_empty() {
        send(batch)?;
    }
    match count == rows.sheet.rows {
        true => Ok(()),
        false => Err(Problem("El archivo ha cambiado desde que se leyó.".into())),
    }
}
