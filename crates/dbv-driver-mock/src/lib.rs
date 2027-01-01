//! Conector simulado y suite de conformidad.
//!
//! [`MockConnector`] imita un motor relacional o de documentos, con latencia,
//! errores y cortes reproducibles. [`conformance`] comprueba el contrato de
//! `dbv-core` contra cualquier conector, simulado o real. [`sshd`] arranca un servidor SSH local
//! para probar túneles. [`memory`] guarda conexiones y secretos sin disco ni llavero.

pub mod conformance;
pub mod memory;
mod mock;
pub mod sshd;

pub use mock::{MockConnector, Profile};
