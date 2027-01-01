use dbv_core::{
    connector::{SessionState, Stage},
    error::{DbError, ErrorKind},
};
use tokio_postgres::error::{ErrorPosition, Severity};

/// Traduce un error del servidor o del cliente. `text` es la sentencia enviada.
pub(crate) fn translate(
    error: &tokio_postgres::Error,
    text: &str,
    session: SessionState,
) -> DbError {
    let Some(server) = error.as_db_error() else {
        return if error.is_closed() || is_io(error) {
            DbError::connection_lost()
        } else {
            DbError::new(ErrorKind::Internal, describe(error), session)
        };
    };
    let code = server.code().code();
    let fatal = matches!(
        server.parsed_severity(),
        Some(Severity::Fatal | Severity::Panic)
    );
    let (kind, session) = if fatal {
        (ErrorKind::ConnectionLost, SessionState::Lost)
    } else {
        (classify(code), session)
    };
    let mut message = server.message().to_owned();
    for extra in [server.detail(), server.hint()].into_iter().flatten() {
        message.push('\n');
        message.push_str(extra);
    }
    DbError {
        kind,
        message,
        native_code: Some(code.to_owned()),
        position: match server.position() {
            Some(ErrorPosition::Original(at)) => byte_position(text, *at),
            _ => None,
        },
        session,
    }
}

/// Error al iniciar la sesión, con la red y el cifrado ya establecidos.
pub(crate) fn translate_startup(error: &tokio_postgres::Error) -> (Stage, DbError) {
    let code = error.code().map(|code| code.code());
    let stage = match code {
        Some(code) if !code.starts_with("28") => Stage::Database,
        None if error.is_closed() || is_io(error) => Stage::Network,
        _ => Stage::Authentication,
    };
    let message = match error.as_db_error() {
        Some(server) => server.message().to_owned(),
        None => describe(error),
    };
    let mut translated = DbError::new(ErrorKind::Connect(stage), message, SessionState::Lost);
    translated.native_code = code.map(str::to_owned);
    (stage, translated)
}

fn classify(code: &str) -> ErrorKind {
    match code {
        "42601" => ErrorKind::Syntax,
        "42501" => ErrorKind::Permission,
        "40001" | "40P01" => ErrorKind::Conflict,
        "57014" => ErrorKind::Cancelled,
        _ => match &code[..code.len().min(2)] {
            "08" => ErrorKind::ConnectionLost,
            "0A" => ErrorKind::Unsupported,
            "23" => ErrorKind::Constraint,
            "28" => ErrorKind::Permission,
            _ => ErrorKind::Server,
        },
    }
}

/// El servidor cuenta caracteres desde 1.
fn byte_position(text: &str, position: u32) -> Option<usize> {
    let index = (position as usize).checked_sub(1)?;
    let ends = std::iter::once(text.len());
    text.char_indices().map(|(at, _)| at).chain(ends).nth(index)
}

fn is_io(error: &tokio_postgres::Error) -> bool {
    let source = std::error::Error::source(error);
    source.is_some_and(|source| source.is::<std::io::Error>())
}

fn describe(error: &tokio_postgres::Error) -> String {
    match std::error::Error::source(error) {
        Some(source) => format!("{error}: {source}"),
        None => error.to_string(),
    }
}
