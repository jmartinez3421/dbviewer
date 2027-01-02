//! Conexiones y consultas que DBeaver guarda en este equipo.
//!
//! Cada proyecto es una carpeta de su espacio de trabajo. Las conexiones están en
//! `.dbeaver/data-sources.json`; los usuarios y las contraseñas, en
//! `credentials-config.json`, cifrado con una clave que es igual en todas las
//! instalaciones; y `project-metadata.json` dice de qué conexión es cada consulta.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
};

use aws_lc_rs::{
    cipher::{AES_128, DecryptionContext, PaddedBlockDecryptingKey, UnboundCipherKey},
    iv::FixedLength,
};
use dbv_core::{
    connector::{Secret, Target, Tunnel, TunnelAuth},
    migrate::{Found, FoundConnection, OtherApp, Script},
    profile::{Color, StorageError},
};
use percent_encoding::percent_decode_str;
use serde_json::{Map, Value};

/// La de `BaseProjectImpl`, en el código de DBeaver.
const KEY: [u8; 16] = [
    0xba, 0xbb, 0x4a, 0x9f, 0x77, 0x4a, 0xb8, 0x53, 0xc9, 0x6c, 0x2d, 0x65, 0x3d, 0xfe, 0x54, 0x4a,
];

const SETTINGS: &str = ".dbeaver";

const SSH: &str = "ssh_tunnel";

/// Usuario y contraseña de cada conexión y de cada uno de sus túneles.
type Credentials = HashMap<String, HashMap<String, HashMap<String, String>>>;

pub struct DBeaver;

impl OtherApp for DBeaver {
    fn locate(&self) -> Option<PathBuf> {
        let user = directories::BaseDirs::new()?;
        let data = match cfg!(target_os = "macos") {
            true => user.home_dir().join("Library"),
            false => user.data_dir().to_owned(),
        };
        let folder = data.join("DBeaverData");
        (!projects(&folder).is_empty()).then_some(folder)
    }

    fn read(&self, folder: &Path) -> Result<Found, StorageError> {
        let projects = projects(folder);
        if projects.is_empty() {
            let message = "En esa carpeta no hay datos de DBeaver. Suelen estar en \
                           «DBeaverData», dentro de Biblioteca.";
            return Err(StorageError(message.into()));
        }
        let mut found = Found {
            source: folder.to_owned(),
            ..Found::default()
        };
        let several = projects.len() > 1;
        for project in &projects {
            let from = found.loose.len();
            read_project(project, &mut found);
            if several {
                let name = file_name(project);
                for script in &mut found.loose[from..] {
                    script.path = format!("{name}/{}", script.path);
                }
            }
        }
        Ok(found)
    }
}

/// Los proyectos que hay en una carpeta, que puede ser uno de ellos, un espacio de
/// trabajo o la que los contiene.
fn projects(folder: &Path) -> Vec<PathBuf> {
    let is_project = |path: &Path| path.join(SETTINGS).join("data-sources.json").is_file();
    if is_project(folder) {
        return vec![folder.to_owned()];
    }
    let mut inside = folders(folder);
    inside.retain(|path| is_project(path));
    if inside.is_empty() {
        // El número es la versión del espacio de trabajo: vale el último que se usó.
        let mut workspaces = folders(folder);
        workspaces.retain(|path| file_name(path).starts_with("workspace"));
        for workspace in workspaces.iter().rev() {
            inside = folders(workspace);
            inside.retain(|path| is_project(path));
            if !inside.is_empty() {
                break;
            }
        }
    }
    inside
}

