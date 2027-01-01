use std::{
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use dbv_core::{
    connector::{BoxFuture, CancelOutcome, Canceller, DbResult, ExecutionId, SessionState},
    error::{DbError, ErrorKind},
};
use tokio::{io::AsyncReadExt, task::JoinHandle, time::timeout};
use tokio_postgres::{CancelToken, NoTls};

use crate::connect::Endpoint;

const LIMIT: Duration = Duration::from_secs(10);

/// Lo que comparten una sesión y sus canceladores.
///
/// PostgreSQL cancela «lo que esté haciendo la conexión», no una sentencia
/// concreta. Por eso ninguna operación empieza mientras haya una cancelación en
/// camino: podría alcanzarla a ella.
pub(crate) struct Control {
    token: CancelToken,
    endpoint: Endpoint,
    /// Ocupado mientras hay una cancelación en camino.
    sending: tokio::sync::Mutex<()>,
    current: Mutex<Option<Current>>,
}

struct Current {
    execution: ExecutionId,
    cancelled: bool,
}

impl Control {
    pub(crate) fn new(token: CancelToken, endpoint: Endpoint) -> Arc<Self> {
        Arc::new(Self {
            token,
            endpoint,
            sending: tokio::sync::Mutex::default(),
            current: Mutex::default(),
        })
    }

    fn current(&self) -> MutexGuard<'_, Option<Current>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Espera a que no haya cancelaciones en camino.
    pub(crate) async fn quiet(&self) {
        drop(self.sending.lock().await);
    }

    pub(crate) fn begin(self: &Arc<Self>, execution: ExecutionId) -> Running {
        *self.current() = Some(Current {
            execution,
            cancelled: false,
        });
        Running(self.clone())
    }

    /// Cancela la ejecución si sigue en curso.
    async fn cancel(&self, execution: ExecutionId) -> DbResult<CancelOutcome> {
        let _sending = self.sending.lock().await;
        match &mut *self.current() {
            Some(current) if current.execution == execution => current.cancelled = true,
            _ => return Ok(CancelOutcome::AlreadyFinished),
        }
        self.send().await?;
        Ok(CancelOutcome::Accepted)
    }

    async fn send(&self) -> DbResult<()> {
        let request = async {
            let connected = self.endpoint.connect(&mut |_| {}).await;
            let mut stream = connected.map_err(|(_, error)| error)?;
            let sent = self.token.cancel_query_raw(&mut stream, NoTls).await;
            sent.map_err(|error| failed(&error.to_string()))?;
            // El servidor cierra después de dar la orden: solo entonces es seguro
            // empezar otra cosa.
            let _ = stream.read_to_end(&mut Vec::new()).await;
            Ok(())
        };
        let expired = |_| failed(&io::ErrorKind::TimedOut.to_string());
        timeout(LIMIT, request).await.map_err(expired)?
    }
}

fn failed(reason: &str) -> DbError {
    DbError::new(
        ErrorKind::Internal,
        format!("No se pudo enviar la cancelación: {reason}"),
        SessionState::Ready,
    )
}

/// Ejecución en curso. Deja de ser cancelable al descartarla.
pub(crate) struct Running(Arc<Control>);

impl Running {
    /// Si se pidió cancelar. Cubre el hueco entre preparar y ejecutar, en el que el
    /// servidor no tiene nada que detener.
    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.current().as_ref().is_some_and(|it| it.cancelled)
    }

    /// Detiene en segundo plano una ejecución que ya no interesa a nadie.
    pub(crate) fn abandon(self) -> Option<JoinHandle<()>> {
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        Some(runtime.spawn(async move {
            let _sending = self.0.sending.lock().await;
            // Si falla, la sesión espera a que la sentencia termine sola.
            let _ = self.0.send().await;
        }))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        *self.0.current() = None;
    }
}

pub(crate) struct PgCanceller(pub(crate) Arc<Control>);

impl Canceller for PgCanceller {
    fn cancel(&self, execution: ExecutionId) -> BoxFuture<'_, DbResult<CancelOutcome>> {
        let control = self.0.clone();
        Box::pin(async move {
            // En su propia tarea: si abandonan la espera, la petición se completa.
            let sent = tokio::spawn(async move { control.cancel(execution).await }).await;
            sent.unwrap_or_else(|error| Err(failed(&error.to_string())))
        })
    }
}
