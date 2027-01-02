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
    edit::{Change, ChangeSql, Changer, Documents, FieldKind, Insert, NewValue, Table, literal},
    error::{DbError, ErrorKind},
};
use tokio::{
    sync::{mpsc, watch},
    task::{JoinHandle, spawn_blocking},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

use super::{
    Destination, End, Importer, Open, Progress, Rows, Script, Sheet,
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
struct Batch<T = String> {
    rows: Vec<T>,
    places: Vec<u64>,
}

/// Lo que se lee de un archivo mientras se envía lo anterior.
type Reading = JoinHandle<Result<(), Problem>>;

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
                Work::Rows(Rows { open, sheet, to }) => match (to, importer) {
                    (Destination::Table { table, places }, Importer { sql: Some(sql), .. }) => {
                        runner.rows(&open, &sheet, &table, places, *sql).await
                    }
                    (Destination::Documents { path, kinds }, importer) => {
                        let documents = importer.documents();
                        let documents = documents.expect("el destino salió de este importador");
                        runner
                            .documents(&open, &sheet, &path, kinds, documents)
                            .await
                    }
                    (Destination::Table { table, places }, importer) => {
                        let changer = importer.changer;
                        runner.changes(&open, &sheet, &table, places, changer).await
                    }
                },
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
        self.count(text).await.map(|_| ())
    }

    /// Ejecuta una sentencia y dice cuántas filas cambia, si se sabe.
    async fn count(&mut self, text: &str) -> DbResult<Option<u64>> {
        let execution = self.execution.fetch_add(1, Ordering::Relaxed) + 1;
        let request = Request {
            execution: ExecutionId(execution),
            text: text.to_owned(),
        };
        let mut stream = self.session.execute(request).await?;
        let mut count = None;
        loop {
            match stream.next(Demand::default()).await? {
                StreamEvent::Done { affected, .. } => count = affected,
                StreamEvent::Finished(_) => return Ok(count),
                _ => {}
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

    async fn rows(
        &mut self,
        open: &Open,
        sheet: &Sheet,
        table: &Arc<Table>,
        places: Vec<Option<usize>>,
        sql: &'static dyn ChangeSql,
    ) -> End {
        let layout = sheet.layout;
        let chosen = places.iter().flatten();
        let chosen: Vec<_> = chosen.map(|place| &table.columns[*place]).collect();
        let overriding = chosen.iter().any(|column| column.numbered);
        let names = chosen.iter().map(|column| column.name.as_str());
        let insert = Insert::new(sql, &table.path, names, overriding);
        if let Err(error) = self.session.transaction(Transaction::Begin).await {
            return End::Failed(format!("{error} {NOTHING}"));
        }
        let table = table.clone();
        let (mut batches, reading) = read_rows(open, sheet, move |fields| {
            let mut values = Vec::with_capacity(fields.len());
            for (index, target) in places.iter().enumerate() {
                let Some(target) = target else { continue };
                let column = &table.columns[*target];
                // Un objeto puede no tener aún todos los campos.
                let value = fields.get(index).unwrap_or(&Field::Missing).value(column);
                values.push(literal(sql, column, &value)?);
            }
            let row = format!("({})", values.join(", "));
            Ok((row.len(), row))
        });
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
        let problem = problem(reading).await;
        if let Some(problem) = problem.filter(|_| !self.cancel.is_cancelled()) {
            self.rollback().await;
            return End::Failed(format!("{problem} {NOTHING}"));
        }
        self.commit().await
    }

    /// Añade documentos sin una transacción, que en MongoDB no siempre existe y no dura lo
    /// que una importación larga. Recuerda los añadidos para quitarlos si algo falla.
    async fn documents(
        &mut self,
        open: &Open,
        sheet: &Sheet,
        path: &[String],
        kinds: Vec<Option<FieldKind>>,
        documents: &'static dyn Documents,
    ) -> End {
        // Cortar una orden dejaría sin saber qué se añadió: se espera a que termine.
        self.committing.store(true, Ordering::Relaxed);
        let layout = sheet.layout;
        let names = sheet.columns.clone();
        let (mut batches, reading) = read_rows(open, sheet, move |fields| {
            let mut found = Vec::with_capacity(fields.len());
            for ((name, kind), field) in names.iter().zip(&kinds).zip(fields) {
                let Some(kind) = kind else { continue };
                let value = field.document_value(documents, *kind);
                if let Some(value) = value.map_err(|problem| format!("«{name}»: {problem}"))? {
                    found.push((name.as_str(), value));
                }
            }
            let nested = matches!(layout, Layout::Csv { .. });
            let document = documents.document(&found, nested)?;
            Ok((document.text.len(), document))
        });
        let mut added: Vec<String> = Vec::new();
        let mut failure = None;
        while let Some(Batch { rows, places }) = batches.recv().await {
            if self.cancel.is_cancelled() {
                break;
            }
            let (order, starts) = documents.insert(path, &rows);
            let sent = self.execute(&order).await;
            let mut ids = rows.into_iter().map(|document| document.id);
            let Err(error) = sent else {
                added.extend(ids);
                self.progress
                    .send_modify(|progress| progress.done = added.len() as u64);
                continue;
            };
            // Los anteriores al que falló sí se añadieron. Ese no: puede que su
            // identificador ya fuera de otro documento, que no hay que borrar.
            let failed = error
                .position
                .and_then(|at| starts.iter().rposition(|start| *start <= at));
            let place = match failed {
                Some(index) => {
                    added.extend(ids.by_ref().take(index));
                    layout.place(places[index])
                }
                None => format!("{} a {}", layout.place(places[0]), places[places.len() - 1]),
            };
            failure = Some(format!("{place}: {error}"));
            break;
        }
        drop(batches);
        let problem = problem(reading).await;
        let cancelled = self.cancel.is_cancelled();
        let failure = failure.or(problem.filter(|_| !cancelled));
        if failure.is_none() && !cancelled {
            return End::Done;
        }
        let kept = self.remove(documents, path, &added).await;
        let Some(failure) = failure else {
            return End::Cancelled { partial: kept > 0 };
        };
        End::Failed(match (kept, added.len()) {
            (0, 0) => format!("{failure} {NOTHING}"),
            (0, _) => format!("{failure} Se ha quitado lo que ya se había añadido."),
            (kept, _) => format!(
                "{failure} No se ha podido quitar lo que ya se había añadido: pueden quedar \
                 {kept} documentos."
            ),
        })
    }

    /// Añade filas con una orden para cada una. Cada lote entra entero o nada, pero los
    /// anteriores se quedan.
    async fn changes(
        &mut self,
        open: &Open,
        sheet: &Sheet,
        table: &Arc<Table>,
        places: Vec<Option<usize>>,
        changer: &'static dyn Changer,
    ) -> End {
        // Cortar una orden dejaría sin saber qué se añadió: se espera a que termine.
        self.committing.store(true, Ordering::Relaxed);
        let layout = sheet.layout;
        let table = table.clone();
        let (mut batches, reading) = read_rows(open, sheet, move |fields| {
            let chosen = places.iter().zip(fields);
            let values = chosen.filter_map(|(place, field)| {
                let place = (*place)?;
                let value = field.value(&table.columns[place]);
                // Lo que el archivo no trae no se escribe.
                (value != NewValue::Default).then_some((place, value))
            });
            let values = values.collect();
            let order = changer.statement(&table, &Change::Insert { values })?;
            Ok((order.len(), order))
        });
        let mut added = 0;
        let mut failure = None;
        while let Some(Batch { rows, places }) = batches.recv().await {
            if self.cancel.is_cancelled() {
                break;
            }
            let sent = match self.count(&rows.join("\n")).await {
                // Suelta, una orden que no hace nada no es un error.
                Ok(Some(0)) => {
                    let message = "No se ha añadido: ya existía.";
                    let state = self.session.state();
                    Err(DbError::new(ErrorKind::Conflict, message, state))
                }
                sent => sent,
            };
            let Err(error) = sent else {
                added += rows.len() as u64;
                self.progress.send_modify(|progress| progress.done = added);
                continue;
            };
            let before = |at: usize| {
                let mut end = 0;
                let ends = rows.iter().map(|row| {
                    end += row.len() + 1;
                    end
                });
                ends.take_while(|end| *end <= at).count()
            };
            let place = match error.position {
                Some(at) => layout.place(places[before(at).min(places.len() - 1)]),
                None => format!("{} a {}", layout.place(places[0]), places[places.len() - 1]),
            };
            failure = Some(format!("{place}: {error}"));
            break;
        }
        drop(batches);
        let problem = problem(reading).await;
        let cancelled = self.cancel.is_cancelled();
        match failure.or(problem.filter(|_| !cancelled)) {
            None if cancelled => End::Cancelled { partial: added > 0 },
            None => End::Done,
            Some(failure) if added == 0 => End::Failed(format!("{failure} {NOTHING}")),
            Some(failure) => End::Failed(format!(
                "{failure} Las {added} filas anteriores ya se han importado y se quedan."
            )),
        }
    }

    /// Quita los documentos añadidos. Devuelve cuántos pueden quedar.
    async fn remove(
        &mut self,
        documents: &dyn Documents,
        path: &[String],
        added: &[String],
    ) -> usize {
        let mut left = added.len();
        for ids in added.chunks(INSERT_ROWS) {
            if self.execute(&documents.remove(path, ids)).await.is_err() {
                break;
            }
            left -= ids.len();
        }
        left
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

/// Por qué no se leyó el archivo hasta el final.
async fn problem(reading: Reading) -> Option<String> {
    match reading.await {
        Ok(Ok(())) => None,
        Ok(Err(problem)) => Some(problem.0),
        Err(error) => Some(error.to_string()),
    }
}

/// Lee el archivo y prepara sus filas con `write`, que dice también lo que ocupan. Al
/// descartar los lotes se detiene.
fn read_rows<T: Send + 'static>(
    open: &Open,
    sheet: &Sheet,
    write: impl Fn(&[Field]) -> Result<(usize, T), String> + Send + 'static,
) -> (mpsc::Receiver<Batch<T>>, Reading) {
    let (sender, batches) = mpsc::channel(2);
    let (open, layout) = (open.clone(), sheet.layout);
    let (columns, rows) = (sheet.columns.len(), sheet.rows);
    let reading = spawn_blocking(move || {
        let changed = || Problem("El archivo ha cambiado desde que se leyó.".into());
        let send = |(rows, places, _): (Vec<T>, Vec<u64>, usize)| {
            let sent = sender.blocking_send(Batch { rows, places });
            sent.map_err(|_| Problem(ABANDONED.into()))
        };
        let mut batch = (Vec::new(), Vec::new(), 0);
        let mut count = 0;
        each_row(&open, layout, |place, fields| {
            if fields.len() > columns {
                return Err(changed());
            }
            let written = write(fields);
            let (size, row) = written
                .map_err(|problem| Problem(format!("{}: {problem}", layout.place(place))))?;
            count += 1;
            batch.0.push(row);
            batch.1.push(place);
            batch.2 += size;
            if batch.0.len() >= INSERT_ROWS || batch.2 >= INSERT_BYTES {
                send(mem::take(&mut batch))?;
            }
            Ok(())
        })?;
        if !batch.0.is_empty() {
            send(batch)?;
        }
        match count == rows {
            true => Ok(()),
            false => Err(changed()),
        }
    });
    (batches, reading)
}
