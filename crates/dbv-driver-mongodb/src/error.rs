use dbv_core::{
    connector::SessionState,
    error::{DbError, ErrorKind},
};
use mongodb::error::{Error, ErrorKind as Kind};

/// Traduce un error del cliente. El estado de la sesión lo decide quien llama, salvo que se
/// haya perdido.
pub(crate) fn translate(error: &Error) -> DbError {
    match &*error.kind {
        Kind::Command(command) => server(command.code, &command.message),
        Kind::Io(_)
        | Kind::ConnectionPoolCleared { .. }
        | Kind::ServerSelection { .. }
        | Kind::Shutdown => DbError::connection_lost(),
        Kind::IncompatibleServer { message, .. }
        | Kind::InvalidArgument { message, .. }
        | Kind::Transaction { message, .. } => ready(ErrorKind::Server, message),
        _ => ready(ErrorKind::Internal, &error.to_string()),
    }
}

/// Un error comunicado por el servidor.
pub(crate) fn server(code: i32, message: &str) -> DbError {
    let kind = match code {
        // BadValue, FailedToParse, TypeMismatch, CommandNotFound, InvalidPipelineOperator y
        // una etapa que no existe.
        2 | 9 | 14 | 59 | 168 | 40324 => ErrorKind::Syntax,
        // Unauthorized y AuthenticationFailed.
        13 | 18 => ErrorKind::Permission,
        // DocumentValidationFailure y DuplicateKey.
        121 | 11000 | 11001 => ErrorKind::Constraint,
        // WriteConflict y NoSuchTransaction.
        112 | 251 => ErrorKind::Conflict,
        // CursorKilled, Interrupted y ClientDisconnect.
        237 | 279 | 11601 => ErrorKind::Cancelled,
        _ => ErrorKind::Server,
    };
    DbError {
        native_code: Some(code.to_string()),
        ..ready(kind, message)
    }
}

pub(crate) fn code(error: &Error) -> Option<i32> {
    match &*error.kind {
        Kind::Command(command) => Some(command.code),
        _ => None,
    }
}

fn ready(kind: ErrorKind, message: &str) -> DbError {
    DbError::new(kind, message, SessionState::Ready)
}
