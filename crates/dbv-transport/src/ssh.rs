use std::{
    borrow::Cow,
    env, fmt, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use dbv_core::connector::{Secret, Tunnel, TunnelAuth};
use russh::{
    Preferred,
    client::{self, AuthResult, Handle, Handler},
    keys::{
        self, Algorithm, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate,
        agent::{AgentIdentity, client::AgentClient},
    },
};
use tokio::time::timeout;

use crate::{BoxStream, tcp};

/// Conexión con un servidor SSH que da acceso a otras máquinas.
pub struct SshTunnel {
    handle: Handle<Client>,
}

impl SshTunnel {
    /// Conecta, comprueba la clave del servidor y autentica.
    pub async fn open(tunnel: &Tunnel, secret: &Secret) -> io::Result<Self> {
        let known_hosts = match &tunnel.known_hosts {
            Some(path) => path.clone(),
            None => default_known_hosts()?,
        };
        let client = Client {
            host: tunnel.host.clone(),
            port: tunnel.port,
            known_hosts,
        };
        let mut config = client::Config::default();
        config.keepalive_interval = Some(Duration::from_secs(30));
        config.preferred = client.preferred()?;
        let stream = tcp::connect(&tunnel.host, tunnel.port).await?;
        let connecting = client::connect_stream(Arc::new(config), stream, client);
        let mut handle = within(connecting).await?.map_err(io::Error::other)?;

        let accepted = match &tunnel.auth {
            TunnelAuth::Password => {
                let password = secret.expose();
                let result = within(handle.authenticate_password(&tunnel.user, password));
                result.await?.map_err(io::Error::other)?.success()
            }
            TunnelAuth::Key(path) => with_key(&mut handle, &tunnel.user, path, secret).await?,
            // Sin plazo: el agente puede pedir confirmación a la persona.
            TunnelAuth::Agent => with_agent(&mut handle, &tunnel.user).await?,
        };
        if !accepted {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "El servidor SSH no aceptó el usuario o su clave.",
            ));
        }
        Ok(Self { handle })
    }

    /// Abre un canal hacia una máquina que se resuelve y alcanza desde el servidor.
    pub async fn connect(&self, host: &str, port: u16) -> io::Result<BoxStream> {
        let origin = "127.0.0.1";
        let opening = self
            .handle
            .channel_open_direct_tcpip(host, port.into(), origin, 0);
        let channel = within(opening).await?.map_err(|error| {
            io::Error::other(format!(
                "El servidor SSH no pudo conectar con {host}:{port}: {error}"
            ))
        })?;
        Ok(Box::new(channel.into_stream()))
    }
}

async fn within<T>(future: impl Future<Output = T>) -> io::Result<T> {
    timeout(tcp::LIMIT, future).await.map_err(io::Error::from)
}

async fn with_key(
    handle: &mut Handle<Client>,
    user: &str,
    path: &Path,
    secret: &Secret,
) -> io::Result<bool> {
    let (path, secret) = (path.to_owned(), secret.clone());
    // Descifrar la clave es costoso a propósito.
    let loading = tokio::task::spawn_blocking(move || {
        let passphrase = Some(secret.expose()).filter(|secret| !secret.is_empty());
        keys::load_secret_key(path, passphrase)
    });
    let key = loading
        .await?
        .map_err(|error| io::Error::other(format!("No se pudo leer la clave privada: {error}")))?;
    let hash = rsa_hash(handle, key.algorithm()).await?;
    let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
    let result = within(handle.authenticate_publickey(user, key)).await?;
    Ok(result.map_err(io::Error::other)?.success())
}

