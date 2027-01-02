//! Conexión indicada al arrancar, mientras no haya un gestor de conexiones.

use std::sync::Arc;

use dbv_core::connector::{Connector, Credentials, Secret, Target};
use dbv_driver_mongodb::{MongoConnector, uri};
use dbv_driver_mysql::MySqlConnector;
use dbv_driver_postgres::PostgresConnector;
use dbv_driver_redis::{RedisConnector, uri as redis};
use dbv_driver_sqlserver::SqlServerConnector;
use percent_encoding::percent_decode_str;
use url::{Host, Url};

pub struct Connection {
    pub connector: Arc<dyn Connector>,
    pub target: Target,
    pub credentials: Credentials,
}

/// Interpreta `motor://usuario@servidor:puerto/base?opción=valor`.
pub fn parse(address: &str, password: &str) -> Result<Connection, String> {
    // Los argumentos quedan en el historial y los ven otros procesos.
    const EXPOSED: &str = "Indica la contraseña en la variable DBV_PASSWORD.";
    let credentials = Credentials {
        password: Secret::new(password),
        tunnel: Secret::default(),
    };
    let whole: Option<(Arc<dyn Connector>, _)> = if uri::is_uri(address) {
        Some((Arc::new(MongoConnector), uri::parse(address)?))
    } else if redis::is_uri(address) {
        Some((Arc::new(RedisConnector), redis::parse(address)?))
    } else {
        None
    };
    if let Some((connector, (target, written))) = whole {
        return match written {
            Some(_) => Err(EXPOSED.into()),
            None => Ok(Connection {
                connector,
                target,
                credentials,
            }),
        };
    }
    let url = Url::parse(address).map_err(|error| format!("Dirección no válida: {error}"))?;
    if url.password().is_some() {
        return Err(EXPOSED.into());
    }
    let (connector, port): (Arc<dyn Connector>, u16) = match url.scheme() {
        "postgres" | "postgresql" => (Arc::new(PostgresConnector), 5432),
        "mysql" => (Arc::new(MySqlConnector), 3306),
        "sqlserver" | "mssql" => (Arc::new(SqlServerConnector), 1433),
        other => return Err(format!("Motor desconocido: {other}")),
    };
    let decode = |text: &str| {
        let decoded = percent_decode_str(text).decode_utf8();
        decoded.map(String::from).map_err(|error| error.to_string())
    };
    let host = match url.host() {
        Some(Host::Ipv6(address)) => address.to_string(),
        Some(host) => host.to_string(),
        None => return Err("Falta el servidor en la dirección.".into()),
    };
    Ok(Connection {
        connector,
        target: Target {
            host,
            port: url.port().unwrap_or(port),
            user: decode(url.username())?,
            database: decode(url.path().trim_start_matches('/'))?,
            tunnel: None,
            options: url.query_pairs().into_owned().collect(),
        },
        credentials,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_has_every_part() {
        let address = "postgres://ana%40acme@db.local:6543/ventas?tls=disable";
        let connection = parse(address, "clave").unwrap();
        assert_eq!(connection.connector.id(), "postgres");
        assert_eq!(connection.credentials.password.expose(), "clave");
        let target = connection.target;
        assert_eq!(target.host, "db.local");
        assert_eq!(target.port, 6543);
        assert_eq!(target.user, "ana@acme");
        assert_eq!(target.database, "ventas");
        assert_eq!(target.options["tls"], "disable");
    }

    #[test]
    fn each_engine_has_its_usual_port() {
        let port = |address| parse(address, "").unwrap().target.port;
        assert_eq!(port("postgresql://ana@localhost"), 5432);
        assert_eq!(port("mysql://ana@localhost/tienda"), 3306);
        assert_eq!(port("sqlserver://sa@localhost/tienda"), 1433);
        assert_eq!(port("mongodb://localhost/tienda"), 27017);
        assert_eq!(port("redis://localhost/2"), 6379);
    }

    #[test]
    fn an_ipv6_host_has_no_brackets() {
        assert_eq!(parse("mysql://ana@[::1]", "").unwrap().target.host, "::1");
    }

    #[test]
    fn the_password_is_not_accepted_in_the_address() {
        for engine in ["mysql", "sqlserver", "mongodb", "redis"] {
            let address = format!("{engine}://ana:secreta@localhost");
            let error = parse(&address, "").err().unwrap();
            assert!(error.contains("DBV_PASSWORD"));
            assert!(!error.contains("secreta"));
        }
    }

    #[test]
    fn unknown_engines_are_rejected() {
        assert!(parse("oracle://ana@localhost", "").is_err());
        assert!(parse("localhost", "").is_err());
    }
}
