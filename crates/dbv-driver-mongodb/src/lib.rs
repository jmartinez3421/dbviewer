//! Conector de MongoDB.
//!
//! # Cómo se ejecuta una orden
//!
//! `dbv-mql` convierte el texto en lo que hay que pedir al servidor. Cada ejecución corre en
//! su propia tarea, que se queda con la sesión y la devuelve al terminar: así abandonar una
//! espera nunca deja una petición a medias. La tarea pide otra tanda de documentos solo si
//! alguien quiere más filas.
//!
//! # Columnas
//!
//! Los documentos de una colección pueden tener campos distintos. Las columnas son los campos
//! de la primera tanda; lo que aparezca después va en una última columna. Un `find()` siempre
//! la tiene, aunque esté vacía, porque en ella se escriben los campos que se quieran añadir.
//!
//! # Opciones de conexión
//!
//! | Opción | Valores |
//! | --- | --- |
//! | `tls` | `verify-full` (por defecto), `require` (cifra sin comprobar el certificado) o `disable` |
//! | `tls_ca` | Archivo PEM con las autoridades aceptadas; por defecto, las públicas habituales |
//! | `srv` | `true` si el servidor es un nombre de `mongodb+srv://` |
//! | `auth_source` | Base de datos donde está el usuario; por defecto, `admin` |
//! | `replica_set` | Nombre del conjunto de réplicas; con él se busca el servidor principal |

mod cancel;
mod connect;
mod edit;
mod error;
mod relay;
mod schema;
mod session;
mod stream;
pub mod uri;
mod values;

pub use connect::MongoConnector;
