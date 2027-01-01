//! Conector de MySQL.
//!
//! # Cómo se ejecuta una sentencia
//!
//! El cliente de MySQL no tolera que se abandone una lectura a medias. Por eso cada
//! operación corre en su propia tarea, que se queda con la conexión y la devuelve al
//! terminar. La tarea forma una página por cada petición: si nadie pide, deja de leer
//! de la red.
//!
//! # Opciones de conexión
//!
//! | Opción | Valores |
//! | --- | --- |
//! | `tls` | `verify-full` (por defecto), `require` (cifra sin comprobar el certificado) o `disable` |
//! | `tls_ca` | Archivo PEM con las autoridades aceptadas; por defecto, las públicas habituales |

mod cancel;
mod connect;
mod edit;
mod error;
mod session;
mod stream;
mod values;

pub use connect::MySqlConnector;
