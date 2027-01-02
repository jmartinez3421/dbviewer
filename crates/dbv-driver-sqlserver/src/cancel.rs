use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use dbv_core::connector::{BoxFuture, CancelOutcome, Canceller, DbResult, ExecutionId};
use mssql_tds::core::CancelHandle;

/// Lo que comparten una sesión y sus canceladores. Cada ejecución tiene su propio aviso,
/// que viaja por la misma conexión: no puede alcanzar a la siguiente.
#[derive(Clone, Default)]
pub(crate) struct Control(Arc<Mutex<Current>>);

type Current = Option<(ExecutionId, Arc<CancelHandle>)>;

impl Control {
    fn current(&self) -> MutexGuard<'_, Current> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn begin(&self, execution: ExecutionId, handle: &Arc<CancelHandle>) {
        *self.current() = Some((execution, handle.clone()));
    }

    /// Deja de admitir cancelaciones.
    pub(crate) fn end(&self) {
        *self.current() = None;
    }
}

impl Canceller for Control {
    fn cancel(&self, execution: ExecutionId) -> BoxFuture<'_, DbResult<CancelOutcome>> {
        let outcome = match &*self.current() {
            Some((current, handle)) if *current == execution => {
                handle.cancel();
                CancelOutcome::Accepted
            }
            _ => CancelOutcome::AlreadyFinished,
        };
        Box::pin(async move { Ok(outcome) })
    }
}