/// Por orden de nombre.
fn folders(path: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(path).into_iter().flatten().flatten();
    let mut folders: Vec<_> = entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    folders.sort();
    folders
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

fn read_project(project: &Path, found: &mut Found) {
    let settings = project.join(SETTINGS);
    let mut ids = HashMap::new();
    for (config, credentials) in configurations(&settings) {
        let sources = match read_json(&settings.join(&config)) {
            Ok(sources) => sources,
            Err(reason) => {
                let message = format!("No se pudo leer «{config}» de DBeaver. {reason}");
                found.problems.push(message);
                continue;
            }
        };
        let credentials = match read_credentials(&settings.join(&credentials)) {
            Ok(credentials) => credentials,
            Err(reason) => {
                found.problems.push(format!(
                    "No se pudieron leer los usuarios y las contraseñas de DBeaver. {reason}"
                ));
                Credentials::default()
            }
        };
        for (id, source) in object(&sources, "connections").into_iter().flatten() {
            let engine = match text(source, "provider").as_str() {
                "postgresql" => "postgres",
                "mysql" => "mysql",
                "redis" => "redis",
                // Sybase comparte el conector de DBeaver, pero es otro motor.
                "sqlserver" | "mssql" if !text(source, "driver").contains("sybase") => "sqlserver",
                other => {
                    let name = text(source, "name");
                    found.unsupported.push((name, engine_name(other)));
                    continue;
                }
            };
            ids.insert(id.clone(), found.connections.len());
            let reader = Reader {
                sources: &sources,
                credentials: &credentials,
                id,
                config: source.get("configuration").unwrap_or(&Value::Null),
                engine,
                warnings: Vec::new(),
            };
            found.connections.push(reader.read(source));
        }
    }

    let places = read_places(project, &settings);
    let mut scripts = Vec::new();
    find_scripts(project, &mut scripts);
    for path in scripts {
        let relative = path.strip_prefix(project).unwrap_or(&path);
        let parts = relative.iter().map(|part| part.to_string_lossy());
        let whole = parts.collect::<Vec<_>>().join("/");
        let text = match fs::read(&path).map(String::from_utf8) {
            Ok(Ok(text)) => text,
            Ok(Err(_)) => {
                let message = format!("«{whole}» no es un texto en UTF-8 y no se puede traer.");
                found.problems.push(message);
                continue;
            }
            Err(error) => {
                found
                    .problems
                    .push(format!("No se pudo leer «{whole}»: {error}"));
                continue;
            }
        };
        let place = fs::canonicalize(&path)
            .ok()
            .and_then(|path| places.get(&path));
        let (source, database) = place.cloned().unwrap_or_default();
        let source = ids.get(&source).copied();
        let database = match source.map(|index| found.connections[index].engine.as_str()) {
            Some("redis") => redis_database(&database),
            _ => database,
        };
        let script = Script {
            path: whole.strip_prefix("Scripts/").unwrap_or(&whole).to_owned(),
            text,
            database: Some(database).filter(|name| !name.is_empty()),
        };
        match source {
            Some(index) => found.connections[index].scripts.push(script),
            None => found.loose.push(script),
        }
    }
}

/// Los archivos de conexiones y el de credenciales de cada uno.
fn configurations(settings: &Path) -> Vec<(String, String)> {
    let entries = fs::read_dir(settings).into_iter().flatten().flatten();
    let mut names: Vec<_> = entries
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let suffix = name.strip_prefix("data-sources")?.strip_suffix(".json")?;
            let credentials = format!("credentials-config{suffix}.json");
            Some((name.clone(), credentials))
        })
        .collect();
    names.sort();
    names
}

fn read_json(path: &Path) -> Result<Value, String> {
    let data = fs::read(path).map_err(|error| error.to_string())?;
    // Las ediciones de pago pueden cifrar el proyecto entero.
    serde_json::from_slice(&data).map_err(|_| "Está cifrado o dañado.".into())
}

fn read_credentials(path: &Path) -> Result<Credentials, String> {
    let data = match fs::read(path) {
        Ok(data) => data,
        // Ninguna conexión tiene usuario.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Credentials::default());
        }
        Err(error) => return Err(error.to_string()),
    };
    let unreadable = "Puede que el proyecto tenga su propia contraseña.";
    let plain = decrypt(&data).ok_or(unreadable)?;
    serde_json::from_slice(&plain).map_err(|_| unreadable.into())
}

/// AES-128 en modo CBC, con el vector inicial delante.
fn decrypt(data: &[u8]) -> Option<Vec<u8>> {
    let (iv, data) = data.split_first_chunk::<16>()?;
    let key = UnboundCipherKey::new(&AES_128, &KEY).ok()?;
    let key = PaddedBlockDecryptingKey::cbc_pkcs7(key).ok()?;
    let context = DecryptionContext::Iv128(FixedLength::from(iv));
    let mut data = data.to_vec();
    Some(key.decrypt(&mut data, context).ok()?.to_vec())
}

/// La conexión y la base de datos de cada consulta. Las rutas son las del disco:
/// macOS puede escribir las tildes de otra forma.
fn read_places(project: &Path, settings: &Path) -> HashMap<PathBuf, (String, String)> {
    let metadata = read_json(&settings.join("project-metadata.json")).unwrap_or_default();
    let resources = object(&metadata, "resources").into_iter().flatten();
    resources
        .filter_map(|(path, resource)| {
            let path = fs::canonicalize(project.join(path)).ok()?;
            let source = text(resource, "default-datasource");
            Some((path, (source, text(resource, "default-catalog"))))
        })
        .collect()
}

fn find_scripts(folder: &Path, scripts: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut entries: Vec<_> = entries.collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        // No se siguen los enlaces: podrían dar vueltas.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if kind.is_dir() {
            find_scripts(&entry.path(), scripts);
        } else if kind.is_file() && name.ends_with(".sql") {
            scripts.push(entry.path());
        }
    }
}

/// Una conexión y lo que hace falta para entenderla.
struct Reader<'a> {
    sources: &'a Value,
    credentials: &'a Credentials,
    id: &'a str,
    config: &'a Value,
    engine: &'static str,
    warnings: Vec<String>,
}