/// Prueba las claves del agente hasta que el servidor acepte una.
async fn with_agent(handle: &mut Handle<Client>, user: &str) -> io::Result<bool> {
    let unavailable =
        |error: keys::Error| io::Error::other(format!("No se pudo usar el agente SSH: {error}"));
    let mut agent = AgentClient::connect_env().await.map_err(unavailable)?;
    for identity in agent.request_identities().await.map_err(unavailable)? {
        let AgentIdentity::PublicKey { key, .. } = identity else {
            continue;
        };
        let hash = rsa_hash(handle, key.algorithm()).await?;
        let result = handle
            .authenticate_publickey_with(user, key, hash, &mut agent)
            .await;
        // Un agente que se niega a firmar con una clave puede tener otra válida.
        if matches!(result, Ok(AuthResult::Success)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Las claves RSA necesitan acordar el resumen con el que se firma.
async fn rsa_hash(handle: &Handle<Client>, algorithm: Algorithm) -> io::Result<Option<HashAlg>> {
    if !algorithm.is_rsa() {
        return Ok(None);
    }
    let supported = within(handle.best_supported_rsa_hash()).await?;
    let supported = supported.map_err(io::Error::other)?;
    Ok(supported.unwrap_or(Some(HashAlg::Sha256)))
}

fn default_known_hosts() -> io::Result<PathBuf> {
    let home = env::home_dir().ok_or_else(|| {
        io::Error::other("No se encontró la carpeta personal para leer ~/.ssh/known_hosts.")
    })?;
    Ok(home.join(".ssh/known_hosts"))
}

/// Comprueba que el servidor sea el que ya se conocía.
struct Client {
    host: String,
    port: u16,
    known_hosts: PathBuf,
}

impl Client {
    /// Pide primero los tipos de clave que ya se conocen de este servidor. Si no,
    /// podría presentar otra suya, legítima pero desconocida.
    fn preferred(&self) -> io::Result<Preferred> {
        let known =
            keys::known_hosts::known_host_keys_path(&self.host, self.port, &self.known_hosts);
        let known = known.map_err(io::Error::other)?;
        let is_known = |algorithm: &Algorithm| {
            known.iter().any(|(_, key)| {
                let key = key.algorithm();
                key == *algorithm || (key.is_rsa() && algorithm.clone().is_rsa())
            })
        };
        let mut preferred = Preferred::default();
        let mut algorithms = preferred.key.to_vec();
        algorithms.sort_by_key(|algorithm| !is_known(algorithm));
        preferred.key = Cow::Owned(algorithms);
        Ok(preferred)
    }

    fn check(&self, key: &PublicKey) -> Result<(), SshError> {
        let path = &self.known_hosts;
        match keys::check_known_hosts_path(&self.host, self.port, key, path) {
            Ok(true) => Ok(()),
            Ok(false) => Err(SshError::Unknown {
                host: self.host.clone(),
                fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
            }),
            Err(keys::Error::KeyChanged { line }) => Err(SshError::Changed {
                host: self.host.clone(),
                line,
            }),
            Err(error) => Err(SshError::Ssh(error.into())),
        }
    }
}

impl Handler for Client {
    type Error = SshError;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, SshError> {
        match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => self.check(key).map(|()| true),
            PublicKeyOrCertificate::Certificate(_) => Ok(false),
        }
    }
}

#[derive(Debug)]
enum SshError {
    Ssh(russh::Error),
    Unknown { host: String, fingerprint: String },
    Changed { host: String, line: usize },
}

impl From<russh::Error> for SshError {
    fn from(error: russh::Error) -> Self {
        Self::Ssh(error)
    }
}

impl fmt::Display for SshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ssh(error) => error.fmt(f),
            Self::Unknown { host, fingerprint } => write!(
                f,
                "No se conoce el servidor SSH {host}. Su clave es {fingerprint}. Si es la \
                 correcta, conéctate una vez con ssh desde el terminal para aceptarla."
            ),
            Self::Changed { host, line } => write!(
                f,
                "La clave del servidor SSH {host} ha cambiado respecto a la línea {line} de \
                 known_hosts. Alguien podría estar suplantándolo."
            ),
        }
    }
}

impl std::error::Error for SshError {}
