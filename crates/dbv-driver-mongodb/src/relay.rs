//! Puerto local que lleva al servidor, para un cliente que solo sabe abrir conexiones TCP.

use std::{io, net::Ipv4Addr, sync::Arc};

use dbv_transport::{BoxStream, route::Route, tls::Tls};
use tokio::{io::copy_bidirectional, net::TcpListener, task::JoinHandle, task::JoinSet};

/// Cómo se llega a un servidor: quizá por un túnel y quizá cifrado.
pub(crate) struct Path {
    pub(crate) route: Route,
    pub(crate) tls: Option<Tls>,
}

impl Path {
    pub(crate) async fn connect(&self) -> io::Result<BoxStream> {
        let stream = self.route.connect().await?;
        match &self.tls {
            Some(tls) => tls.connect(stream).await,
            None => Ok(stream),
        }
    }
}

/// Atiende conexiones de esta máquina hasta que se descarta.
pub(crate) struct Relay {
    pub(crate) port: u16,
    task: JoinHandle<()>,
}

impl Relay {
    pub(crate) async fn start(path: Path) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let path = Arc::new(path);
        let task = tokio::spawn(async move {
            // Al cancelar la tarea se cancelan todas las conexiones.
            let mut open = JoinSet::new();
            while let Ok((mut local, _)) = listener.accept().await {
                let _ = local.set_nodelay(true);
                let path = path.clone();
                open.spawn(async move {
                    if let Ok(mut remote) = path.connect().await {
                        let _ = copy_bidirectional(&mut local, &mut remote).await;
                    }
                });
                while open.try_join_next().is_some() {}
            }
        });
        Ok(Self { port, task })
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}
