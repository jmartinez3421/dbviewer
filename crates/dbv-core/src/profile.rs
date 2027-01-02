//! Conexiones guardadas y sus secretos.
//!
//! Las operaciones de [`ProfileStore`] y [`SecretStore`] pueden esperar al disco, o a
//! que el usuario responda al sistema. Deben llamarse desde el grupo de operaciones
//! bloqueantes.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::connector::{Secret, Target, TunnelAuth};

/// Conexión guardada. No contiene secretos: se puede mostrar y exportar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: ProfileId,
    pub name: String,
    /// Identificador del conector, como `postgres`.
    pub engine: String,
    pub target: Target,
    pub password: PasswordMode,
    /// Se guardan las consultas que se ejecutan.
    #[serde(default = "enabled")]
    pub history: bool,
    /// Se distingue de las demás y pide confirmación antes de lo más destructivo.
    #[serde(default)]
    pub production: bool,
    /// El que eligió el usuario. Sin él se usa el de su motor.
    #[serde(default)]
    pub color: Option<Color>,
}

/// Color con el que se distingue una conexión. El tono exacto lo pone la interfaz.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Color {
    Red,
    Orange,
    Yellow,
    Green,
    Teal,
    Blue,
    Purple,
    Pink,
    Gray,
}

impl Color {
    pub const ALL: [Self; 9] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Teal,
        Self::Blue,
        Self::Purple,
        Self::Pink,
        Self::Gray,
    ];
}

fn enabled() -> bool {
    true
}

impl Profile {
    /// Secretos que hacen falta para conectar.
    pub fn needs(&self) -> &'static [SecretKind] {
        let tunnel = self.target.tunnel.as_ref();
        let tunnel = tunnel.is_some_and(|tunnel| tunnel.auth != TunnelAuth::Agent);
        // Sin usuario no hay contraseña que pedir.
        match (!self.target.user.is_empty(), tunnel) {
            (true, true) => &[SecretKind::Database, SecretKind::Tunnel],
            (true, false) => &[SecretKind::Database],
            (false, true) => &[SecretKind::Tunnel],
            (false, false) => &[],
        }
    }

    /// Secretos que están en el almacén.
    pub fn saved(&self) -> &'static [SecretKind] {
        match self.password {
            PasswordMode::Saved => self.needs(),
            PasswordMode::Ask => &[],
        }
    }
}

/// Identificador estable. También localiza los secretos de la conexión.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProfileId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretKind {
    /// Contraseña de la base de datos.
    Database,
    /// Contraseña del servidor SSH o de su clave privada.
    Tunnel,
}

/// Qué se hace con los secretos de una conexión.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PasswordMode {
    /// Están en el almacén de secretos.
    Saved,
    /// Se piden cada vez que se abre la conexión.
    Ask,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageError(pub String);

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StorageError {}

pub trait ProfileStore: Send + Sync {
    /// Por orden alfabético de nombre.
    fn list(&self) -> Result<Vec<Profile>, StorageError>;

    /// Crea la conexión o sustituye la que tenga el mismo identificador.
    fn save(&self, profile: &Profile) -> Result<(), StorageError>;

    /// Borra también su historial. Borrar una que no existe no es un error.
    fn delete(&self, id: &ProfileId) -> Result<(), StorageError>;
}

/// Almacén de secretos del sistema operativo.
pub trait SecretStore: Send + Sync {
    fn get(&self, id: &ProfileId, kind: SecretKind) -> Result<Option<Secret>, StorageError>;

    fn set(&self, id: &ProfileId, kind: SecretKind, secret: &Secret) -> Result<(), StorageError>;

    /// Borrar uno que no existe no es un error.
    fn delete(&self, id: &ProfileId, kind: SecretKind) -> Result<(), StorageError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connector::Tunnel;

    #[test]
    fn only_some_tunnels_need_a_secret() {
        let needs = |auth| {
            let tunnel = Tunnel {
                host: "salto".into(),
                port: 22,
                user: "ana".into(),
                auth,
                known_hosts: None,
            };
            let profile = Profile {
                id: ProfileId("a".into()),
                name: String::new(),
                engine: String::new(),
                target: Target {
                    tunnel: Some(tunnel),
                    ..Target::default()
                },
                password: PasswordMode::Ask,
                history: true,
                production: false,
                color: None,
            };
            assert!(profile.saved().is_empty());
            // Sin usuario no hay nada que comprobar en la base de datos.
            assert!(!profile.needs().contains(&SecretKind::Database));
            profile.needs().contains(&SecretKind::Tunnel)
        };
        assert!(!needs(TunnelAuth::Agent));
        assert!(needs(TunnelAuth::Password));
        assert!(needs(TunnelAuth::Key("clave".into())));
    }
}