impl Reader<'_> {
    fn read(mut self, source: &Value) -> FoundConnection {
        let config = self.config;
        let url = Address::read(&text(config, "url"));
        let (mut host, mut port) = (text(config, "host"), text(config, "port"));
        let mut database = text(config, "database");
        let by_url = host.is_empty();
        if by_url {
            // Se escribió la dirección en vez de los campos.
            (host, port, database) = (url.host, url.port, url.database);
        }
        let usual = match self.engine {
            "mysql" => 3306,
            "redis" => 6379,
            "sqlserver" => 1433,
            _ => 5432,
        };
        let pick = |saved: String, plain: String, url: String| {
            let all = [saved, plain, url].into_iter();
            all.into_iter()
                .find(|text| !text.is_empty())
                .unwrap_or_default()
        };
        let saved = |name| self.credential(self.id, "#connection", name);
        let mut user = pick(saved("user"), text(config, "user"), url.user);
        let password = pick(saved("password"), text(config, "password"), url.password);
        if self.is_redis() {
            if user.is_empty() && !password.is_empty() {
                // Con solo una contraseña, es la de este usuario.
                user = "default".into();
            }
            self.check_servers(&host);
        } else if self.is_sqlserver() && self.uses_other_login() {
            self.warn(
                "Entra con una cuenta de Windows o de Microsoft, y Ferroquery solo admite el \
                 usuario y la contraseña de SQL Server.",
            );
        } else if user.is_empty() {
            self.warn("No tiene usuario: edítala para escribirlo.");
        }
        if self.is_sqlserver() && host.contains('\\') && port.is_empty() {
            self.warn("Usa una instancia con nombre: escribe su puerto al editarla.");
        }
        let mut target = Target {
            port: port.parse().unwrap_or(usual),
            user,
            host,
            database,
            ..Target::default()
        };

        let (tls, authority) = self.tls();
        target.options.insert("tls".into(), tls.into());
        if let Some(authority) = authority.filter(|_| tls == "verify-full") {
            target.options.insert("tls_ca".into(), authority);
        }
        let others = value(
            config,
            "provider-properties",
            "@dbeaver-show-non-default-db@",
        );
        // DBeaver siempre enseña todas las de SQL Server.
        let all = self.is_redis() || self.is_sqlserver();
        if all || self.engine == "postgres" && others == "true" {
            let option = Target::ALL_DATABASES.into();
            target.options.insert(option, "true".into());
        }
        let tunnel = self.tunnel();
        let secret = tunnel.as_ref().and_then(|(_, secret)| secret.clone());
        target.tunnel = tunnel.map(|(tunnel, _)| tunnel);
        self.check_handlers();

        let name = match text(source, "name") {
            name if name.is_empty() => target.host.clone(),
            name => name,
        };
        FoundConnection {
            name,
            engine: self.engine.into(),
            production: text(config, "type") == "prod",
            color: color(&text(config, "color")),
            password: (!password.is_empty()).then(|| Secret::new(password)),
            tunnel: secret,
            target,
            scripts: Vec::new(),
            warnings: self.warnings,
        }
    }

    fn is_redis(&self) -> bool {
        self.engine == "redis"
    }

    fn is_sqlserver(&self) -> bool {
        self.engine == "sqlserver"
    }

    fn uses_other_login(&self) -> bool {
        let model = text(self.config, "auth-model");
        let windows = value(self.config, "provider-properties", "windows_auth");
        let integrated = self.option("integratedsecurity");
        windows == "true"
            || integrated.as_deref() == Some("true")
            || !matches!(model.as_str(), "" | "native" | "sqlserver_database")
    }

    /// Una opción del conector de SQL Server, esté donde esté. `name` va en minúsculas.
    fn option(&self, name: &str) -> Option<String> {
        let handlers = self.handlers();
        let secure = handlers.iter().filter(|(id, _)| id.ends_with("_ssl"));
        let secure = secure.filter_map(|(_, handler)| object(handler, "properties"));
        let groups = ["properties", "provider-properties"];
        let groups = groups.iter().filter_map(|group| object(self.config, group));
        // DBeaver también la llama `sslTrustServerCertificate`.
        let mut all = groups.chain(secure).flat_map(|group| {
            let same = |key: &String| key.to_lowercase().trim_start_matches("ssl") == name;
            group
                .keys()
                .filter(move |key| same(key))
                .map(|key| text_in(group, key))
        });
        let written = || Address::read(&text(self.config, "url")).option(name);
        all.find(|value| !value.is_empty())
            .or_else(written)
            .map(|value| value.to_lowercase())
    }

    /// Redis puede estar repartido entre varios servidores. Cómo lo guarda DBeaver no está
    /// documentado, así que solo se avisa.
    fn check_servers(&mut self, host: &str) {
        let groups = ["properties", "provider-properties"];
        let values = groups.iter().filter_map(|group| object(self.config, group));
        let mut values = values.flatten().filter_map(|(_, value)| value.as_str());
        let several = values.any(|value| {
            let value = value.to_lowercase();
            value.contains("sentinel") || value.contains("cluster")
        });
        if several || host.contains(',') {
            self.warn("Usa Sentinel o Cluster: revisa los servidores al editarla.");
        }
    }

    fn warn(&mut self, message: &str) {
        self.warnings.push(message.into());
    }

    fn credential(&self, top: &str, node: &str, name: &str) -> String {
        let found = self.credentials.get(top);
        let found = found.and_then(|nodes| nodes.get(node)?.get(name));
        found.cloned().unwrap_or_default()
    }

    /// Túneles, cifrado y demás que están en uso. Lo que no tenga la conexión se toma de
    /// su perfil de red.
    fn handlers(&self) -> BTreeMap<&str, &Value> {
        let profile = object(self.sources, "network-profiles")
            .and_then(|profiles| profiles.get(&text(self.config, "config-profile")));
        let handlers = [profile, Some(self.config)].into_iter().flatten();
        handlers
            .filter_map(|owner| object(owner, "handlers"))
            .flatten()
            .filter(|(_, handler)| text(handler, "enabled") == "true")
            .map(|(id, handler)| (id.as_str(), handler))
            .collect()
    }

    fn handler(&self, id: &str) -> Option<&Value> {
        self.handlers().get(id).copied()
    }

    fn check_handlers(&mut self) {
        let known = |id: &str| id == SSH || id.ends_with("_ssl");
        if self.handlers().keys().any(|id| !known(id)) {
            self.warn("Usa un proxy, que Ferroquery todavía no admite.");
        }
    }

    /// El modo de cifrado y el archivo de la autoridad.
    fn tls(&mut self) -> (&'static str, Option<String>) {
        // Cada motor tiene el suyo, como `mysql_ssl`.
        let found = self.handlers().into_iter();
        let (id, handler) = found
            .filter(|(id, _)| id.ends_with("_ssl"))
            .map(|(id, handler)| (id.to_owned(), Some(handler)))
            .next()
            .unwrap_or_default();
        let property = |name: &str| {
            handler.map_or_else(String::new, |handler| value(handler, "properties", name))
        };
        let pick = |names: &[&str]| {
            let values = names.iter().map(|name| property(name));
            values.into_iter().find(|value| !value.is_empty())
        };
        let authority = pick(&["ssl.ca.cert", "rootCert"]);
        let client = pick(&["ssl.client.cert", "clientCert"]).is_some();
        let stored = handler.is_some()
            && !self
                .credential(self.id, &format!("network/{id}"), "ssl.ca.cert.value")
                .is_empty();
        let secure = self.is_redis() && Address::read(&text(self.config, "url")).secure;
        let mode = if self.is_sqlserver() {
            let is = |name, expected| self.option(name).as_deref() == Some(expected);
            // Sin decir nada, el conector de Microsoft cifra y comprueba el certificado.
            match () {
                () if is("encrypt", "false") || is("encrypt", "optional") => "disable",
                () if is("trustservercertificate", "true") => "require",
                () => "verify-full",
            }
        } else if self.engine != "postgres" {
            match (handler, property("ssl.verify.server").as_str()) {
                (None, _) if secure => "verify-full",
                (None, _) => "disable",
                (Some(_), "false") => "require",
                (Some(_), _) => "verify-full",
            }
        } else {
            let mode = match property("sslMode") {
                mode if mode.is_empty() => value(self.config, "properties", "sslmode"),
                mode => mode,
            };
            match mode.as_str() {
                "disable" => "disable",
                "require" => "require",
                "verify-ca" | "verify-full" => "verify-full",
                // Sin decir nada, DBeaver cifra si el servidor lo admite.
                _ => "prefer",
            }
        };
        if client {
            self.warn("Usa un certificado de cliente, que Ferroquery todavía no admite.");
        }
        if stored && authority.is_none() {
            self.warn(
                "El certificado de la autoridad está dentro de DBeaver: \
                 indica su archivo al editarla.",
            );
        }
        (mode, authority)
    }

    /// El servidor SSH y su contraseña, si está guardada.
    fn tunnel(&mut self) -> Option<(Tunnel, Option<Secret>)> {
        let handler = self.handler(SSH)?;
        let property = |name: &str| value(handler, "properties", name);
        let credential = |name: &str| {
            let own = self.credential(self.id, &format!("network/{SSH}"), name);
            if !own.is_empty() {
                return own;
            }
            let profile = text(self.config, "config-profile");
            let node = format!("network/{SSH}/profile/{profile}");
            match self.credential(&format!("profile:{profile}"), &node, name) {
                found if found.is_empty() => text(handler, name),
                found => found,
            }
        };
        let (user, password) = (credential("user"), credential("password"));
        let key = property("keyPath");
        let auth = match property("authType").as_str() {
            "AGENT" => TunnelAuth::Agent,
            "PUBLIC_KEY" => TunnelAuth::Key(PathBuf::from(&key)),
            _ => TunnelAuth::Password,
        };
        let is_key = matches!(auth, TunnelAuth::Key(_));
        // Una clave puede no tener contraseña.
        let secret = (is_key || !password.is_empty()).then(|| Secret::new(password));
        let tunnel = Tunnel {
            host: property("host"),
            port: property("port").parse().unwrap_or(22),
            auth,
            known_hosts: None,
            user,
        };
        let jumps = property("jumpServer0.enabled") == "true";
        if tunnel.user.is_empty() {
            self.warn("Falta el usuario del servidor SSH: edítala para escribirlo.");
        }
        if is_key && key.is_empty() {
            self.warn("La clave de SSH está dentro de DBeaver: indica su archivo al editarla.");
        }
        if jumps {
            self.warn("Pasa por varios servidores SSH, y Ferroquery solo admite uno.");
        }
        Some((tunnel, secret))
    }
}

