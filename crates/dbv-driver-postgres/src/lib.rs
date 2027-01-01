//! Conector de PostgreSQL y Supabase.
//!
//! # Cómo se ejecuta una sentencia
//!
//! Primero se prepara, para conocer los tipos y asegurar que es una sola. Después
//! se ejecuta con el protocolo simple, que entrega todos los valores como texto:
//! así cualquier tipo, también los de extensiones, llega tal como lo escribe el
//! servidor.
//!
//! # Opciones de conexión
//!
//! | Opción | Valores |
//! | --- | --- |
//! | `tls` | `verify-full` (por defecto), `require` (cifra sin comprobar el certificado) o `disable` |
//! | `tls_ca` | Archivo PEM con las autoridades aceptadas; por defecto, las del sistema |

mod cancel;
mod connect;
mod ddl;
mod edit;
mod error;
mod programs;
mod session;
mod status;
mod stream;
mod values;

pub use connect::PostgresConnector;
