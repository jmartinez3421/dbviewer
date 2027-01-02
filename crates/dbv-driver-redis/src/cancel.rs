use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dbv_core::connector::{BoxFuture, CancelOutcome, Canceller, DbResult, ExecutionId};
use tokio::{
    sync::Notify,
    time::{sleep, timeout},
};

use crate::connect::Access;

const LIMIT: Duration = Duration::from_secs(10);

/// Veces que se insiste si la orden sigue en marcha, y cada cuánto.
const RETRIES: usize = 20;
const PAUSE: Duration = Duration::from_millis(200);

/// Lo que comparten una sesión y sus canceladores.
///
/// Redis solo sabe interrumpir una orden que espera, como `BLPOP`, y lo hace con «lo que
/// espere esa conexión». Por eso una ejecución no termina mientras haya una petición en
/// camino: podría alcanzar a la siguiente. Lo que se lee por partes se detiene desde aquí.
pub(crate) struct Control {
    access: Arc<Access>,
    /// Cómo llama el servidor a esta conexión.
    id: Option<i64>,
    sending: tokio::sync::Mutex<()>,
    current: Mutex<Option<ExecutionId>>,
    cancelled: AtomicBool,
    /// Avisa a quien espera mensajes, que no dependen del servidor para terminar.
    notify: Notify,
}

impl Control {
    pub(crate) fn new(access: Arc<Access>, id: Option<i64>) -> Arc<Self> {
        Arc::new(Self {
            access,
            id,
            sending: tokio::sync::Mutex::default(),
            current: Mutex::default(),
            cancelled: AtomicBool::new(false),
            notify: Notify::new(),
        })
    }

    fn current(&self) -> MutexGuard<'_, Option<ExecutionId>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn begin(&self, execution: ExecutionId) {
        *self.current() = Some(execution);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Espera a que se pida cancelar.
    pub(crate) async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }

    /// Deja de admitir cancelaciones y espera a la que esté en camino.
    pub(crate) async fn end(&self) {
        *self.current() = None;
        drop(self.sending.lock().await);
        self.cancelled.store(false, Ordering::Release);
    }

    async fn once(&self, execution: ExecutionId) -> CancelOutcome {
        let _sending = self.sending.lock().await;
        {
            // Sin soltarlo: si terminara entre una cosa y otra, se cancelaría la siguiente.
            let current = self.current();
            if *current != Some(execution) {
                return CancelOutcome::AlreadyFinished;
            }
            self.cancelled.store(true, Ordering::Release);
        }
        self.notify.notify_waiters();
        self.unblock().await;
        CancelOutcome::Accepted
    }

    /// Despierta a la conexión si espera algo. Si no se puede, quien espera cerrará.
    pub(crate) async fn unblock(&self) {
        let Some(id) = self.id.map(|id| id.to_string()) else {
            return;
        };
        let asking = async {
            let mut link = self.access.dial().await.ok()?;
            link.send(&["CLIENT", "UNBLOCK", &id, "ERROR"]);
            link.reply().await.ok()
        };
        let _ = timeout(LIMIT, asking).await;
    }
}

pub(crate) struct RedisCanceller(pub(crate) Arc<Control>);

impl Canceller for RedisCanceller {
    /// Se completa aunque abandonen la espera.
    fn cancel(&self, execution: ExecutionId) -> BoxFuture<'_, DbResult<CancelOutcome>> {
        let control = self.0.clone();
        let sent = tokio::spawn(async move {
            let outcome = control.once(execution).await;
            if outcome == CancelOutcome::Accepted {
                // La orden quizá no había llegado aún al servidor.
                tokio::spawn(async move {
                    for _ in 0..RETRIES {
                        sleep(PAUSE).await;
                        if control.once(execution).await != CancelOutcome::Accepted {
                            break;
                        }
                    }
                });
            }
            outcome
        });
        Box::pin(async { Ok(sent.await.unwrap_or(CancelOutcome::AlreadyFinished)) })
    }
}
