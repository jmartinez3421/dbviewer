//! Conector de SQL Server.
//!
//! # Cómo se ejecuta una sentencia
//!
//! Como en MySQL, cada operación corre en su propia tarea, que se queda con la conexión y
//! la devuelve al terminar. La tarea forma una página por cada petición: si nadie pide,
//! deja de leer de la red.
//!
//! Lo que se ejecuta es un lote entero. SQL Server sigue con las demás sentencias cuando
//! una falla, así que sus resultados también se entregan y el primer error llega al final.
//!
//! # Opciones de conexión
//!
//! | Opción | Valores |
//! | --- | --- |
//! | `tls` | `verify-full` (por defecto), `require` (cifra sin comprobar el certificado) o `disable` (solo cifra la contraseña, si el servidor puede) |
//! | `tls_ca` | Archivo con el certificado exacto del servidor; por defecto, valen los que acepte el sistema |
//!
//! Solo se entra con usuario y contraseña: ni Windows ni Microsoft Entra.

mod cancel;
mod connect;
mod ddl;
mod edit;
mod error;
mod programs;
mod session;
mod stream;
mod text;
mod values;

pub use connect::SqlServerConnector;
