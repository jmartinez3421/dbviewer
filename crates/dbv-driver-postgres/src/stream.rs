use std::{collections::VecDeque, mem, pin::Pin, sync::Arc, time::Duration};

use dbv_core::{
    connector::{BoxFuture, DbResult, Demand, ResultStream, Session, SessionState, StreamEvent},
    error::{DbError, ErrorKind},
    page::PageBuilder,
    value::{Column, LogicalType, Value},
};
use futures_util::{FutureExt, StreamExt};
use tokio::time::{Instant, sleep_until};
use tokio_postgres::{SimpleColumn, SimpleQueryMessage, SimpleQueryRow, SimpleQueryStream};

use crate::{cancel::Running, session::PgSession, values};

/// Una página incompleta se entrega si la siguiente fila tarda más que esto.
const PATIENCE: Duration = Duration::from_millis(50);

pub(crate) struct PgStream<'a> {
    session: &'a mut PgSession,
    /// `None` cuando la ejecución ya terminó.
    running: Option<Running>,
    /// Si la sesión estaba dentro de una transacción al empezar.
    in_transaction: bool,
    rows: Pin<Box<SimpleQueryStream>>,
    prepared: Vec<Column>,
    text: String,
    started: Instant,
    set: Option<Set>,
    /// Lo leído vive aquí y no en el futuro de `next`: abandonarlo no pierde nada.
    events: VecDeque<DbResult<StreamEvent>>,
    error: Option<tokio_postgres::Error>,
    done: Option<StreamEvent>,
}

/// Conjunto de resultados que se está leyendo.
struct Set {
    columns: Arc<[Column]>,
    page: PageBuilder,
    page_bytes: usize,
    page_started: Instant,
    rows: u64,
}

impl Set {
    fn new(columns: Arc<[Column]>) -> Self {
        Self {
            page: PageBuilder::new(0, columns.len()),
            columns,
            page_bytes: 0,
            page_started: Instant::now(),
            rows: 0,
        }
    }

    fn take_page(&mut self) -> Option<StreamEvent> {
        if self.page.is_empty() {
            return None;
        }
        let next = PageBuilder::new(self.rows, self.columns.len());
        self.page_bytes = 0;
        Some(StreamEvent::Page(
            mem::replace(&mut self.page, next).finish(),
        ))
    }

    /// Añade una fila y devuelve la página que haya quedado completa.
    fn push(&mut self, row: &SimpleQueryRow, demand: Demand) -> [Option<StreamEvent>; 2] {
        let values: Vec<_> = self
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| match row.get(index) {
                Some(text) => values::parse(column.logical_type, &column.native_type, text),
                None => Value::Null,
            })
            .collect();
        let bytes: usize = values.iter().map(Value::byte_size).sum();
        let before = if self.page_bytes + bytes > demand.max_bytes {
            self.take_page()
        } else {
            None
        };
        if self.page.is_empty() {
            self.page_started = Instant::now();
        }
        self.page.push_row(values);
        self.page_bytes += bytes;
        self.rows += 1;
        let after = if self.page.rows() >= demand.max_rows {
            self.take_page()
        } else {
            None
        };
        [before, after]
    }
}

enum Input {
    Message(Option<Result<SimpleQueryMessage, tokio_postgres::Error>>),
    Notice(String),
    /// La siguiente fila se retrasa.
    Late,
}

impl<'a> PgStream<'a> {
    pub(crate) fn new(
        session: &'a mut PgSession,
        running: Running,
        rows: SimpleQueryStream,
        columns: &[tokio_postgres::Column],
        text: String,
    ) -> Self {
        Self {
            in_transaction: session.state() != SessionState::Ready,
            session,
            running: Some(running),
            rows: Box::pin(rows),
            prepared: columns.iter().map(column).collect(),
            text,
            started: Instant::now(),
            set: None,
            events: VecDeque::new(),
            error: None,
            done: None,
        }
    }

    async fn wait(&mut self) -> Input {
        if let Ok(notice) = self.session.notices.try_recv() {
            return Input::Notice(notice);
        }
        // Casi siempre hay filas esperando: evita crear un temporizador por cada una.
        if let Some(message) = self.rows.next().now_or_never() {
            return Input::Message(message);
        }
        let partial = self.set.as_ref().filter(|set| !set.page.is_empty());
        let deadline = partial.map(|set| set.page_started + PATIENCE);
        tokio::select! {
            biased;
            Some(notice) = self.session.notices.recv() => Input::Notice(notice),
            message = self.rows.next() => Input::Message(message),
            () = sleep_until(deadline.unwrap_or(self.started)), if deadline.is_some() => Input::Late,
        }
    }

