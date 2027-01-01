use dbv_core::{
    connector::{SessionState, Stage},
    error::{DbError, ErrorKind},
};
use mysql_async::{DriverError, Error, IoError, ServerError};

/// Traduce un error con la sesión aún viva. `text` es la sentencia enviada.
pub(crate) fn translate(error: &Error, text: &str, session: SessionState) -> DbError {
    match error {
        Error::Server(server) => DbError {
            kind: classify(server),
            message: server.message.clone(),
            native_code: Some(server.code.to_string()),
            position: position(&server.message, text),
            session,
        },
        Error::Driver(DriverError::LocalInfile(_)) => DbError::new(
            ErrorKind::Unsupported,
            "Cargar archivos locales no se admite como consulta.",
            session,
        ),
        _ => DbError::new(ErrorKind::Internal, error.to_string(), session),
    }
}

/// Error al conectar, con la etapa que falló.
pub(crate) fn translate_startup(error: &Error) -> (Stage, DbError) {
    let stage = match error {
        Error::Io(IoError::Tls(_)) | Error::Driver(DriverError::NoClientSslFlagFromServer) => {
            Stage::Tls
        }
        Error::Io(IoError::Io(error))
            if error.get_ref().is_some_and(|e| e.is::<rustls::Error>()) =>
        {
            Stage::Tls
        }
        Error::Io(_) => Stage::Network,
        // Sin permiso sobre la base de datos, o no existe.
        Error::Server(server) if matches!(server.code, 1044 | 1049) => Stage::Database,
        Error::Server(server) if server.state.starts_with("28") => Stage::Authentication,
        Error::Server(_) => Stage::Database,
        _ => Stage::Authentication,
    };
    let mut translated = translate(error, "", SessionState::Lost);
    translated.kind = ErrorKind::Connect(stage);
    (stage, translated)
}

fn classify(error: &ServerError) -> ErrorKind {
    match error.code {
        1064 | 1149 => ErrorKind::Syntax,
        1044 | 1045 | 1142 | 1143 | 1227 | 1370 => ErrorKind::Permission,
        // Interbloqueo y espera agotada por un bloqueo.
        1205 | 1213 => ErrorKind::Conflict,
        // Cancelada o agotó `max_execution_time`.
        1317 | 3024 => ErrorKind::Cancelled,
        1235 => ErrorKind::Unsupported,
        1364 | 3819 => ErrorKind::Constraint,
        _ if error.state.starts_with("23") => ErrorKind::Constraint,
        _ => ErrorKind::Server,
    }
}

/// MySQL no da la posición, pero cita el texto a partir del error. Solo sirve si
/// aparece una única vez.
fn position(message: &str, text: &str) -> Option<usize> {
    let (_, quoted) = message.split_once(" near '")?;
    let (quoted, _) = quoted.rsplit_once("' at line ")?;
    let mut matches = text.match_indices(quoted).filter(|_| !quoted.is_empty());
    let (at, _) = matches.next()?;
    matches.next().is_none().then_some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_need_an_unambiguous_quote() {
        let message = |quoted| format!("You have an error near '{quoted}' at line 1");
        assert_eq!(position(&message("form t"), "select 1 form t"), Some(9));
        assert_eq!(position(&message("it's"), "select it's"), Some(7));
        assert_eq!(position(&message(")"), "f()) )"), None);
        assert_eq!(position(&message(""), "select"), None);
        assert_eq!(position("otro error", "select"), None);
    }
}
