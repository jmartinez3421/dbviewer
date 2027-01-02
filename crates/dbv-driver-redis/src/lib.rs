//! Conector de Redis.
//!
//! # Cómo se ejecuta una orden
//!
//! Lo que se escribe se envía tal cual, salvo cuatro cosas: `KEYS` recorre las claves poco a
//! poco con `SCAN`, para no parar el servidor; una orden con condiciones (`IF … THEN …`) se
//! hace con `WATCH`, `MULTI` y `EXEC`; `SUBSCRIBE` y `MONITOR` leen hasta que se cancelan; y
//! se rechaza lo que cambiaría el protocolo o la base de datos de la sesión.
//!
//! Las respuestas largas se leen elemento a elemento, a medida que se piden filas.
//!
//! # Bases de datos
//!
//! Van por número. Cada sesión está atada a la suya, que aquí se llama `db0`, `db1`…
//!
//! # Opciones de conexión
//!
//! | Opción | Valores |
//! | --- | --- |
//! | `tls` | `verify-full` (por defecto), `require` (cifra sin comprobar el certificado) o `disable` |
//! | `tls_ca` | Archivo PEM con las autoridades aceptadas; por defecto, las del sistema |
//! | `sentinel` | Nombre del grupo de Redis Sentinel. El servidor son entonces sus Sentinel, separados por comas |

mod browse;
mod cancel;
mod connect;
mod edit;
mod error;
mod keys;
mod link;
mod resp;
mod rows;
pub mod sentinel;
mod session;
mod stream;
pub mod uri;

pub use connect::RedisConnector;