    fn accept(&mut self, input: Input, demand: Demand) {
        match input {
            Input::Notice(text) => self.emit(StreamEvent::Notice(text)),
            Input::Late => self.flush(),
            Input::Message(Some(Ok(message))) => self.message(message, demand),
            // Tras un error del servidor aún falta saber cómo queda la sesión.
            Input::Message(Some(Err(error))) if error.as_db_error().is_some() => {
                self.flush();
                self.error = Some(error);
            }
            Input::Message(Some(Err(error))) => {
                self.flush();
                self.broken(&error);
            }
            Input::Message(None) => self.finish(),
        }
    }

    fn emit(&mut self, event: StreamEvent) {
        self.events.push_back(Ok(event));
    }

    fn flush(&mut self) {
        let page = self.set.as_mut().and_then(Set::take_page);
        self.events.extend(page.map(Ok));
    }

    fn message(&mut self, message: SimpleQueryMessage, demand: Demand) {
        match message {
            SimpleQueryMessage::RowDescription(names) => {
                let columns = self.columns(&names);
                self.set = Some(Set::new(columns.clone()));
                self.emit(StreamEvent::SetStart { columns });
            }
            SimpleQueryMessage::Row(row) => {
                if let Some(set) = &mut self.set {
                    let pages = set.push(&row, demand);
                    self.events.extend(pages.into_iter().flatten().map(Ok));
                }
            }
            SimpleQueryMessage::CommandComplete(rows) => {
                self.flush();
                let affected = match self.set.take() {
                    Some(set) => {
                        self.emit(StreamEvent::SetEnd { rows: set.rows });
                        None
                    }
                    None => Some(rows),
                };
                self.done = Some(StreamEvent::Done {
                    affected,
                    duration: self.started.elapsed(),
                });
            }
            _ => {}
        }
    }

    /// Las columnas preparadas, salvo que la tabla cambiara justo antes de ejecutar.
    fn columns(&self, names: &[SimpleColumn]) -> Arc<[Column]> {
        let prepared = self.prepared.iter().map(|column| column.name.as_str());
        if prepared.eq(names.iter().map(SimpleColumn::name)) {
            return self.prepared.as_slice().into();
        }
        let unknown = names.iter().map(|column| Column {
            name: column.name().into(),
            native_type: "unknown".into(),
            logical_type: LogicalType::Unknown,
            nullable: None,
            origin: None,
        });
        unknown.collect()
    }

    /// El servidor terminó y ya se conoce el estado de la sesión.
    fn finish(&mut self) {
        self.running = None;
        self.session.behind = false;
        let last = match self.error.take() {
            Some(error) => Err(self.session.fail(&error, &self.text)),
            None => Ok(self.done.take().unwrap_or(StreamEvent::Done {
                affected: None,
                duration: self.started.elapsed(),
            })),
        };
        self.events.push_back(last);
    }

    /// La conexión se cortó o el servidor espera algo que este flujo no sabe dar.
    fn broken(&mut self, error: &tokio_postgres::Error) {
        self.running = None;
        // Si el servidor se despidió con un error, explica más que el corte.
        let reason = self.error.take();
        let error = reason.as_ref().unwrap_or(error);
        let error = self.session.fail(error, &self.text);
        self.session.lost = true;
        let error = match error.kind {
            ErrorKind::Internal => DbError::new(
                ErrorKind::Unsupported,
                "Esta sentencia necesita un intercambio de datos que no se admite. \
                 Se cerró la conexión.",
                SessionState::Lost,
            ),
            _ => DbError {
                session: SessionState::Lost,
                ..error
            },
        };
        self.events.push_back(Err(error));
    }
}

impl ResultStream for PgStream<'_> {
    fn next(&mut self, demand: Demand) -> BoxFuture<'_, DbResult<StreamEvent>> {
        Box::pin(async move {
            loop {
                if let Some(event) = self.events.pop_front() {
                    return event;
                }
                if self.running.is_none() {
                    return Ok(StreamEvent::Finished(self.session.state()));
                }
                let input = self.wait().await;
                self.accept(input, demand);
            }
        })
    }
}

impl Drop for PgStream<'_> {
    /// Fuera de una transacción, cancela lo que quede por leer. Dentro, cancelar la
    /// invalidaría: la siguiente operación espera a que termine.
    fn drop(&mut self) {
        if let Some(running) = self.running.take()
            && !self.in_transaction
        {
            self.session.abandoned = running.abandon();
        }
    }
}

fn column(column: &tokio_postgres::Column) -> Column {
    Column {
        name: column.name().into(),
        native_type: column.type_().name().into(),
        logical_type: values::logical_type(column.type_()),
        nullable: None,
        origin: None,
    }
}
