//! Contratos que implementa cada motor.
//!
//! # Cancelar y esperar
//!
//! - Los plazos los pone quien llama, con un temporizador alrededor del futuro.
//! - Una ejecución se cancela con [`Canceller`], que funciona mientras la sesión
//!   está ocupada. El flujo termina entonces con [`ErrorKind::Cancelled`] o, si
//!   la cancelación llegó tarde, con su final normal.
//! - Abandonar el futuro de [`ResultStream::next`] no pierde filas: la siguiente
//!   llamada continúa donde se quedó.
//! - Abandonar cualquier otro futuro de [`Session`] obliga al conector a dejar la
//!   sesión utilizable o en [`SessionState::Lost`]; nunca en un estado falso.
//!
//! [`ErrorKind::Cancelled`]: crate::error::ErrorKind::Cancelled

use std::{collections::BTreeMap, fmt, path::PathBuf, pin::Pin, sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    capabilities::{Capabilities, Syntax},
    edit::{ChangeSql, Changer, Table},
    error::{DbError, ErrorKind},
    page::Page,
    value::{Column, LogicalType},
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type DbResult<T> = Result<T, DbError>;

/// Punto de entrada de un motor.
pub trait Connector: Send + Sync {
    /// Identificador estable, como `postgres`.
    fn id(&self) -> &'static str;

    /// Cómo se escriben sus scripts.
    fn syntax(&self) -> Syntax;

    /// Consulta que lee todas las filas de un objeto, dado por su ruta completa. Un almacén
    /// de claves también lee así las que hay en un contenedor.
    fn preview(&self, object: &[String], kind: ObjectKind) -> String;

    /// Cómo se escribe el SQL que cambia filas sueltas. `None` si el motor no lo admite.
    fn change_sql(&self) -> Option<&'static dyn ChangeSql> {
        None
    }

    /// Cómo se cambian filas o documentos sueltos. `None` si el motor no lo admite.
    fn changer(&self) -> Option<&'static dyn Changer> {
        self.change_sql().map(|sql| sql as &dyn Changer)
    }

    /// Donde se buscan los objetos que se escriben sin decir de qué esquema son.
    fn namespace(&self, target: &Target) -> Vec<String>;

    /// Base de datos a la que queda atada una sesión con ese destino: para ver otra hay que
    /// abrir una conexión nueva. `None` si desde una sesión se llega a todas.
    fn database(&self, _target: &Target) -> Option<String> {
        None
    }

    /// Contenedores con los objetos internos del motor. Al buscar por nombre no se leen si
    /// nadie los ha abierto.
    fn is_internal(&self, _container: &[String]) -> bool {
        false
    }

    /// Prueba la conexión y detalla cada etapa intentada, en orden.
    /// La primera que falla es la última del informe.
    fn test<'a>(
        &'a self,
        target: &'a Target,
        credentials: &'a Credentials,
    ) -> BoxFuture<'a, TestReport>;

    fn open<'a>(
        &'a self,
        target: &'a Target,
        credentials: &'a Credentials,
    ) -> BoxFuture<'a, DbResult<Box<dyn Session>>>;
}

/// Destino de una conexión. No contiene secretos.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub database: String,
    /// Servidor SSH por el que hay que pasar.
    pub tunnel: Option<Tunnel>,
    /// Opciones propias del motor.
    pub options: BTreeMap<String, String>,
}

impl Target {
    /// Opción para enseñar todas las bases de datos del servidor, y no solo la indicada.
    /// Solo cuenta si [`Connector::database`] dice que cada sesión está atada a una.
    pub const ALL_DATABASES: &'static str = "all_databases";

    pub fn shows_all_databases(&self) -> bool {
        let option = self.options.get(Self::ALL_DATABASES);
        option.is_some_and(|value| value == "true")
    }

    /// El mismo servidor, con otra base de datos.
    pub fn with_database(&self, name: &str) -> Self {
        Self {
            database: name.to_owned(),
            ..self.clone()
        }
    }
}

/// Servidor SSH intermedio. El destino se resuelve y se alcanza desde él.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunnel {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: TunnelAuth,
    /// Archivo con las claves de servidor aceptadas. Por defecto,
    /// `~/.ssh/known_hosts`.
    pub known_hosts: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TunnelAuth {
    /// Claves del agente SSH del sistema.
    Agent,
    Password,
    /// Archivo de clave privada, con o sin contraseña.
    Key(PathBuf),
}

