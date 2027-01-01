use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dbv_core::{
    connector::{BoxFuture, CancelOutcome, Canceller, DbResult, ExecutionId, SessionState},
    error::{DbError, ErrorKind},
};
use mongodb::{
    Client,
    bson::{Document, doc},
};
use tokio::time::{sleep, timeout};

const LIMIT: Duration = Duration::from_secs(10);

/// Veces que se insiste si la orden sigue en marcha, y cada cuánto.
const RETRIES: usize = 5;
const PAUSE: Duration = Duration::from_millis(200);

/// Lo que comparten una sesión y sus canceladores.
///
/// MongoDB detiene «lo que esté haciendo la sesión». Por eso una ejecución no termina
/// mientras haya una cancelación en camino: podría alcanzar a la siguiente.
pub(crate) struct Control {
    client: Client,
    /// Cómo llama el servidor a esta sesión.
    session: Document,
    sending: tokio::sync::Mutex<()>,
    current: Mutex<Option<ExecutionId>>,
    sent: AtomicBool,
}

impl Control {
    pub(crate) fn new(client: Client, session: Document) -> Arc<Self> {
        Arc::new(Self {
            client,
            session,
            sending: tokio::sync::Mutex::default(),
            current: Mutex::default(),
            sent: AtomicBool::new(false),
        })
    }

    fn current(&self) -> MutexGuard<'_, Option<ExecutionId>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn begin(&self, execution: ExecutionId) {
        *self.current() = Some(execution);
    }

    /// Se ha pedido cancelar lo que está en marcha.
    pub(crate) fn is_cancelled(&self) -> bool {
        self.sent.load(Ordering::Acquire)
    }

    /// Deja de admitir cancelaciones y espera a la que esté en camino. Indica si se envió
    /// alguna durante la ejecución.
    pub(crate) async fn end(&self) -> bool {
        *self.current() = None;
        drop(self.sending.lock().await);
        self.sent.swap(false, Ordering::AcqRel)
    }

    /// Cancela la ejecución si sigue en curso. Se completa aunque abandonen la espera.
    pub(crate) async fn cancel(
        self: &Arc<Self>,
        execution: ExecutionId,
    ) -> DbResult<CancelOutcome> {
        let control = self.clone();
        let sent = tokio::spawn(async move {
            let outcome = control.once(execution).await;
            if outcome == Ok(CancelOutcome::Accepted) {
                // La orden quizá no había llegado aún al servidor.
                tokio::spawn(async move {
                    for _ in 0..RETRIES {
                        sleep(PAUSE).await;
                        if control.once(execution).await != Ok(CancelOutcome::Accepted) {
                            break;
                        }
                    }
                });
            }
            outcome
        });
        sent.await
            .unwrap_or_else(|error| Err(failed(&error.to_string())))
    }

    async fn once(&self, execution: ExecutionId) -> DbResult<CancelOutcome> {
        let _sending = self.sending.lock().await;
        if *self.current() != Some(execution) {
            return Ok(CancelOutcome::AlreadyFinished);
        }
        self.sent.store(true, Ordering::Release);
        let admin = self.client.database("admin");
        let kill = doc! { "killSessions": [self.session.clone()] };
        let killed = timeout(LIMIT, async { admin.run_command(kill).await }).await;
        let killed = killed.map_err(|_| failed("el servidor no responde"))?;
        killed.map_err(|error| failed(&error.to_string()))?;
        Ok(CancelOutcome::Accepted)
    }
}

fn failed(reason: &str) -> DbError {
    DbError::new(
        ErrorKind::Internal,
        format!("No se pudo enviar la cancelación: {reason}"),
        SessionState::Ready,
    )
}

pub(crate) struct MongoCanceller(pub(crate) Arc<Control>);

impl Canceller for MongoCanceller {
    fn cancel(&self, execution: ExecutionId) -> BoxFuture<'_, DbResult<CancelOutcome>> {
        Box::pin(self.0.cancel(execution))
    }
}
