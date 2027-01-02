//! Resultados por demanda.
//!
//! Lo que los produce es un solo futuro que se guarda entre llamadas y solo avanza dentro de
//! [`ResultStream::next`]. Así, abandonar una lectura no pierde nada, y quien produce se
//! escribe seguido, sin estados.

use std::{
    future::poll_fn,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::Poll,
    time::Instant,
};

use dbv_core::{
    connector::{BoxFuture, DbResult, Demand, ResultStream, SessionState, StreamEvent},
    page::PageBuilder,
    value::{Column, Value},
};

#[derive(Default)]
struct Slot {
    demand: Demand,
    event: Option<StreamEvent>,
}

type Shared = Arc<Mutex<Slot>>;

fn lock(slot: &Shared) -> MutexGuard<'_, Slot> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

type Producer<'a> = Pin<Box<dyn Future<Output = DbResult<SessionState>> + Send + 'a>>;

pub(crate) struct RedisStream<'a> {
    slot: Shared,
    producer: Option<Producer<'a>>,
    /// Cómo quedó la sesión al terminar.
    state: SessionState,
}

impl<'a> RedisStream<'a> {
    pub(crate) fn new<F>(producer: impl FnOnce(Out) -> F) -> Self
    where
        F: Future<Output = DbResult<SessionState>> + Send + 'a,
    {
        let slot = Shared::default();
        let out = Out {
            slot: slot.clone(),
            start: Instant::now(),
            page: PageBuilder::new(0, 0),
            columns: 0,
            sent: 0,
        };
        Self {
            slot,
            producer: Some(Box::pin(producer(out))),
            state: SessionState::Lost,
        }
    }
}

impl ResultStream for RedisStream<'_> {
    fn next(&mut self, demand: Demand) -> BoxFuture<'_, DbResult<StreamEvent>> {
        lock(&self.slot).demand = demand;
        Box::pin(poll_fn(move |context| {
            let Some(producer) = &mut self.producer else {
                return Poll::Ready(Ok(StreamEvent::Finished(self.state)));
            };
            let result = producer.as_mut().poll(context);
            if let Some(event) = lock(&self.slot).event.take() {
                return Poll::Ready(Ok(event));
            }
            let Poll::Ready(result) = result else {
                return Poll::Pending;
            };
            self.producer = None;
            self.state = match &result {
                Ok(state) => *state,
                Err(error) => error.session,
            };
            Poll::Ready(result.map(StreamEvent::Finished))
        }))
    }
}

/// Por donde salen los resultados. Cada envío espera a que se lea.
pub(crate) struct Out {
    slot: Shared,
    start: Instant,
    page: PageBuilder,
    columns: usize,
    sent: u64,
}

impl Out {
    async fn emit(&mut self, event: StreamEvent) {
        lock(&self.slot).event = Some(event);
        // Al leerlo se vuelve a preguntar: no hace falta avisar a nadie.
        poll_fn(|_| match lock(&self.slot).event {
            Some(_) => Poll::Pending,
            None => Poll::Ready(()),
        })
        .await;
    }

    pub(crate) async fn notice(&mut self, text: impl Into<String>) {
        self.emit(StreamEvent::Notice(text.into())).await;
    }

    pub(crate) async fn open(&mut self, columns: Vec<Column>) {
        (self.columns, self.sent) = (columns.len(), 0);
        self.page = PageBuilder::new(0, self.columns);
        let columns = columns.into();
        self.emit(StreamEvent::SetStart { columns }).await;
    }

    pub(crate) async fn row(&mut self, row: Vec<Value>) {
        self.page.push_row(row);
        let demand = lock(&self.slot).demand;
        if self.page.rows() >= demand.max_rows || self.page.byte_size() >= demand.max_bytes {
            self.flush().await;
        }
    }

    /// Entrega las filas que haya, aunque sean menos de las pedidas.
    pub(crate) async fn flush(&mut self) {
        if self.page.is_empty() {
            return;
        }
        self.sent += self.page.rows() as u64;
        let next = PageBuilder::new(self.sent, self.columns);
        let page = std::mem::replace(&mut self.page, next).finish();
        self.emit(StreamEvent::Page(page)).await;
    }

    pub(crate) async fn close(&mut self) {
        self.flush().await;
        self.emit(StreamEvent::SetEnd { rows: self.sent }).await;
    }

    pub(crate) async fn done(&mut self, affected: Option<u64>) {
        let duration = self.start.elapsed();
        self.emit(StreamEvent::Done { affected, duration }).await;
    }
}