fn object<'a>(value: &'a Value, name: &str) -> Option<&'a Map<String, Value>> {
    value.get(name)?.as_object()
}

/// DBeaver escribe algunos números y casillas como texto.
fn text(value: &Value, name: &str) -> String {
    value.get(name).map_or_else(String::new, plain)
}

fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => String::new(),
    }
}

fn text_in(group: &Map<String, Value>, name: &str) -> String {
    group.get(name).map_or_else(String::new, plain)
}

fn value(owner: &Value, group: &str, name: &str) -> String {
    owner
        .get(group)
        .map_or_else(String::new, |group| text(group, name))
}

/// Lo que dice `jdbc:motor://usuario:contraseña@servidor:puerto/base?opciones`. En SQL
/// Server todo lo que no es el servidor va en las opciones: `;databaseName=ventas`.
#[derive(Default)]
struct Address {
    /// Cifrada: el motor es `rediss`.
    secure: bool,
    user: String,
    password: String,
    host: String,
    port: String,
    database: String,
    /// Las que van detrás de un punto y coma, con el nombre en minúsculas.
    options: Vec<(String, String)>,
}

impl Address {
    fn option(&self, name: &str) -> Option<String> {
        let mut options = self.options.iter();
        options
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    }

    fn read(url: &str) -> Self {
        let Some((scheme, rest)) = url.split_once("://") else {
            return Self::default();
        };
        let options: Vec<_> = rest
            .split(';')
            .skip(1)
            .filter_map(|option| {
                let (name, value) = option.split_once('=')?;
                let value = value.trim().trim_start_matches('{').trim_end_matches('}');
                Some((name.trim().to_lowercase(), value.to_owned()))
            })
            .collect();
        let named = |names: &[&str]| {
            let found = options
                .iter()
                .find(|(name, _)| names.contains(&name.as_str()));
            found.map(|(_, value)| value.clone()).unwrap_or_default()
        };
        let rest = rest.split(['?', ';']).next().unwrap_or_default();
        let (server, database) = rest.split_once('/').unwrap_or((rest, ""));
        let (login, server) = server.rsplit_once('@').unwrap_or(("", server));
        let (user, password) = login.split_once(':').unwrap_or((login, ""));
        let (host, port) = match server.rsplit_once(':') {
            // En una dirección IPv6 los dos puntos van entre corchetes.
            Some((host, port)) if !port.ends_with(']') => (host, port),
            _ => (server, ""),
        };
        let decode = |text: &str| percent_decode_str(text).decode_utf8_lossy().into_owned();
        Self {
            secure: scheme.ends_with("rediss"),
            user: match user {
                "" => named(&["user", "username"]),
                user => decode(user),
            },
            password: match password {
                "" => named(&["password"]),
                password => decode(password),
            },
            host: host.trim_matches(['[', ']']).into(),
            port: port.into(),
            database: match database {
                "" => named(&["databasename", "database"]),
                database => database.into(),
            },
            options,
        }
    }
}

