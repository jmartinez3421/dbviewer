use std::{io, net::Ipv4Addr};

use dbv_core::connector::{Credentials, Target};
use tokio::{io::copy_bidirectional, net::TcpListener};

use crate::{BoxStream, ssh::SshTunnel, tcp};

/// Camino hasta un servidor, directo o por SSH. Admite varias conexiones: todas
/// comparten el mismo túnel, que se cierra al descartar el camino.
pub struct Route {
    host: String,
    port: u16,
    tunnel: Option<SshTunnel>,
}

impl Route {
    /// Abre el túnel si hace falta. Un error aquí siempre es del túnel.
    pub async fn open(target: &Target, credentials: &Credentials) -> io::Result<Self> {
        let tunnel = match &target.tunnel {
            Some(tunnel) => Some(SshTunnel::open(tunnel, &credentials.tunnel).await?),
            None => None,
        };
        Ok(Self {
            host: target.host.clone(),
            port: target.port,
            tunnel,
        })
    }

    pub fn is_tunnelled(&self) -> bool {
        self.tunnel.is_some()
    }

    pub async fn connect(&self) -> io::Result<BoxStream> {
        self.connect_to(&self.host, self.port).await
    }

    /// Conecta con otro servidor por el mismo camino.
    pub async fn connect_to(&self, host: &str, port: u16) -> io::Result<BoxStream> {
        match &self.tunnel {
            Some(tunnel) => tunnel.connect(host, port).await,
            None => Ok(Box::new(tcp::connect(host, port).await?)),
        }
    }

    /// Conecta con el servidor y ofrece esa conexión en un puerto local, para los
    /// clientes que no aceptan un canal ya abierto.
    ///
    /// Solo admite una conexión y solo desde esta máquina.
    pub async fn local_port(&self) -> io::Result<u16> {
        let mut remote = self.connect().await?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        tokio::spawn(async move {
            let accepted = tokio::time::timeout(tcp::LIMIT, listener.accept()).await;
            drop(listener);
            if let Ok(Ok((mut local, _))) = accepted {
                let _ = local.set_nodelay(true);
                let _ = copy_bidirectional(&mut local, &mut remote).await;
            }
        });
        Ok(port)
    }
}

#[cfg(test)]
mod tests {
    use dbv_core::connector::{Secret, Tunnel, TunnelAuth};
    use dbv_driver_mock::sshd::{PASSPHRASE, Sshd};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    use super::*;

    /// Servidor que devuelve lo que recibe.
    async fn echo() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (mut read, mut write) = stream.split();
                    let _ = tokio::io::copy(&mut read, &mut write).await;
                });
            }
        });
        port
    }

    async fn open(tunnel: Tunnel, passphrase: &str) -> io::Result<Route> {
        let target = Target {
            host: "127.0.0.1".into(),
            port: echo().await,
            tunnel: Some(tunnel),
            ..Target::default()
        };
        let credentials = Credentials {
            tunnel: Secret::new(passphrase),
            ..Credentials::default()
        };
        Route::open(&target, &credentials).await
    }

    async fn rejected(tunnel: Tunnel, passphrase: &str) -> String {
        open(tunnel, passphrase).await.err().unwrap().to_string()
    }

    async fn assert_echoes(mut stream: impl crate::ByteStream) {
        stream.write_all(b"hola").await.unwrap();
        stream.flush().await.unwrap();
        let mut reply = [0; 4];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"hola");
    }

    #[tokio::test]
    async fn one_tunnel_carries_several_connections() {
        let server = Sshd::start();
        let route = open(server.tunnel(), "").await.unwrap();
        let first = route.connect().await.unwrap();
        assert_echoes(route.connect().await.unwrap()).await;
        assert_echoes(first).await;
    }

    #[tokio::test]
    async fn a_local_port_serves_a_single_connection() {
        let server = Sshd::start();
        let route = open(server.tunnel(), "").await.unwrap();
        let port = route.local_port().await.unwrap();
        assert_echoes(TcpStream::connect(("127.0.0.1", port)).await.unwrap()).await;
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    }

    #[tokio::test]
    async fn protected_and_rsa_keys_are_accepted() {
        let server = Sshd::start();
        let with = |key| Tunnel {
            auth: TunnelAuth::Key(key),
            ..server.tunnel()
        };
        open(with(server.protected_key()), PASSPHRASE)
            .await
            .unwrap();
        open(with(server.rsa_key()), "").await.unwrap();
        rejected(with(server.protected_key()), "otra").await;
    }

    #[tokio::test]
    async fn an_unknown_or_changed_server_is_rejected() {
        let server = Sshd::start();
        let tunnel = server.tunnel();
        let known = tunnel.known_hosts.clone().unwrap();
        let with = |known_hosts| Tunnel {
            known_hosts: Some(known_hosts),
            ..server.tunnel()
        };
        let missing = known.with_extension("no_existe");
        let message = rejected(with(missing), "").await;
        assert!(message.contains("SHA256:"), "{message}");

        // La misma dirección con la clave de otro servidor.
        let other = Sshd::start();
        let line = std::fs::read_to_string(other.tunnel().known_hosts.unwrap()).unwrap();
        let (_, key) = line.split_once(' ').unwrap();
        let changed = known.with_extension("cambiado");
        std::fs::write(&changed, format!("[127.0.0.1]:{} {key}", tunnel.port)).unwrap();
        let message = rejected(with(changed), "").await;
        assert!(message.contains("ha cambiado"), "{message}");
    }

    #[tokio::test]
    async fn an_unauthorized_key_is_rejected() {
        let (server, other) = (Sshd::start(), Sshd::start());
        let tunnel = Tunnel {
            auth: other.tunnel().auth,
            ..server.tunnel()
        };
        let message = rejected(tunnel, "").await;
        assert!(message.contains("no aceptó"), "{message}");
    }

    #[tokio::test]
    async fn an_unreachable_destination_is_reported() {
        let server = Sshd::start();
        let mut route = open(server.tunnel(), "").await.unwrap();
        route.port = 1;
        assert!(route.connect().await.is_err());
        assert!(route.local_port().await.is_err());
    }
}
