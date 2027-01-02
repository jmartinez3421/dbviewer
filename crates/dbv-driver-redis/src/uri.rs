//! Cadenas de conexión, como las que dan los servicios en la nube.

use dbv_core::connector::Target;
use percent_encoding::percent_decode_str;
use url::{Host, Url};

use crate::sentinel;

pub const PORT: u16 = 6379;

/// Quien entra con una contraseña y sin decir su nombre.
pub const USER: &str = "default";

/// Indica si un texto parece una cadena de conexión de Redis.
pub fn is_uri(text: &str) -> bool {
    scheme(text).is_some()
}

/// Si va cifrada, si es de Redis Sentinel y lo que sigue.
fn scheme(text: &str) -> Option<(bool, bool, &str)> {
    let (scheme, rest) = text.split_once("://")?;
    let (secure, sentinel) = match scheme {
        "redis" => (false, false),
        "rediss" => (true, false),
        "redis-sentinel" | "redis+sentinel" => (false, true),
        "rediss-sentinel" | "rediss+sentinel" => (true, true),
        _ => return None,
    };
    Some((secure, sentinel, rest))
}

/// Destino y contraseña de una cadena de conexión.
pub fn parse(text: &str) -> Result<(Target, Option<String>), String> {
    let wrong = "La cadena de conexión no es válida.";
    let (secure, sentinel, rest) = scheme(text.trim()).ok_or(wrong)?;
    // Una dirección normal no admite varios servidores: se apartan antes de leerla.
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let start = rest[..end].rfind('@').map_or(0, |at| at + 1);
    let servers = &rest[start..end];
    let single = match sentinel {
        true => format!("redis://{}sentinel{}", &rest[..start], &rest[end..]),
        false => format!("redis://{rest}"),
    };
    let url = Url::parse(&single).map_err(|_| wrong)?;
    let decode = |text: &str| {
        let decoded = percent_decode_str(text).decode_utf8();
        decoded.map(String::from).map_err(|error| error.to_string())
    };
    let host = match url.host() {
        _ if sentinel => {
            sentinel::servers(servers, sentinel::PORT)?;
            servers.to_owned()
        }
        Some(Host::Ipv6(address)) => address.to_string(),
        Some(host) => host.to_string(),
        None => return Err("Falta el servidor en la cadena de conexión.".into()),
    };
    let password = url.password().map(decode).transpose()?;
    let mut user = decode(url.username())?;
    if user.is_empty() && password.is_some() {
        user = USER.into();
    }
    let given = |wanted: &str| {
        let found = url.query_pairs().find(|(name, _)| name == wanted);
        found.map(|(_, value)| value.into_owned())
    };
    let mut path = url.path().trim_matches('/');
    let mut group = None;
    if sentinel {
        // Unos programas ponen el grupo al final, `/0#grupo`, y otros delante, `/grupo/0`.
        let named = url.fragment().map(decode).transpose()?;
        group = named.or_else(|| given("sentinelMasterId"));
        if group.is_none() {
            let (first, rest) = path.split_once('/').unwrap_or((path, ""));
            group = Some(decode(first)?);
            path = rest;
        }
        if group.as_ref().is_none_or(String::is_empty) {
            return Err("Falta el nombre del grupo de Sentinel en la cadena de conexión.".into());
        }
    }
    let database = given("db").unwrap_or_else(|| path.to_owned());
    if number(&database).is_none() {
        return Err("En Redis, las bases de datos son números.".into());
    }
    let tls = if secure { "verify-full" } else { "disable" };
    let port = if sentinel { sentinel::PORT } else { PORT };
    let mut target = Target {
        host,
        port: url.port().unwrap_or(port),
        user,
        database,
        ..Target::default()
    };
    target.options.insert("tls".into(), tls.into());
    if let Some(group) = group {
        target.options.insert(sentinel::GROUP.into(), group);
    }
    for (name, value) in url
        .query_pairs()
        .filter(|(name, _)| name.starts_with("tls"))
    {
        target.options.insert(name.into_owned(), value.into_owned());
    }
    Ok((target, password))
}

/// El número de una base de datos, escrita como `3` o como `db3`. Sin nada, la cero.
pub fn number(name: &str) -> Option<u32> {
    match name.strip_prefix("db").unwrap_or(name) {
        "" if name.is_empty() => Some(0),
        number => number.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uri_has_every_part() {
        let (target, password) = parse("rediss://:cla%20ve@r.example.com:6380/2").unwrap();
        assert_eq!((target.host.as_str(), target.port), ("r.example.com", 6380));
        assert_eq!(
            (target.user.as_str(), target.database.as_str()),
            ("default", "2")
        );
        assert_eq!(password.as_deref(), Some("cla ve"));
        assert_eq!(target.options["tls"], "verify-full");
        let (target, password) = parse("redis://[::1]").unwrap();
        assert_eq!((target.host.as_str(), target.port), ("::1", PORT));
        assert_eq!((target.user.as_str(), password), ("", None));
        assert_eq!(target.options["tls"], "disable");
        assert!(parse("redis://h/x").is_err());
    }

    #[test]
    fn a_sentinel_uri_has_several_servers() {
        for text in [
            "redis-sentinel://:clave@a:1,b/2#grupo",
            "redis+sentinel://:clave@a:1,b/grupo/2",
            "redis-sentinel://:clave@a:1,b/2?sentinelMasterId=grupo",
        ] {
            let (target, password) = parse(text).unwrap();
            assert_eq!((target.host.as_str(), target.port), ("a:1,b", 26379));
            assert_eq!(target.database, "2");
            assert_eq!(target.options[sentinel::GROUP], "grupo");
            assert_eq!(password.as_deref(), Some("clave"));
        }
        assert!(parse("redis-sentinel://a/").is_err());
        assert!(parse("redis-sentinel://a:x/g").is_err());
    }

    #[test]
    fn databases_are_numbers() {
        assert_eq!(
            (number(""), number("db12"), number("3")),
            (Some(0), Some(12), Some(3))
        );
        assert_eq!((number("db"), number("a")), (None, None));
    }
}
