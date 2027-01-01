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
use mysql_async::prelude::Queryable;
use tokio::time::timeout;

use crate::connect::Access;

const LIMIT: Duration = Duration::from_secs(10);

/// Lo que comparten una sesión y sus canceladores.
///
/// MySQL cancela desde otra conexión «lo que esté haciendo» esta. Ninguna operación
/// empieza mientras haya una cancelación en camino: podría alcanzarla a ella.
pub(crate) struct Control {
    connection: u32,
    access: Access,
    /// Ocupado mientras hay una cancelación en camino.
    sending: tokio::sync::Mutex<()>,
    current: Mutex<Option<ExecutionId>>,
    sent: AtomicBool,
}

impl Control {
    pub(crate) fn new(connection: u32, access: Access) -> Arc<Self> {
        Arc::new(Self {
            connection,
            access,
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

    /// Deja de admitir cancelaciones y espera a la que esté en camino. Indica si se
    /// envió alguna durante la ejecución.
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
            let _sending = control.sending.lock().await;
            if *control.current() != Some(execution) {
                return Ok(CancelOutcome::AlreadyFinished);
            }
            control.sent.store(true, Ordering::Release);
            let expired = |_| failed("el servidor no responde");
            timeout(LIMIT, control.kill()).await.map_err(expired)??;
            Ok(CancelOutcome::Accepted)
        });
        sent.await
            .unwrap_or_else(|error| Err(failed(&error.to_string())))
    }

    async fn kill(&self) -> DbResult<()> {
        let connected = self.access.connect(None).await;
        let mut other = connected.map_err(|(_, error)| failed(&error.message))?;
        let killed = other
            .query_drop(format!("KILL QUERY {}", self.connection))
            .await;
        killed.map_err(|error| failed(&error.to_string()))?;
        let _ = other.disconnect().await;
        Ok(())
    }
}

fn failed(reason: &str) -> DbError {
    DbError::new(
        ErrorKind::Internal,
        format!("No se pudo enviar la cancelación: {reason}"),
        SessionState::Ready,
    )
}

pub(crate) struct MyCanceller(pub(crate) Arc<Control>);

impl Canceller for MyCanceller {
    fn cancel(&self, execution: ExecutionId) -> BoxFuture<'_, DbResult<CancelOutcome>> {
        Box::pin(self.0.cancel(execution))
    }
}
