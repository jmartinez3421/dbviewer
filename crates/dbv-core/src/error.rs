//! Errores de base de datos como valores.

use std::fmt;

use crate::connector::{SessionState, Stage};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbError {
    pub kind: ErrorKind,
    /// Mensaje del motor, o del conector si el motor no dio ninguno.
    pub message: String,
    /// Código propio del motor, como un SQLSTATE.
    pub native_code: Option<String>,
    /// Posición en bytes dentro del texto de la petición.
    pub position: Option<usize>,
    /// Estado en que queda la sesión.
    pub session: SessionState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// No se pudo abrir la conexión; indica la etapa que falló.
    Connect(Stage),
    Syntax,
    Permission,
    Constraint,
    /// Interbloqueo o conflicto de serialización.
    Conflict,
    Cancelled,
    ConnectionLost,
    /// La conexión se perdió al confirmar: no se sabe si los cambios se guardaron.
    OutcomeUnknown,
    /// El motor no admite lo que se pidió.
    Unsupported,
    /// Otro error comunicado por el motor.
    Server,
    /// El conector incumplió el contrato o recibió algo inesperado.
    Internal,
}

impl DbError {
    pub fn new(kind: ErrorKind, message: impl Into<String>, session: SessionState) -> Self {
        Self {
            kind,
            message: message.into(),
            native_code: None,
            position: None,
            session,
        }
    }

    pub fn connection_lost() -> Self {
        Self::new(
            ErrorKind::ConnectionLost,
            "Se perdió la conexión con el servidor.",
            SessionState::Lost,
        )
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.native_code {
            Some(code) => write!(f, "{} ({code})", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for DbError {}
