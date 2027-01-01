//! Conector simulado y suite de conformidad.
//!
//! [`MockConnector`] imita un motor relacional o de documentos, con latencia,
//! errores y cortes reproducibles. [`conformance`] comprueba el contrato de
//! `dbv-core` contra cualquier conector, simulado o real.

pub mod conformance;
mod mock;

pub use mock::{MockConnector, Profile};