/// En Redis las bases de datos son números, y se enseñan como `db3`.
fn redis_database(name: &str) -> String {
    match name.strip_prefix("db").unwrap_or(name).parse::<u32>() {
        Ok(number) => format!("db{number}"),
        Err(_) => String::new(),
    }
}

fn engine_name(provider: &str) -> String {
    let name = match provider {
        "sqlserver" | "mssql" => "Sybase",
        "sqlite" => "SQLite",
        "mongodb" => "MongoDB",
        "oracle" => "Oracle",
        "generic" | "" => "otro motor",
        other => other,
    };
    name.to_owned()
}

/// El más parecido a uno escrito como `255,0,0` o `#ff0000`.
fn color(text: &str) -> Option<Color> {
    let parts: Vec<u8> = match text.strip_prefix('#') {
        Some(hex) if hex.len() == 6 && hex.is_ascii() => (0..3)
            .map(|index| u8::from_str_radix(&hex[index * 2..][..2], 16))
            .collect::<Result<_, _>>()
            .ok()?,
        _ => text
            .split(',')
            .map(|part| part.trim().parse())
            .collect::<Result<_, _>>()
            .ok()?,
    };
    let [red, green, blue] = <[u8; 3]>::try_from(parts).ok()?.map(f32::from);
    let (high, low) = (red.max(green).max(blue), red.min(green).min(blue));
    let range = high - low;
    if range < 12. {
        // Blanco, negro y grises.
        return Some(Color::Gray);
    }
    let hue = if high == red {
        60. * ((green - blue) / range).rem_euclid(6.)
    } else if high == green {
        60. * ((blue - red) / range + 2.)
    } else {
        60. * ((red - green) / range + 4.)
    };
    Some(match hue {
        ..15. => Color::Red,
        ..42. => Color::Orange,
        ..70. => Color::Yellow,
        ..160. => Color::Green,
        ..195. => Color::Teal,
        ..250. => Color::Blue,
        ..290. => Color::Purple,
        ..345. => Color::Pink,
        _ => Color::Red,
    })
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::cipher::PaddedBlockEncryptingKey;
    use serde_json::json;

    use super::*;

    fn encrypt(plain: &Value) -> Vec<u8> {
        let key = UnboundCipherKey::new(&AES_128, &KEY).unwrap();
        let key = PaddedBlockEncryptingKey::cbc_pkcs7(key).unwrap();
        let mut data = plain.to_string().into_bytes();
        let context = key.encrypt(&mut data).unwrap();
        let DecryptionContext::Iv128(iv) = context else {
            panic!("otro modo");
        };
        [iv.as_ref().as_slice(), &data].concat()
    }

    struct Folder(tempfile::TempDir);

    impl Folder {
        fn new(sources: &Value, credentials: &Value) -> Self {
            let folder = Self(tempfile::tempdir().unwrap());
            folder.write(".dbeaver/data-sources.json", sources.to_string());
            folder.write(".dbeaver/credentials-config.json", encrypt(credentials));
            folder
        }

        fn write(&self, path: &str, data: impl AsRef<[u8]>) {
            let path = self.0.path().join("workspace6/General").join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }

        fn read(&self) -> Found {
            DBeaver.read(self.0.path()).unwrap()
        }
    }

    fn one(provider: &str, config: Value, credentials: Value) -> FoundConnection {
        let source = json!({"provider": provider, "name": "uno", "configuration": config});
        let sources = json!({"connections": {"id": source}});
        let folder = Folder::new(&sources, &json!({"id": credentials}));
        folder.read().connections.remove(0)
    }

    /// Cifrado con OpenSSL, para no depender de la misma librería en los dos sentidos.
    #[test]
    fn credentials_written_by_others_are_read() {
        let data = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f, 0xe9, 0xc0, 0x3c, 0x3e, 0x9c, 0xa9, 0x24, 0xf9, 0x4f, 0x06, 0xaf, 0x4d,
            0xe0, 0x3e, 0xe4, 0x91, 0x5b, 0x8d, 0x74, 0x17, 0xa1, 0x11, 0xdb, 0x88, 0x2a, 0xbf,
            0xd5, 0x76, 0x65, 0x8a, 0x42, 0xfe,
        ];
        assert_eq!(decrypt(&data).unwrap(), br##"{"a":{"#connection":{}}}"##);
        assert_eq!(decrypt(&data[..20]), None);
        assert_eq!(decrypt(b"{}"), None);
    }

    #[test]
    fn connections_come_with_their_passwords_and_scripts() {
        let source = |provider: &str, name: &str| {
            json!({"provider": provider, "name": name, "save-password": true, "configuration": {
                "host": "db.ejemplo.es", "port": "5433", "database": "postgres", "type": "prod",
                "color": "255,220,220",
                "provider-properties": {"@dbeaver-show-non-default-db@": "true"},
            }})
        };
        let sources = json!({"folders": {}, "connections": {
            "pg-1": source("postgresql", "Ventas"),
            "ms-1": source("oracle", "Nóminas"),
        }});
        let credentials = json!({"pg-1": {"#connection": {"user": "ana", "password": "clave"}}});
        let folder = Folder::new(&sources, &credentials);
        let place =
            |id: &str, name: &str| json!({"default-datasource": id, "default-catalog": name});
        let metadata = json!({"resources": {
            "Scripts/informes/año.sql": place("pg-1", "tienda"),
            "Scripts/sueldos.sql": place("ms-1", "rrhh"),
        }});
        folder.write(".dbeaver/project-metadata.json", metadata.to_string());
        folder.write("Scripts/informes/año.sql", "select 1");
        folder.write("Scripts/sueldos.sql", "select 2");
        folder.write("Scripts/suelto.SQL", "select 3");
        folder.write("Scripts/roto.sql", [0xff, 0xfe]);
        folder.write("Scripts/notas.txt", "no");

        let found = folder.read();
        assert_eq!(found.connections.len(), 1);
        let ventas = &found.connections[0];
        assert_eq!(
            (ventas.name.as_str(), ventas.engine.as_str()),
            ("Ventas", "postgres")
        );
        assert_eq!(ventas.target.user, "ana");
        assert_eq!(
            (ventas.target.host.as_str(), ventas.target.port),
            ("db.ejemplo.es", 5433)
        );
        assert!(ventas.target.shows_all_databases() && ventas.production);
        assert_eq!(ventas.target.options["tls"], "prefer");
        assert_eq!(ventas.color, Some(Color::Red));
        assert_eq!(ventas.password.as_ref().unwrap().expose(), "clave");
        let script = Script {
            path: "informes/año.sql".into(),
            text: "select 1".into(),
            database: Some("tienda".into()),
        };
        assert_eq!(ventas.scripts, [script]);
        assert!(ventas.warnings.is_empty());
        assert_eq!(found.unsupported, [("Nóminas".into(), "Oracle".into())]);
        let loose: Vec<_> = found.loose.iter().map(|script| &*script.path).collect();
        assert_eq!(loose, ["sueldos.sql", "suelto.SQL"]);
        assert!(found.problems.len() == 1 && found.problems[0].contains("roto.sql"));

        // Vale cualquiera de las carpetas.
        for inside in ["workspace6", "workspace6/General"] {
            let found = DBeaver.read(&folder.0.path().join(inside)).unwrap();
            assert_eq!(found.connections.len(), 1);
        }
        let other = tempfile::tempdir().unwrap();
        assert!(DBeaver.read(other.path()).is_err());
    }

    #[test]
    fn connections_survive_unreadable_credentials() {
        let source = json!({"provider": "mysql", "name": "uno", "configuration": {"host": "h"}});
        let folder = Folder::new(&json!({"connections": {"id": source}}), &json!({}));
        folder.write(
            ".dbeaver/credentials-config.json",
            "otra clave, otro cifrado",
        );
        let found = folder.read();
        assert_eq!(found.connections[0].target.port, 3306);
        assert!(found.connections[0].password.is_none());
        assert!(!found.connections[0].warnings.is_empty());
        assert_eq!(found.problems.len(), 1);
    }

    #[test]
    fn encryption_is_the_same_as_in_dbeaver() {
        let tls = |provider: &str, config: Value| {
            let found = one(provider, config, json!({}));
            let option = |name: &str| found.target.options.get(name).cloned();
            (option("tls").unwrap(), option("tls_ca"))
        };
        let pg = |properties: Value| {
            let handler = json!({"enabled": true, "properties": properties});
            tls(
                "postgresql",
                json!({"host": "h", "handlers": {"postgre_ssl": handler}}),
            )
        };
        assert_eq!(pg(json!({})), ("prefer".into(), None));
        assert_eq!(pg(json!({"sslMode": "require"})), ("require".into(), None));
        let checked = json!({"sslMode": "verify-ca", "ssl.ca.cert": "/ca.pem"});
        assert_eq!(pg(checked), ("verify-full".into(), Some("/ca.pem".into())));
        let property = json!({"host": "h", "properties": {"sslmode": "disable"}});
        assert_eq!(tls("postgresql", property).0, "disable");

        let my = |enabled: bool, verify: &str| {
            let properties = json!({"ssl.verify.server": verify});
            let handler = json!({"enabled": enabled, "properties": properties});
            tls(
                "mysql",
                json!({"host": "h", "handlers": {"mysql_ssl": handler}}),
            )
            .0
        };
        assert_eq!(my(false, "true"), "disable");
        assert_eq!(my(true, "false"), "require");
        assert_eq!(my(true, "true"), "verify-full");
    }

    #[test]
    fn tunnels_come_with_the_connection() {
        let config = |properties: Value| {
            let handler = json!({"enabled": true, "save-password": true, "properties": properties});
            json!({"host": "h", "handlers": {"ssh_tunnel": handler}})
        };
        let credentials = json!({"network/ssh_tunnel": {"user": "ana", "password": "paso"}});
        let found = one(
            "postgresql",
            config(json!({"host": "salto", "port": 2222, "authType": "PASSWORD"})),
            credentials,
        );
        let tunnel = found.target.tunnel.unwrap();
        assert_eq!((tunnel.host.as_str(), tunnel.port), ("salto", 2222));
        assert_eq!(
            (tunnel.user.as_str(), tunnel.auth),
            ("ana", TunnelAuth::Password)
        );
        assert_eq!(found.tunnel.unwrap().expose(), "paso");

        let key = json!({"host": "salto", "authType": "PUBLIC_KEY", "keyPath": "/clave",
                         "jumpServer0.enabled": true});
        let found = one("mysql", config(key), json!({}));
        let tunnel = found.target.tunnel.unwrap();
        assert_eq!(
            (tunnel.port, tunnel.auth),
            (22, TunnelAuth::Key("/clave".into()))
        );
        assert_eq!(found.tunnel.unwrap().expose(), "");
        assert!(
            found
                .warnings
                .iter()
                .any(|warning| warning.contains("varios"))
        );
    }

    #[test]
    fn shared_network_profiles_are_followed() {
        let handler =
            json!({"enabled": true, "properties": {"host": "salto", "authType": "AGENT"}});
        let sources = json!({
            "network-profiles": {"oficina": {"handlers": {"ssh_tunnel": handler}}},
            "connections": {"id": {"provider": "mysql", "name": "uno",
                "configuration": {"host": "h", "config-profile": "oficina"}}},
        });
        let node = json!({"network/ssh_tunnel/profile/oficina": {"user": "ana"}});
        let found = Folder::new(&sources, &json!({"profile:oficina": node})).read();
        let tunnel = found.connections[0].target.tunnel.as_ref().unwrap();
        assert_eq!(
            (tunnel.user.as_str(), &tunnel.auth),
            ("ana", &TunnelAuth::Agent)
        );
    }

    #[test]
    fn redis_connections_come_too() {
        let source =
            |config: Value| json!({"provider": "redis", "name": "", "configuration": config});
        let secured = json!({"enabled": true, "properties": {"ssl.verify.server": "false"}});
        let sources = json!({"connections": {
            "a": source(json!({"host": "h", "database": "2", "handlers": {"redis_ssl": secured}})),
            "b": source(json!({"configurationType": "URL", "url": "jdbc:rediss://:cl%40ve@h:6380/3"})),
            "c": source(json!({"host": "h", "properties": {"deployment": "SENTINEL"}})),
        }});
        let credentials = json!({"a": {"#connection": {"password": "clave"}}});
        let folder = Folder::new(&sources, &credentials);
        let place = json!({"default-datasource": "a", "default-catalog": "5"});
        let metadata = json!({"resources": {"Scripts/a.sql": place}});
        folder.write(".dbeaver/project-metadata.json", metadata.to_string());
        folder.write("Scripts/a.sql", "KEYS *");

        let found = folder.read();
        let [a, b, c] = &found.connections[..] else {
            panic!("{found:?}");
        };
        let shown = |found: &FoundConnection| {
            let target = found.target.clone();
            let password = found
                .password
                .as_ref()
                .map(|secret| secret.expose().to_owned());
            let tls = target.options["tls"].clone();
            (
                target.user,
                password.unwrap_or_default(),
                target.port,
                target.database,
                tls,
            )
        };
        let row = |user: &str, password: &str, port, database: &str, tls: &str| {
            (
                user.into(),
                password.into(),
                port,
                database.into(),
                tls.into(),
            )
        };
        assert_eq!(shown(a), row("default", "clave", 6379, "2", "require"));
        assert_eq!(shown(b), row("default", "cl@ve", 6380, "3", "verify-full"));
        assert_eq!(shown(c), row("", "", 6379, "", "disable"));
        assert!(a.warnings.is_empty() && b.warnings.is_empty());
        assert!(c.warnings[0].contains("Sentinel"));
        assert!(a.target.shows_all_databases());
        assert_eq!(a.scripts[0].database.as_deref(), Some("db5"));
    }

    #[test]
    fn sql_server_connections_come_too() {
        let option = |found: &FoundConnection, name: &str| found.target.options[name].clone();
        let login = || json!({"#connection": {"user": "ana", "password": "clave"}});
        let properties = json!({"trustServerCertificate": "true"});
        let config = json!({"host": "h", "port": "1444", "database": "rrhh",
                            "auth-model": "sqlserver_database", "properties": properties});
        let found = one("sqlserver", config, login());
        assert_eq!(
            (found.engine.as_str(), found.target.port),
            ("sqlserver", 1444)
        );
        assert_eq!(
            (&*found.target.user, &*found.target.database),
            ("ana", "rrhh")
        );
        assert_eq!(found.password.as_ref().unwrap().expose(), "clave");
        assert_eq!(option(&found, "tls"), "require");
        assert!(found.target.shows_all_databases() && found.warnings.is_empty());

        let url = "jdbc:sqlserver://h:1450;databaseName={rrhh};user=eva;encrypt=false";
        let found = one("mssql", json!({"url": url}), json!({}));
        assert_eq!((&*found.target.host, found.target.port), ("h", 1450));
        assert_eq!(
            (&*found.target.user, &*found.target.database),
            ("eva", "rrhh")
        );
        assert_eq!(option(&found, "tls"), "disable");

        let config = json!({"host": "h\\SQLEXPRESS", "auth-model": "sqlserver_windows"});
        let found = one("sqlserver", config, json!({}));
        assert_eq!(option(&found, "tls"), "verify-full");
        assert_eq!(found.target.port, 1433);
        let about = |word: &str| found.warnings.iter().any(|warning| warning.contains(word));
        assert!(about("Windows") && about("instancia"));

        let handler = json!({"enabled": true, "properties": {"sslTrustServerCertificate": true}});
        let config = json!({"host": "h", "handlers": {"sqlserver_ssl": handler}});
        assert_eq!(
            option(&one("sqlserver", config, json!({})), "tls"),
            "require"
        );
    }

    #[test]
    fn addresses_and_colors_are_understood() {
        let split = |url| {
            let address = Address::read(url);
            [address.host, address.port, address.database]
        };
        assert_eq!(split("jdbc:postgresql://h:5433/b?x=1"), ["h", "5433", "b"]);
        assert_eq!(split("jdbc:mysql://[::1]/b"), ["::1", "", "b"]);
        assert_eq!(split(""), ["", "", ""]);
        assert_eq!(color("#2468c9"), Some(Color::Blue));
        assert_eq!(color("200,255,200"), Some(Color::Green));
        assert_eq!(color("255,255,255"), Some(Color::Gray));
        assert_eq!(color(""), None);
        assert_eq!(color("1,2"), None);
    }
}
