//! Contratos y reglas de negocio: sesiones, ejecución, resultados y metadatos.
//!
//! Este módulo no conoce la interfaz, ningún motor ni el disco. Los conectores
//! implementan los contratos de [`connector`] y entregan datos de [`value`] y [`page`].

pub mod capabilities;
pub mod connector;
pub mod edit;
pub mod error;
pub mod export;
pub mod favorites;
pub mod files;
pub mod history;
pub mod migrate;
pub mod page;
pub mod panes;
pub mod profile;
pub mod results;
pub mod settings;
pub mod tabs;
pub mod value;
