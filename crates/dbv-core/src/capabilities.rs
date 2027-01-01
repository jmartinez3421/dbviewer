//! Lo que un motor admite. El núcleo pregunta por capacidades, nunca por el motor.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    /// `None` si el servidor no admite transacciones.
    pub transactions: Option<Transactions>,
    pub cancellation: Cancellation,
    /// Si el servidor hace cumplir el modo de solo lectura.
    pub server_read_only: bool,
    /// Niveles del árbol, de fuera hacia dentro, sin contar los objetos.
    pub hierarchy: Vec<Level>,
    /// Lenguaje del editor: `sql`, `mongodb`…
    pub query_language: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transactions {
    pub savepoints: bool,
    /// El DDL participa en la transacción en lugar de confirmarla.
    pub transactional_ddl: bool,
    /// Un error obliga a revertir antes de seguir.
    pub error_aborts: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cancellation {
    /// El servidor detiene la sentencia y la sesión sigue viva.
    OnServer,
    /// Solo se puede cancelar cerrando la conexión.
    ByClosing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Catalog,
    Schema,
}
