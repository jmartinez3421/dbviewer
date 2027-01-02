use std::io;

use dbv_core::{
    connector::SessionState,
    error::{DbError, ErrorKind},
};

/// La conexión ya no sirve.
pub(crate) fn lost(error: &io::Error) -> DbError {
    match error.kind() {
        io::ErrorKind::InvalidData => DbError::new(
            ErrorKind::ConnectionLost,
            error.to_string(),
            SessionState::Lost,
        ),
        _ => DbError::connection_lost(),
    }
}

/// Un error comunicado por el servidor. Empieza por una palabra que dice de qué clase es.
pub(crate) fn server(message: &str, session: SessionState) -> DbError {
    let (code, rest) = message.split_once(' ').unwrap_or((message, ""));
    let has = |words: &[&str]| words.iter().any(|word| rest.contains(word));
    let kind = match code {
        "ERR"
            if has(&[
                "unknown command",
                "wrong number of arg",
                "syntax error",
                "nknown sub",
            ]) =>
        {
            ErrorKind::Syntax
        }
        "NOPERM" | "NOAUTH" | "WRONGPASS" => ErrorKind::Permission,
        "UNBLOCKED" => ErrorKind::Cancelled,
        "EXECABORT" => ErrorKind::Conflict,
        "MOVED" | "ASK" | "CROSSSLOT" => ErrorKind::Unsupported,
        _ => ErrorKind::Server,
    };
    let is_code = code.len() > 1 && code.chars().all(|c| c.is_ascii_uppercase());
    let text = match code {
        "MOVED" | "ASK" => {
            "Esa clave está en otro nodo del clúster, y de momento solo se trabaja con el de la \
             conexión."
        }
        _ if is_code && !rest.is_empty() => rest,
        _ => message,
    };
    DbError {
        native_code: is_code.then(|| code.to_owned()),
        ..DbError::new(kind, text, session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_word_says_what_it_is() {
        let of = |message| server(message, SessionState::Ready);
        let unknown = of("ERR unknown command 'X', with args beginning with: ");
        assert_eq!(unknown.kind, ErrorKind::Syntax);
        assert_eq!(unknown.native_code.as_deref(), Some("ERR"));
        assert!(unknown.message.starts_with("unknown"));
        assert_eq!(of("NOPERM no").kind, ErrorKind::Permission);
        assert_eq!(of("MOVED 1 h:1").kind, ErrorKind::Unsupported);
        assert_eq!(of("algo propio").message, "algo propio");
    }
}