/// Secretos de una conexión. Los que no hagan falta quedan vacíos.
#[derive(Debug, Clone, Default)]
pub struct Credentials {
    pub password: Secret,
    /// Contraseña del servidor SSH o de su clave privada.
    pub tunnel: Secret,
}

/// Secreto en memoria. No se puede mostrar ni registrar por accidente.
#[derive(Clone, Default)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Da acceso al valor. Úsalo solo al autenticar.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// Etapas de una conexión, en orden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    Tunnel,
    Network,
    Tls,
    Authentication,
    Database,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestReport {
    pub stages: Vec<(Stage, Result<(), DbError>)>,
}

impl TestReport {
    pub fn is_ok(&self) -> bool {
        !self.stages.is_empty() && self.stages.iter().all(|(_, result)| result.is_ok())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Ready,
    InTransaction,
    /// La transacción falló y hay que revertirla.
    FailedTransaction,
    /// La conexión ya no sirve. Solo queda cerrarla.
    Lost,
}

/// Una conexión física con un único propietario.
///
/// Las operaciones toman `&mut self` y el flujo mantiene ese préstamo, así que el
/// compilador impide ejecutar dos cosas a la vez en la misma sesión.
pub trait Session: Send {
    /// Lo que admite este servidor concreto, conocido tras conectar.
    fn capabilities(&self) -> &Capabilities;

    fn state(&self) -> SessionState;

    fn canceller(&self) -> Arc<dyn Canceller>;

    /// Ejecuta una sola sentencia. Los errores del motor pueden aparecer aquí o
    /// en el flujo.
    fn execute<'a>(
        &'a mut self,
        request: Request,
    ) -> BoxFuture<'a, DbResult<Box<dyn ResultStream + 'a>>>;

    /// Devuelve el estado resultante. Confirmar una transacción fallida es un error y
    /// la deja como estaba.
    fn transaction(&mut self, command: Transaction) -> BoxFuture<'_, DbResult<SessionState>>;

    fn ping(&mut self) -> BoxFuture<'_, DbResult<()>>;

    /// Bases de datos del servidor a las que se puede conectar el usuario, por nombre. Solo
    /// se pide si [`Connector::database`] dice que la sesión está atada a una.
    fn databases(&mut self) -> BoxFuture<'_, DbResult<Vec<String>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Objetos contenidos en `parent`, por páginas. Una ruta vacía es la raíz.
    fn list<'a>(
        &'a mut self,
        parent: &'a [String],
        cursor: Option<Cursor>,
    ) -> BoxFuture<'a, DbResult<Listing>>;

    /// Campos de un objeto. En motores sin esquema se infieren por muestreo.
    fn fields<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Field>>>;

    /// Claves e índices de un objeto. Un índice que solo sostiene una clave no se repite.
    fn keys<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Key>>>;

    /// Describe la tabla de la que salió una columna, para cambiar sus filas. También
    /// admite la ruta completa de la tabla, como en [`Session::list`]. Si no se
    /// pueden cambiar con seguridad, falla con [`ErrorKind::Unsupported`] y el motivo.
    ///
    /// [`ErrorKind::Unsupported`]: crate::error::ErrorKind::Unsupported
    fn table<'a>(&'a mut self, origin: &'a [String]) -> BoxFuture<'a, DbResult<Table>>;

    /// Texto que crea el objeto, o lo más parecido que ofrezca el motor.
    fn definition<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<String>>;

    /// Funciones y procedimientos guardados en un contenedor, por nombre.
    fn routines<'a>(&'a mut self, _parent: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Program>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Disparadores de un objeto, por nombre.
    fn triggers<'a>(&'a mut self, _object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Program>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Texto que crea un programa. Su ruta es la de donde se listó, más su nombre.
    fn source<'a>(
        &'a mut self,
        _kind: ProgramKind,
        _path: &'a [String],
    ) -> BoxFuture<'a, DbResult<String>> {
        let message = "Este motor no guarda funciones, procedimientos ni disparadores.";
        let error = DbError::new(ErrorKind::Unsupported, message, self.state());
        Box::pin(async { Err(error) })
    }

    /// Cierra de forma ordenada. Descartar la sesión también libera la conexión,
    /// pero sin despedirse del servidor.
    fn close(self: Box<Self>) -> BoxFuture<'static, ()>;
}

