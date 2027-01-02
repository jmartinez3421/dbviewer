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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    Sql,
    /// El de su consola. Las demás reglas de [`Syntax`] no le afectan.
    MongoDb,
    /// El de su consola, con una orden en cada línea.
    Redis,
}

/// Reglas para leer un script, separar sus sentencias y saber qué harían.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Syntax {
    pub language: Language,
    /// `$$ … $$`, y textos `e'…'` con escapes.
    pub dollar_quotes: bool,
    /// Los comentarios `/* … */` pueden contener otros.
    pub nested_comments: bool,
    /// `#` empieza un comentario, `--` necesita un espacio detrás y `/*! … */` se ejecuta.
    pub hash_comments: bool,
    /// Nombres entre acentos graves.
    pub backticks: bool,
    /// Nombres entre corchetes, `@variables`, tablas `#temporales` y lotes separados por `go`,
    /// como en SQL Server. El punto y coma es opcional.
    pub brackets: bool,
    /// La barra inversa escapa dentro de cualquier texto.
    pub backslash_escapes: bool,
    /// Los cuerpos `begin … end` se escriben sin comillas.
    pub compound_bodies: bool,
    /// La orden `delimiter` cambia el separador.
    pub delimiter_command: bool,
    /// Cambiar la estructura confirma la transacción abierta.
    pub ddl_commits: bool,
    /// Lo que se antepone a una sentencia para ver su plan sin ejecutarla. Vacío si no se
    /// puede.
    pub explain: &'static str,
}

impl Syntax {
    pub const POSTGRES: Self = Self {
        language: Language::Sql,
        dollar_quotes: true,
        nested_comments: true,
        hash_comments: false,
        backticks: false,
        brackets: false,
        backslash_escapes: false,
        compound_bodies: false,
        delimiter_command: false,
        ddl_commits: false,
        explain: "explain ",
    };

    pub const MONGODB: Self = Self {
        language: Language::MongoDb,
        dollar_quotes: false,
        nested_comments: false,
        hash_comments: false,
        backticks: false,
        brackets: false,
        backslash_escapes: false,
        compound_bodies: false,
        delimiter_command: false,
        ddl_commits: false,
        explain: "explain ",
    };

    pub const REDIS: Self = Self {
        language: Language::Redis,
        explain: "",
        ..Self::MONGODB
    };

    pub const MYSQL: Self = Self {
        language: Language::Sql,
        dollar_quotes: false,
        nested_comments: false,
        hash_comments: true,
        backticks: true,
        brackets: false,
        backslash_escapes: true,
        compound_bodies: true,
        delimiter_command: true,
        ddl_commits: true,
        explain: "explain format=tree ",
    };

    pub const SQLSERVER: Self = Self {
        language: Language::Sql,
        dollar_quotes: false,
        nested_comments: true,
        hash_comments: false,
        backticks: false,
        brackets: true,
        backslash_escapes: false,
        compound_bodies: true,
        delimiter_command: false,
        ddl_commits: false,
        // No es de SQL Server: el conector la traduce a su orden para ver planes.
        explain: "explain ",
    };
}
