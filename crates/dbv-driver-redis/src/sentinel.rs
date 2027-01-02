//! Redis Sentinel: varios procesos que vigilan un grupo de servidores y saben cuál de ellos es
//! el principal, que puede cambiar en cualquier momento.

use std::{io, time::Duration};

use dbv_core::{
    connector::{Credentials, Stage, Target},
    error::DbError,
};
use dbv_transport::{
    route::Route,
    tls::{Tls, Verification},
};
use tokio::time::sleep;

use crate::{
    connect::{StageResult, ask, failed, option},
    link::Link,
    resp::Reply,
};

/// Opción con el nombre del grupo. Con ella, el servidor indicado son los Sentinel.
pub const GROUP: &str = "sentinel";

pub const PORT: u16 = 26379;

/// Mientras se elige otro principal, los Sentinel aún pueden decir el anterior.
const TRIES: usize = 5;
const PAUSE: Duration = Duration::from_millis(500);

pub(crate) fn group(target: &Target) -> Option<&str> {
    option(target, GROUP)
}

/// Servidores separados por comas, cada uno con su puerto o con `port`.
pub(crate) fn servers(text: &str, port: u16) -> Result<Vec<(String, u16)>, String> {
    let servers = text
        .split(',')
        .map(str::trim)
        .filter(|server| !server.is_empty());
    let servers = servers.map(|server| {
        let wrong =
            || format!("No se entiende el servidor «{server}». Escríbelo como host:puerto.");
        let (host, own) = match server.strip_prefix('[') {
            // IPv6, que lleva dos puntos en la dirección.
            Some(rest) => rest.split_once(']').ok_or_else(wrong)?,
            None if server.matches(':').count() == 1 => {
                server.split_at(server.find(':').unwrap_or(server.len()))
            }
            None => (server, ""),
        };
        let port = match own.strip_prefix(':') {
            Some(own) => own.parse().ok().filter(|own| *own > 0).ok_or_else(wrong)?,
            None if own.is_empty() => port,
            None => return Err(wrong()),
        };
        match host.is_empty() {
            true => Err(wrong()),
            false => Ok((host.to_owned(), port)),
        }
    });
    let servers = servers.collect::<Result<Vec<_>, String>>()?;
    match servers.is_empty() {
        true => Err("Falta la dirección de algún Sentinel.".into()),
        false => Ok(servers),
    }
}

pub(crate) struct Sentinels<'a> {
    pub(crate) route: &'a Route,
    pub(crate) group: &'a str,
    pub(crate) servers: Vec<(String, u16)>,
    pub(crate) verification: Option<&'a Verification>,
    pub(crate) target: &'a Target,
    pub(crate) credentials: &'a Credentials,
}

impl Sentinels<'_> {
    /// Dónde está ahora el principal, según el primero que responda.
    pub(crate) async fn primary(&self) -> StageResult<(String, u16)> {
        let mut first = None;
        for (host, port) in &self.servers {
            match self.ask(host, *port).await {
                Ok(primary) => return Ok(primary),
                Err((stage, error)) => {
                    let message = format!("Sentinel {host}:{port}: {}", error.message);
                    first.get_or_insert((stage, DbError { message, ..error }));
                }
            }
        }
        Err(first.unwrap_or_else(|| failed(Stage::Network, "Falta algún Sentinel.")))
    }

    async fn ask(&self, host: &str, port: u16) -> StageResult<(String, u16)> {
        let at = |stage| move |error: io::Error| failed(stage, &error.to_string());
        let stream = self.route.connect_to(host, port).await;
        let mut stream = stream.map_err(at(Stage::Network))?;
        if let Some(verification) = self.verification {
            let tls = Tls::new(host, verification).map_err(at(Stage::Tls))?;
            stream = tls.connect(stream).await.map_err(at(Stage::Tls))?;
        }
        let mut link = Link::new(stream);
        let order = ["SENTINEL", "GET-MASTER-ADDR-BY-NAME", self.group];
        let stage = Stage::Authentication;
        let mut reply = ask(&mut link, &order, stage).await?;
        // Lo habitual es que no pidan contraseña, o que sea la misma.
        let password = self.credentials.password.expose();
        if matches!(&reply, Reply::Error(message) if message.starts_with("NOAUTH")) {
            if password.is_empty() {
                return Err(failed(stage, "pide una contraseña."));
            }
            let mut auth = vec!["AUTH"];
            if self.target.user != crate::uri::USER && !self.target.user.is_empty() {
                auth.push(&self.target.user);
            }
            auth.push(password);
            if let Reply::Error(_) = ask(&mut link, &auth, stage).await? {
                let message =
                    "no acepta la contraseña, que tiene que ser la misma que la de Redis.";
                return Err(failed(stage, message));
            }
            reply = ask(&mut link, &order, stage).await?;
        }
        let stage = Stage::Network;
        match reply {
            Reply::Error(message) if message.contains("nknown command") => {
                Err(failed(stage, "ese servidor no es un Sentinel."))
            }
            Reply::Error(message) => Err(failed(stage, &message)),
            reply => {
                let mut parts = reply.items().into_iter().map(|part| part.text());
                let port = |text: String| text.parse().ok();
                match (parts.next(), parts.next().and_then(port)) {
                    (Some(host), Some(port)) => Ok((host, port)),
                    _ => {
                        let message = format!("no conoce ningún grupo «{}».", self.group);
                        Err(failed(stage, &message))
                    }
                }
            }
        }
    }
}

/// Indica si un servidor es el principal. Sin permiso para preguntarlo, se da por bueno.
pub(crate) async fn is_primary(link: &mut Link) -> StageResult<bool> {
    let reply = ask(link, &["ROLE"], Stage::Network).await?;
    Ok(match reply {
        Reply::Error(_) => true,
        reply => {
            let role = reply.items().into_iter().next();
            role.is_none_or(|role| role.text() == "master")
        }
    })
}

/// Espera antes de volver a preguntar, o se rinde si ya se ha preguntado bastante.
pub(crate) async fn wait(tries: &mut usize) -> StageResult<()> {
    *tries += 1;
    if *tries >= TRIES {
        let message = "Los Sentinel todavía no se han puesto de acuerdo en cuál es el servidor \
                       principal. Prueba otra vez en unos segundos.";
        return Err(failed(Stage::Network, message));
    }
    sleep(PAUSE).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_server_has_its_port() {
        let found = servers("a, b:1 ,[::1]:2,::3", PORT).unwrap();
        let expected = [("a", PORT), ("b", 1), ("::1", 2), ("::3", PORT)];
        assert_eq!(found, expected.map(|(host, port)| (host.to_owned(), port)));
        for wrong in ["", ",", ":1", "a:b", "a:0", "[::1", "[::1]x"] {
            assert!(servers(wrong, PORT).is_err(), "{wrong}");
        }
    }
}