/// Detiene una ejecución por un canal independiente de la sesión.
pub trait Canceller: Send + Sync {
    /// Cancelar una ejecución que ya terminó nunca afecta a la siguiente.
    fn cancel(&self, execution: ExecutionId) -> BoxFuture<'_, DbResult<CancelOutcome>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    /// El servidor recibió la petición. La ejecución acaba cuando lo diga el flujo.
    Accepted,
    AlreadyFinished,
    /// El motor solo permite cancelar cerrando la conexión.
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExecutionId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub execution: ExecutionId,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transaction {
    Begin,
    Commit,
    Rollback,
    Savepoint(String),
    RollbackTo(String),
    /// Olvida el punto y conserva los cambios.
    Release(String),
}

/// Resultados leídos por demanda. Sin llamadas a `next` no se lee del servidor.
///
/// Orden de eventos: por cada conjunto, `SetStart`, cero o más `Page` y `SetEnd`;
/// después `Done` y `Finished`. Puede haber `Notice` en cualquier punto.
/// Tras un error o `Finished`, `next` devuelve siempre `Finished`.
/// Descartar el flujo antes del final deja la sesión lista para otra operación.
pub trait ResultStream: Send {
    fn next(&mut self, demand: Demand) -> BoxFuture<'_, DbResult<StreamEvent>>;
}

/// Tamaño máximo de la siguiente página. Una fila que supere `max_bytes` por sí
/// sola se entrega igualmente, en una página propia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Demand {
    pub max_rows: usize,
    pub max_bytes: usize,
}

impl Default for Demand {
    fn default() -> Self {
        Self {
            max_rows: 500,
            max_bytes: 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// Las columnas no cambian dentro de un conjunto. Los motores de documentos
    /// ponen una por cada campo de los primeros documentos; lo demás va en otra al final.
    SetStart {
        columns: Arc<[Column]>,
    },
    Page(Page),
    SetEnd {
        rows: u64,
    },
    Done {
        affected: Option<u64>,
        duration: Duration,
    },
    Notice(String),
    Finished(SessionState),
}

/// Posición opaca para pedir la siguiente página de un listado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub objects: Vec<Object>,
    pub next: Option<Cursor>,
    /// Algo que hay que saber del listado, como que no está entero.
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub name: String,
    pub kind: ObjectKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Catalog,
    Schema,
    Table,
    View,
    Collection,
    /// Una clave de un almacén de claves y valores.
    Key(ValueKind),
}

/// Lo que guarda una clave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueKind {
    Text,
    Hash,
    List,
    Set,
    SortedSet,
    Stream,
    Json,
    /// Una clase que el conector no conoce.
    Other,
}

impl ObjectKind {
    /// Contiene otros objetos. Los demás tienen campos y filas.
    pub fn is_container(self) -> bool {
        matches!(self, Self::Catalog | Self::Schema)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub native_type: String,
    pub logical_type: LogicalType,
    /// El campo se dedujo de una muestra: puede haber otros.
    pub inferred: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub name: String,
    pub kind: KeyKind,
    /// Columnas y detalles, como los escribe el motor.
    pub definition: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyKind {
    Primary,
    Unique,
    Foreign,
    Index,
}

/// Código guardado en el servidor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    /// No se repite entre los de su clase. Si el motor admite varios con el mismo nombre,
    /// incluye los parámetros que los distinguen.
    pub name: String,
    pub kind: ProgramKind,
    /// Parámetros, resultado o momento en que se ejecuta, como los escribe el motor.
    pub detail: String,
    /// Un disparador puede existir y no ejecutarse.
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProgramKind {
    Function,
    Procedure,
    Trigger,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_not_printed() {
        assert!(!format!("{:?}", Secret::new("hunter2")).contains("hunter2"));
    }

    #[test]
    fn an_empty_report_is_not_a_success() {
        assert!(!TestReport { stages: vec![] }.is_ok());
    }
}
