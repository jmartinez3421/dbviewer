use dbv_core::{
    connector::{SessionState, Stage},
    error::{DbError, ErrorKind},
};
use mssql_tds::error::{Error, SqlErrorInfo};

/// Traduce un error con la sesión aún viva. `text` es el lote enviado.
pub(crate) fn translate(error: &Error, text: &str, session: SessionState) -> DbError {
    match error {
        Error::SqlServerError { diagnostics } => match main(&diagnostics.errors) {
            Some(info) => DbError {
                kind: classify(info),
                message: message(&diagnostics.errors),
                native_code: Some(info.number.to_string()),
                position: position(info, text),
                session,
            },
            None => DbError::new(ErrorKind::Server, error.to_string(), session),
        },
        Error::OperationCancelledError(_) => {
            DbError::new(ErrorKind::Cancelled, "Consulta cancelada.", session)
        }
        _ => DbError::new(ErrorKind::Internal, error.to_string(), session),
    }
}

/// La conexión ya no sirve después de uno de estos.
pub(crate) fn is_fatal(error: &Error) -> bool {
    !matches!(
        error,
        Error::SqlServerError { .. } | Error::OperationCancelledError(_) | Error::UsageError(_)
    )
}

/// El primero suele ser la causa y los demás, sus consecuencias.
fn main(errors: &[SqlErrorInfo]) -> Option<&SqlErrorInfo> {
    errors.first()
}

fn message(errors: &[SqlErrorInfo]) -> String {
    let messages: Vec<_> = errors.iter().map(|info| info.message.as_str()).collect();
    messages.join("\n")
}

/// Error al conectar, con la etapa que falló.
pub(crate) fn translate_startup(error: &Error) -> (Stage, DbError) {
    let stage = match error {
        Error::SqlServerError { diagnostics } => {
            let has = |number| diagnostics.errors.iter().any(|info| info.number == number);
            // La base de datos no existe o no se puede entrar. También dice que falló la
            // identificación, aunque la contraseña valga.
            match has(4060) || has(4063) || has(4064) || has(911) || has(916) {
                true => Stage::Database,
                false => Stage::Authentication,
            }
        }
        Error::TlsError(_)
        | Error::TlsHandshakeError { .. }
        | Error::CertificateNotFound { .. }
        | Error::InvalidCertificateFormat { .. }
        | Error::CertificateExpired
        | Error::CertificateMismatch
        | Error::CertificateFileIoError { .. }
        | Error::NoServerCertificate => Stage::Tls,
        _ => Stage::Network,
    };
    let mut translated = translate(error, "", SessionState::Lost);
    translated.kind = ErrorKind::Connect(stage);
    (stage, translated)
}

fn classify(info: &SqlErrorInfo) -> ErrorKind {
    match info.number {
        // Instrucción no válida, `select` sin cerrar, opciones mal escritas…
        102..=105 | 111 | 125 | 137 | 156 | 170 | 178 | 319 | 1018 | 10734 => ErrorKind::Syntax,
        229 | 230 | 262 | 297 | 300 | 15151 | 15247 | 21050 => ErrorKind::Permission,
        // Interbloqueo, espera agotada por un bloqueo y cambios a la vez.
        1205 | 1222 | 3960 | 41302 | 41305 | 41325 => ErrorKind::Conflict,
        515 | 547 | 2601 | 2627 | 3728 => ErrorKind::Constraint,
        _ if info.class == 15 => ErrorKind::Syntax,
        _ if info.class == 14 => ErrorKind::Permission,
        _ => ErrorKind::Server,
    }
}

/// SQL Server da la línea y a veces cita la palabra que falla.
fn position(info: &SqlErrorInfo, text: &str) -> Option<usize> {
    // La línea es la de un procedimiento, no la de este lote.
    if info.proc_name.as_ref().is_some_and(|name| !name.is_empty()) {
        return None;
    }
    let line = usize::try_from(info.line_number?).ok()?.checked_sub(1)?;
    let start = match line {
        0 => 0,
        line => text.match_indices('\n').nth(line - 1)?.0 + 1,
    };
    let quoted = info.message.split('\'').nth(1).unwrap_or_default();
    // El mensaje junta el esquema y el nombre, que pueden ir entre corchetes.
    let quoted = quoted.rsplit('.').next().unwrap_or_default();
    let found = match quoted.is_empty() {
        true => None,
        false => find_word(&text[start..], quoted).map(|at| start + at),
    };
    found.or_else(|| {
        // En la primera línea no aporta nada.
        let blank = text[start..].find(|c: char| !c.is_whitespace())?;
        (line > 0).then_some(start + blank)
    })
}

fn find_word(text: &str, word: &str) -> Option<usize> {
    let joins = |c: char| c.is_alphanumeric() || c == '_';
    let (first, last) = (word.chars().next()?, word.chars().next_back()?);
    let mut all = text.match_indices(word).map(|(at, _)| at);
    all.find(|at| {
        let before = text[..*at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        !(joins(first) && before.is_some_and(joins) || joins(last) && after.is_some_and(joins))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(message: &str, line: i32, text: &str) -> Option<usize> {
        let info = SqlErrorInfo {
            message: message.into(),
            line_number: Some(line),
            ..SqlErrorInfo::default()
        };
        position(&info, text)
    }

    #[test]
    fn positions_come_from_the_line_and_the_quoted_word() {
        let text = "select xa, a\nfrom t\nwhere b = 1";
        assert_eq!(at("Invalid column name 'a'.", 1, text), Some(11));
        assert_eq!(at("Incorrect syntax near 'b'.", 3, text), Some(26));
        assert_eq!(at("Invalid object name 'dbo.t'.", 1, text), Some(18));
        assert_eq!(at("Divide by zero error encountered.", 2, text), Some(13));
        assert_eq!(at("Divide by zero error encountered.", 1, text), None);
        assert_eq!(at("Otro", 9, text), None);
    }
}
