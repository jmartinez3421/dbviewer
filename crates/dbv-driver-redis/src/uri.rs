//! Cadenas de conexión, como las que dan los servicios en la nube.

use dbv_core::connector::Target;
use percent_encoding::percent_decode_str;
use url::{Host, Url};

pub const PORT: u16 = 6379;

/// Quien entra con una contraseña y sin decir su nombre.
pub const USER: &str = "default";

/// Indica si un texto parece una cadena de conexión de Redis.
pub fn is_uri(text: &str) -> bool {
    text.starts_with("redis://") || text.starts_with("rediss://")
}

/// Destino y contraseña de una cadena de conexión.
pub fn parse(text: &str) -> Result<(Target, Option<String>), String> {
    let url = Url::parse(text.trim()).map_err(|_| "La cadena de conexión no es válida.")?;
    let decode = |text: &str| {
        let decoded = percent_decode_str(text).decode_utf8();
        decoded.map(String::from).map_err(|error| error.to_string())
    };
    let host = match url.host() {
        Some(Host::Ipv6(address)) => address.to_string(),
        Some(host) => host.to_string(),
        None => return Err("Falta el servidor en la cadena de conexión.".into()),
    };
    let password = url.password().map(decode).transpose()?;
    let mut user = decode(url.username())?;
    if user.is_empty() && password.is_some() {
        user = USER.into();
    }
    let path = url.path().trim_matches('/');
    let named = url.query_pairs().find(|(name, _)| name == "db");
    let database = named.map_or_else(|| path.to_owned(), |(_, value)| value.into_owned());
    if number(&database).is_none() {
        return Err("En Redis, las bases de datos son números.".into());
    }
    let tls = match url.scheme() {
        "rediss" => "verify-full",
        _ => "disable",
    };
    let mut target = Target {
        host,
        port: url.port().unwrap_or(PORT),
        user,
        database,
        ..Target::default()
    };
    target.options.insert("tls".into(), tls.into());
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
    fn databases_are_numbers() {
        assert_eq!(
            (number(""), number("db12"), number("3")),
            (Some(0), Some(12), Some(3))
        );
        assert_eq!((number("db"), number("a")), (None, None));
    }
}
