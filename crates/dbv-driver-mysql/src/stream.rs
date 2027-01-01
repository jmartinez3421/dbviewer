use std::{future::poll_fn, marker::PhantomData, pin::pin, sync::Arc, task::Poll};

use dbv_core::{
    connector::{BoxFuture, DbResult, Demand, Request, ResultStream, StreamEvent},
    error::DbError,
    page::Pager,
    value::{Column, Value},
};
use mysql_async::{Conn, Error, Row, prelude::Queryable};
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{Instant, timeout_at},
};

use crate::{cancel::Control, session::State, values};

/// Avisos del servidor que se muestran por sentencia.
const WARNINGS: usize = 20;

/// Ejecuta la sentencia en una tarea que al terminar devuelve la conexión.
pub(crate) fn start<'a>(
    mut conn: Conn,
    request: Request,
    state: State,
    control: Arc<Control>,
) -> (MyStream<'a>, JoinHandle<Conn>) {
    let (demands, requested) = mpsc::channel(1);
    let (sender, events) = mpsc::channel(1);
    let stream = MyStream {
        demands,
        events,
        waiting: false,
        state: state.clone(),
        last: false,
        session: PhantomData,
    };
    let Request { execution, text } = request;
    control.begin(execution);
    let task = tokio::spawn(async move {
        let started = Instant::now();
        let abandoned = {
            let sender = sender.clone();
            let control = control.clone();
            async move {
                sender.closed().await;
                let _ = control.cancel(execution).await;
                std::future::pending().await
            }
        };
        let mut outlet = Outlet {
            requested,
            demand: None,
            sender,
        };
        let result = tokio::select! {
            result = read(&mut conn, &text, &mut outlet) => result,
            never = abandoned => never,
        };
        let cancelled = control.end().await;
        let result = state.settle(&mut conn, result, &text, cancelled).await;
        let duration = started.elapsed();
        let last = result.map(|affected| StreamEvent::Done { affected, duration });
        outlet.send(last).await;
        conn
    });
    (stream, task)
}

/// Entrega un evento por cada petición. Las páginas se forman aquí, en la tarea que
/// lee, para que las filas no cambien de hilo una a una.
struct Outlet {
    requested: mpsc::Receiver<Demand>,
    demand: Option<Demand>,
    sender: mpsc::Sender<DbResult<StreamEvent>>,
}

impl Outlet {
    /// Espera a que alguien pida algo. `None` si ya nadie escucha.
    async fn demand(&mut self) -> Option<Demand> {
        if self.demand.is_none() {
            self.demand = self.requested.recv().await;
        }
        self.demand
    }

    async fn send(&mut self, event: DbResult<StreamEvent>) {
        if self.demand().await.is_some() {
            self.demand = None;
            let _ = self.sender.send(event).await;
        }
    }

    async fn emit(&mut self, event: StreamEvent) {
        self.send(Ok(event)).await;
    }
}

/// Lee todos los resultados. Si nadie los recibe, los descarta hasta el final: es la
/// forma de dejar la conexión lista para otra sentencia.
async fn read(conn: &mut Conn, text: &str, outlet: &mut Outlet) -> Result<Option<u64>, Error> {
    let mut result = conn.query_iter(text).await?;
    let mut has_sets = false;
    while let Some(columns) = result.columns() {
        if columns.is_empty() {
            // Una sentencia sin resultados: solo hay que pasar a la siguiente.
            result.next().await?;
            continue;
        }
        has_sets = true;
        let columns: Arc<[Column]> = columns.iter().map(values::column).collect();
        let mut pager = Pager::new(columns.len());
        outlet
            .emit(StreamEvent::SetStart {
                columns: columns.clone(),
            })
            .await;
        loop {
            let demand = outlet.demand().await;
            // No se puede abandonar una lectura empezada: si la fila se retrasa, se
            // entregan las anteriores y se sigue esperando la misma.
            let mut next = pin!(result.next());
            let ready = poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx))).await;
            let row = match (ready, pager.due()) {
                (Poll::Ready(row), _) => row,
                (Poll::Pending, None) => next.await,
                (Poll::Pending, Some(due)) => {
                    match timeout_at(Instant::from_std(due), next.as_mut()).await {
                        Ok(row) => row,
                        Err(_) => {
                            if let Some(page) = pager.flush() {
                                outlet.emit(StreamEvent::Page(page)).await;
                            }
                            next.await
                        }
                    }
                }
            };
            // Las filas anteriores al final, o a un error, también se entregan.
            let Ok(Some(row)) = row else {
                if let Some(page) = pager.flush() {
                    outlet.emit(StreamEvent::Page(page)).await;
                }
                row?;
                break;
            };
            if let Some(demand) = demand {
                for page in pager.push(cells(&columns, row), demand) {
                    outlet.emit(StreamEvent::Page(page)).await;
                }
            }
        }
        let rows = pager.rows();
        outlet.emit(StreamEvent::SetEnd { rows }).await;
    }
    let affected = (!has_sets).then(|| result.affected_rows());
    let warnings = result.warnings();
    drop(result);
    if warnings > 0 {
        let query = format!("SHOW WARNINGS LIMIT {WARNINGS}");
        let warnings: Vec<(String, u32, String)> = conn.query(query).await?;
        for (_, _, message) in warnings {
            outlet.emit(StreamEvent::Notice(message)).await;
        }
    }
    Ok(affected)
}

fn cells(columns: &[Column], row: Row) -> Vec<Value> {
    let cells = columns.iter().zip(row.unwrap());
    cells
        .map(|(column, value)| values::parse(column, value))
        .collect()
}

pub(crate) struct MyStream<'a> {
    demands: mpsc::Sender<Demand>,
    events: mpsc::Receiver<DbResult<StreamEvent>>,
    /// Hay una petición sin respuesta: abandonar `next` no la anula.
    waiting: bool,
    state: State,
    /// Ya se entregó el último evento de la tarea.
    last: bool,
    /// Impide usar la sesión mientras exista el flujo.
    session: PhantomData<&'a mut ()>,
}

impl ResultStream for MyStream<'_> {
    fn next(&mut self, demand: Demand) -> BoxFuture<'_, DbResult<StreamEvent>> {
        Box::pin(async move {
            if self.last {
                return Ok(StreamEvent::Finished(self.state.get()));
            }
            if !self.waiting {
                // Cabe siempre: la petición anterior ya tuvo respuesta.
                let _ = self.demands.try_send(demand);
                self.waiting = true;
            }
            let event = self.events.recv().await;
            self.waiting = false;
            let event = event.unwrap_or_else(|| Err(DbError::connection_lost()));
            self.last = matches!(event, Err(_) | Ok(StreamEvent::Done { .. }));
            event
        })
    }
}
