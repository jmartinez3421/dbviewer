//! Cadenas de conexión, como las que da Atlas.

use dbv_core::connector::Target;
use percent_encoding::percent_decode_str;

pub const PORT: u16 = 27017;

/// Indica si un texto parece una cadena de conexión de MongoDB.
pub fn is_uri(text: &str) -> bool {
    text.starts_with("mongodb://") || text.starts_with("mongodb+srv://")
}

/// Destino y contraseña de una cadena de conexión. Las opciones que no cambian cómo se
/// conecta se ignoran.
pub fn parse(text: &str) -> Result<(Target, Option<String>), String> {
    let (srv, rest) = match text.trim().split_once("://") {
        Some(("mongodb", rest)) => (false, rest),
        Some(("mongodb+srv", rest)) => (true, rest),
        _ => return Err("La dirección debe empezar por mongodb:// o mongodb+srv://.".into()),
    };
    let (rest, options) = rest.split_once('?').unwrap_or((rest, ""));
    let (authority, database) = rest.split_once('/').unwrap_or((rest, ""));
    let (user, hosts) = match authority.rsplit_once('@') {
        Some((user, hosts)) => (user, hosts),
        None => ("", authority),
    };
    let (user, password) = match user.split_once(':') {
        Some((user, password)) => (user, Some(decode(password)?)),
        None => (user, None),
    };
    let mut target = Target {
        user: decode(user)?,
        database: decode(database)?,
        port: PORT,
        ..Target::default()
    };
    if hosts.contains(',') {
        target.host = hosts.to_owned();
    } else {
        let (host, port) = split_port(hosts);
        target.host = host.to_owned();
        if let Some(port) = port {
            target.port = port
                .parse()
                .map_err(|_| format!("Puerto no válido: {port}."))?;
        }
    }
    if target.host.is_empty() {
        return Err("Falta el servidor en la cadena de conexión.".into());
    }
    let mut set = |name: &str, value: &str| {
        target.options.insert(name.to_owned(), value.to_owned());
    };
    // El usuario está en la base de datos de la cadena, salvo que se diga otra.
    if !user.is_empty() && !database.is_empty() && !srv {
        set("auth_source", &decode(database)?);
    }
    set("tls", if srv { "verify-full" } else { "disable" });
    if srv {
        set("srv", "true");
    }
    let mut insecure = false;
    for option in options.split('&').filter(|option| !option.is_empty()) {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        let value = decode(value)?;
        match name.to_ascii_lowercase().as_str() {
            "tls" | "ssl" => set(
                "tls",
                if value == "true" {
                    "verify-full"
                } else {
                    "disable"
                },
            ),
            "tlscafile" => set("tls_ca", &value),
            "tlsinsecure" | "tlsallowinvalidcertificates" => insecure = value == "true",
            "authsource" => set("auth_source", &value),
            "replicaset" => set("replica_set", &value),
            _ => {}
        }
    }
    if insecure && target.options["tls"] == "verify-full" {
        target.options.insert("tls".into(), "require".into());
    }
    Ok((target, password))
}

/// Separa `servidor:puerto`, también con una dirección IPv6 entre corchetes.
pub(crate) fn split_port(host: &str) -> (&str, Option<&str>) {
    if let Some((inside, rest)) = host.strip_prefix('[').and_then(|h| h.split_once(']')) {
        return (inside, rest.strip_prefix(':'));
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') => (name, Some(port)),
        _ => (host, None),
    }
}

fn decode(text: &str) -> Result<String, String> {
    let decoded = percent_decode_str(text).decode_utf8();
    decoded
        .map(|text| text.into_owned())
        .map_err(|_| "La cadena de conexión tiene caracteres no válidos.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option<'a>(target: &'a Target, name: &str) -> Option<&'a str> {
        target.options.get(name).map(String::as_str)
    }

    #[test]
    fn an_atlas_address_is_understood() {
        let text =
            "mongodb+srv://ana:p%40ss@c0.abcd.mongodb.net/tienda?retryWrites=true&w=majority";
        let (target, password) = parse(text).unwrap();
        assert_eq!(
            (target.host.as_str(), target.user.as_str()),
            ("c0.abcd.mongodb.net", "ana")
        );
        assert_eq!(target.database, "tienda");
        assert_eq!(password.as_deref(), Some("p@ss"));
        assert_eq!(option(&target, "srv"), Some("true"));
        assert_eq!(option(&target, "tls"), Some("verify-full"));
        assert_eq!(option(&target, "auth_source"), None);
    }

    #[test]
    fn a_plain_address_is_understood() {
        let (target, password) = parse("mongodb://localhost").unwrap();
        assert_eq!((target.host.as_str(), target.port), ("localhost", PORT));
        assert_eq!(option(&target, "tls"), Some("disable"));
        assert_eq!(password, None);
        let (target, _) =
            parse("mongodb://u:p@[::1]:27018/app?authSource=admin&tls=true&tlsInsecure=true")
                .unwrap();
        assert_eq!((target.host.as_str(), target.port), ("::1", 27018));
        assert_eq!(option(&target, "auth_source"), Some("admin"));
        assert_eq!(option(&target, "tls"), Some("require"));
        let (target, _) = parse("mongodb://u:p@a:1,b:2/app?replicaSet=rs").unwrap();
        assert_eq!(target.host, "a:1,b:2");
        assert_eq!(option(&target, "replica_set"), Some("rs"));
        assert_eq!(option(&target, "auth_source"), Some("app"));
    }

    #[test]
    fn what_is_not_an_address_is_rejected() {
        for text in [
            "postgres://a",
            "mongodb://",
            "mongodb://a:b",
            "mongodb://u:%ff@a",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }
}
