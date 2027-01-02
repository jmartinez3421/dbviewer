//! Cambios de las claves y de lo que tienen dentro.
//!
//! Cada cambio comprueba antes que lo leído sigue igual: así nunca pisa lo que haya hecho
//! otro entretanto.

use dbv_core::{
    edit::{Change, Changer, NewValue, Table, TableColumn},
    value::{LogicalType, Value},
};
use dbv_rql::{
    commands::Family,
    write::{key, quoted, word},
};
use serde_json::Value as Json;

/// Ocupa el sitio de un elemento de una lista hasta que se borra: Redis no sabe borrar por
/// posición.
const GONE: &str = "__ferroquery_borrado__";

/// Cómo llama el servidor al tipo de un documento JSON.
const RAW_JSON: &str = "ReJSON-RL";

pub(crate) struct RedisChanges;

/// Distingue de dónde sale un resultado. Empieza por un carácter que no se puede confundir
/// con una ruta del árbol.
pub(crate) fn mark(family: Family) -> &'static str {
    match family {
        Family::String => "\0string",
        Family::Hash => "\0hash",
        Family::List => "\0list",
        Family::Set => "\0set",
        Family::SortedSet => "\0zset",
        Family::Stream => "\0stream",
        Family::Json => "\0json",
        Family::Other => "\0keys",
    }
}

const FAMILIES: [Family; 8] = [
    Family::String,
    Family::Hash,
    Family::List,
    Family::Set,
    Family::SortedSet,
    Family::Stream,
    Family::Json,
    Family::Other,
];

pub(crate) fn marked(mark_of: &str) -> Option<Family> {
    FAMILIES.into_iter().find(|family| mark(*family) == mark_of)
}

/// El tipo que da `TYPE`, como se enseña.
pub(crate) fn shown_type(raw: &str) -> &str {
    if raw == RAW_JSON { "json" } else { raw }
}

fn raw_type(shown: &str) -> &str {
    if shown == "json" { RAW_JSON } else { shown }
}

/// Las columnas con las que se ve una clave, o una lista de claves.
pub(crate) fn columns(family: Family) -> Vec<TableColumn> {
    use LogicalType::{Float, Integer, Json, Text};
    let all: &[(&str, &str, LogicalType)] = match family {
        Family::String => &[("valor", "string", Text)],
        Family::Json => &[("valor", "json", Json)],
        Family::Hash => &[("campo", "", Text), ("valor", "", Text)],
        Family::List => &[("posición", "", Integer), ("valor", "", Text)],
        Family::Set => &[("miembro", "", Text)],
        Family::SortedSet => &[("miembro", "", Text), ("puntuación", "", Float)],
        Family::Stream => &[("id", "", Text), ("campos", "", Json)],
        Family::Other => &[
            ("clave", "", Text),
            ("tipo", "", Text),
            ("caduca", "segundos", Integer),
            ("tamaño", "bytes o elementos", Integer),
            ("valor", "", Text),
        ],
    };
    all.iter()
        .map(|(name, native_type, logical_type)| TableColumn {
            id: format!("{}.{name}", mark(family)),
            name: (*name).to_owned(),
            native_type: (*native_type).to_owned(),
            logical_type: *logical_type,
            nullable: *name == "caduca",
            writable: !matches!(*name, "posición" | "tamaño"),
            numbered: false,
        })
        .collect()
}

/// La tabla que forma una clave, o las claves que encajan con un patrón.
pub(crate) fn table(family: Family, name: String) -> Table {
    Table {
        path: vec![name],
        columns: columns(family),
        keys: vec![match family {
            // Solo tiene una fila.
            Family::String | Family::Json => Vec::new(),
            Family::Other => vec![0, 1],
            _ => vec![0],
        }],
    }
}

fn family(column: &TableColumn) -> Option<Family> {
    marked(column.id.split_once('.')?.0)
}

/// Los bytes de un valor leído. `None` si no es un valor suelto.
fn bytes(value: &Value) -> Option<Vec<u8>> {
    Some(match value {
        Value::Text(text) | Value::Json(text) | Value::Decimal(text) => text.clone().into_bytes(),
        Value::Bytes(bytes) => bytes.clone(),
        Value::Int(number) => number.to_string().into_bytes(),
        Value::Float(number) => number.to_string().into_bytes(),
        _ => return None,
    })
}

fn hex(text: &str) -> Option<Vec<u8>> {
    let digits = text.trim().strip_prefix("0x")?.as_bytes();
    let digit = |byte: u8| char::from(byte).to_digit(16).map(|digit| digit as u8);
    let pair = |pair: &[u8]| match *pair {
        [high, low] => Some(digit(high)? << 4 | digit(low)?),
        _ => None,
    };
    digits.chunks(2).map(pair).collect()
}

/// Lo que tecleó el usuario, como se guarda. `None` si quita la caducidad.
fn typed(
    column: &TableColumn,
    before: Option<&Value>,
    value: &NewValue,
) -> Result<Option<Vec<u8>>, String> {
    let name = &column.name;
    let text = match value {
        NewValue::Null if column.nullable => return Ok(None),
        NewValue::Null => {
            return Err("En Redis no hay valores nulos. Puedes borrar la fila.".into());
        }
        NewValue::Default => return Err(format!("Falta «{name}».")),
        NewValue::Text(text) => text,
    };
    let trimmed = text.trim();
    let stream = family(column) == Some(Family::Stream);
    match before {
        Some(_) if stream => {
            return Err(
                "Una entrada de un stream no se puede cambiar: bórrala y añade otra.".into(),
            );
        }
        Some(Value::List(_) | Value::Document(_) | Value::Missing | Value::Large { .. }) => {
            return Err("Abre la clave para cambiar lo que tiene dentro.".into());
        }
        Some(Value::Bytes(_)) => {
            let bytes = hex(text).ok_or("Estos bytes se escriben en hexadecimal, como 0x48ff.")?;
            return Ok(Some(bytes));
        }
        Some(_) if name == "tipo" => {
            return Err("El tipo de una clave no se puede cambiar.".into());
        }
        _ => {}
    }
    let is_json =
        column.logical_type == LogicalType::Json || matches!(before, Some(Value::Json(_)));
    if is_json && let Err(error) = serde_json::from_str::<Json>(text) {
        return Err(format!("No es un JSON correcto: {error}."));
    }
    match column.logical_type {
        LogicalType::Integer => match trimmed.parse::<u64>() {
            Ok(seconds) if seconds > 0 => Ok(Some(seconds.to_string().into_bytes())),
            _ => Err(format!(
                "«{name}» son los segundos que le quedan: un número mayor que cero, o nulo si no \
                 caduca."
            )),
        },
        LogicalType::Float => match trimmed.parse::<f64>() {
            Ok(number) if !number.is_nan() => Ok(Some(trimmed.as_bytes().to_vec())),
            _ => Err(format!("«{name}» necesita un número.")),
        },
        _ => Ok(Some(text.clone().into_bytes())),
    }
}

/// Una orden que solo se hace si se cumplen unas condiciones.
struct Guarded {
    checks: Vec<String>,
    actions: Vec<String>,
}

impl Guarded {
    fn new() -> Self {
        Self {
            checks: Vec::new(),
            actions: Vec::new(),
        }
    }

    fn check(&mut self, order: String, expected: &str) {
        self.checks.push(format!("{order} = {expected}"));
    }

    fn act(&mut self, order: String) {
        self.actions.push(order);
    }

    fn write(self) -> String {
        let actions = self.actions.join(" THEN ");
        format!("IF {} THEN {actions}", self.checks.join(" AND "))
    }
}

/// Una clave, sin confundirla con las palabras de una condición.
fn key_word(name: &[u8]) -> String {
    let special = ["THEN", "AND", "="].iter();
    match special
        .clone()
        .any(|word| name.eq_ignore_ascii_case(word.as_bytes()))
    {
        true => quoted(name),
        false => word(name),
    }
}

/// El valor leído de una columna, como condición.
fn expected(value: Option<&Value>) -> Result<String, String> {
    match value {
        Some(Value::Null) => Ok("nil".into()),
        Some(value) => match bytes(value) {
            Some(bytes) => Ok(quoted(&bytes)),
            None => Err("No se puede comprobar si ese valor ha cambiado.".into()),
        },
        None => Err("No se puede buscar la fila.".into()),
    }
}

/// Lo que cambia en una fila, por columnas.
struct Row<'a> {
    table: &'a Table,
    before: Vec<&'a (usize, Value)>,
    after: &'a [(usize, NewValue)],
}

impl Row<'_> {
    fn read(&self, column: usize) -> Option<&Value> {
        let mut before = self.before.iter();
        before.find(|(at, _)| *at == column).map(|(_, value)| value)
    }

    /// El valor nuevo de una columna, si cambia.
    fn written(&self, column: usize) -> Result<Option<Option<Vec<u8>>>, String> {
        let Some((_, value)) = self.after.iter().find(|(at, _)| *at == column) else {
            return Ok(None);
        };
        let described = &self.table.columns[column];
        typed(described, self.read(column), value).map(Some)
    }

    /// Como [`Self::new`], para lo que no puede faltar.
    fn needed(&self, column: usize) -> Result<Vec<u8>, String> {
        let found = self.written(column)?.flatten();
        let name = &self.table.columns[column].name;
        found.ok_or_else(|| format!("Falta «{name}»."))
    }
}

impl Changer for RedisChanges {
    fn literal(
        &self,
        column: &TableColumn,
        before: Option<&Value>,
        value: &NewValue,
    ) -> Result<String, String> {
        // Al recorrer la tabla ya se ve si la clave existe.
        let before = before.filter(|value| **value != Value::Null);
        let typed = typed(column, before, value)?;
        Ok(typed.map_or_else(|| "nil".into(), |bytes| quoted(&bytes)))
    }

    fn statement(&self, table: &Table, change: &Change) -> Result<String, String> {
        let family = table.columns.first().and_then(family);
        let family = family.ok_or("No se sabe de qué clave es esta fila.")?;
        let name = key(table.path.last().map_or("", String::as_str));
        let row = |before, after| Row {
            table,
            before,
            after,
        };
        match change {
            Change::Insert { values } => {
                let row = row(Vec::new(), values);
                match family {
                    Family::Other => insert_key(&row),
                    family => insert(family, &key_word(&name), &row),
                }
            }
            Change::Update { key, before, after } => {
                let row = row(key.iter().chain(before).collect(), after);
                match family {
                    Family::Other => update_key(&row),
                    family => update(family, &key_word(&name), &row),
                }
            }
            Change::Delete { key, before } => {
                let row = row(key.iter().chain(before).collect(), &[]);
                match family {
                    Family::Other => delete_key(&row),
                    family => delete(family, &key_word(&name), &row),
                }
            }
        }
    }

    /// Borrar un elemento de una lista mueve los de detrás, y añadirlo no: los cambios van
    /// primero, después los borrados desde el final y por último los nuevos.
    fn rank(&self, table: &Table, change: &Change) -> i64 {
        if table.columns.first().and_then(family) != Some(Family::List) {
            return 0;
        }
        match change {
            Change::Update { .. } => i64::MIN,
            Change::Insert { .. } => i64::MAX,
            Change::Delete { key, .. } => match key.first() {
                Some((_, Value::Int(position))) => -position,
                _ => 0,
            },
        }
    }
}

fn insert(family: Family, key: &str, row: &Row<'_>) -> Result<String, String> {
    let mut order = Guarded::new();
    match family {
        Family::Hash => {
            let (field, value) = (quoted(&row.needed(0)?), quoted(&row.needed(1)?));
            order.check(format!("HEXISTS {key} {field}"), "0");
            order.act(format!("HSET {key} {field} {value}"));
        }
        Family::Set => {
            let member = quoted(&row.needed(0)?);
            order.check(format!("SISMEMBER {key} {member}"), "0");
            order.act(format!("SADD {key} {member}"));
        }
        Family::SortedSet => {
            let (member, score) = (quoted(&row.needed(0)?), word(&row.needed(1)?));
            order.check(format!("ZSCORE {key} {member}"), "nil");
            order.act(format!("ZADD {key} {score} {member}"));
        }
        Family::List => return Ok(format!("RPUSH {key} {}", quoted(&row.needed(1)?))),
        Family::Stream => {
            let id = row
                .written(0)?
                .flatten()
                .map_or_else(|| "*".into(), |id| word(&id));
            let fields: Json = serde_json::from_slice(&row.needed(1)?)
                .map_err(|error| format!("No es un JSON correcto: {error}."))?;
            return Ok(format!("XADD {key} {id} {}", fields_of(&fields)?));
        }
        Family::String | Family::Json | Family::Other => {
            return Err("Esta clave solo tiene un valor: no se le pueden añadir filas.".into());
        }
    }
    Ok(order.write())
}

fn update(family: Family, key: &str, row: &Row<'_>) -> Result<String, String> {
    let mut order = Guarded::new();
    let first = || expected(row.read(0));
    match family {
        Family::String | Family::Json => {
            let value = quoted(&row.needed(0)?);
            let (read, write) = match family {
                Family::Json => ("JSON.GET", format!("JSON.SET {key} $ {value}")),
                // Sin esto dejaría de caducar.
                _ => ("GET", format!("SET {key} {value} KEEPTTL")),
            };
            order.check(format!("{read} {key}"), &first()?);
            order.act(write);
        }
        Family::List => {
            let Some(Value::Int(position)) = row.read(0) else {
                return Err("No se puede buscar la fila.".into());
            };
            order.check(format!("LINDEX {key} {position}"), &expected(row.read(1))?);
            order.act(format!("LSET {key} {position} {}", quoted(&row.needed(1)?)));
        }
        Family::Hash | Family::SortedSet | Family::Set => {
            let old = first()?;
            let renamed = row.written(0)?.flatten().map(|name| quoted(&name));
            let other = match family {
                Family::Set => None,
                // Si solo cambia el nombre, el valor es el que había.
                _ => match row.written(1)?.flatten() {
                    Some(value) => Some(value),
                    None => row.read(1).and_then(bytes),
                },
            };
            let other = match (family, other) {
                (Family::Set, _) => String::new(),
                (_, Some(other)) => quoted(&other),
                (_, None) => return Err("No se puede leer lo que había.".into()),
            };
            let (read, remove) = match family {
                Family::Hash => ("HGET", "HDEL"),
                Family::SortedSet => ("ZSCORE", "ZREM"),
                _ => ("SISMEMBER", "SREM"),
            };
            let was = match (family, row.read(1)) {
                (Family::Set, _) => "1".into(),
                (_, before @ Some(_)) => expected(before)?,
                (_, None) => return Err("No se puede leer lo que había.".into()),
            };
            order.check(format!("{read} {key} {old}"), &was);
            let name = match &renamed {
                Some(name) => {
                    let nothing = if family == Family::Set { "0" } else { "nil" };
                    order.check(format!("{read} {key} {name}"), nothing);
                    order.act(format!("{remove} {key} {old}"));
                    name
                }
                None => &old,
            };
            order.act(match family {
                Family::Hash => format!("HSET {key} {name} {other}"),
                Family::SortedSet => format!("ZADD {key} {other} {name}"),
                _ => format!("SADD {key} {name}"),
            });
        }
        Family::Stream | Family::Other => {
            return Err(
                "Una entrada de un stream no se puede cambiar: bórrala y añade otra.".into(),
            );
        }
    }
    Ok(order.write())
}

fn delete(family: Family, key: &str, row: &Row<'_>) -> Result<String, String> {
    let mut order = Guarded::new();
    let (first, second) = (expected(row.read(0)), || expected(row.read(1)));
    let first = first?;
    match family {
        Family::String => {
            order.check(format!("GET {key}"), &first);
            order.act(format!("UNLINK {key}"));
        }
        Family::Json => {
            order.check(format!("JSON.GET {key}"), &first);
            order.act(format!("UNLINK {key}"));
        }
        Family::Hash => {
            order.check(format!("HGET {key} {first}"), &second()?);
            order.act(format!("HDEL {key} {first}"));
        }
        Family::SortedSet => {
            order.check(format!("ZSCORE {key} {first}"), &second()?);
            order.act(format!("ZREM {key} {first}"));
        }
        Family::List => {
            let Some(Value::Int(position)) = row.read(0) else {
                return Err("No se puede buscar la fila.".into());
            };
            order.check(format!("LINDEX {key} {position}"), &second()?);
            order.act(format!("LSET {key} {position} {GONE}"));
            order.act(format!("LREM {key} 1 {GONE}"));
        }
        Family::Set => {
            order.check(format!("SISMEMBER {key} {first}"), "1");
            order.act(format!("SREM {key} {first}"));
        }
        Family::Stream => return Ok(format!("XDEL {key} {first}")),
        Family::Other => return Err("No se puede buscar la fila.".into()),
    }
    Ok(order.write())
}

/// Clave y tipo de una fila de la lista de claves.
fn read_key(row: &Row<'_>) -> Result<(String, String), String> {
    let missing = || "No se puede buscar la clave.".to_owned();
    let name = row.read(0).and_then(bytes).ok_or_else(missing)?;
    let Some(Value::Text(kind)) = row.read(1) else {
        return Err("Esa clave ya no existía al leerla.".into());
    };
    Ok((key_word(&name), kind.clone()))
}

/// Comprueba que una clave guarda lo que se leyó. De las que tienen muchas cosas dentro solo
/// mira de qué tipo son.
fn check_key(order: &mut Guarded, key: &str, kind: &str, value: Option<&Value>) {
    match value {
        Some(value @ (Value::Text(_) | Value::Bytes(_))) if kind == "string" => {
            let value = quoted(&bytes(value).unwrap_or_default());
            order.check(format!("GET {key}"), &value);
        }
        Some(Value::Json(text)) if kind == "json" => {
            order.check(format!("JSON.GET {key}"), &quoted(text.as_bytes()));
        }
        _ => order.check(format!("TYPE {key}"), &word(raw_type(kind).as_bytes())),
    }
}

fn delete_key(row: &Row<'_>) -> Result<String, String> {
    let (key, kind) = read_key(row)?;
    let mut order = Guarded::new();
    check_key(&mut order, &key, &kind, row.read(4));
    order.act(format!("UNLINK {key}"));
    Ok(order.write())
}

fn update_key(row: &Row<'_>) -> Result<String, String> {
    let (key, kind) = read_key(row)?;
    let mut order = Guarded::new();
    let value = row.written(4)?.flatten();
    check_key(&mut order, &key, &kind, row.read(4));
    if let Some(value) = value {
        let value = quoted(&value);
        order.act(match kind.as_str() {
            "string" => format!("SET {key} {value} KEEPTTL"),
            "json" => format!("JSON.SET {key} $ {value}"),
            _ => return Err("Abre la clave para cambiar lo que tiene dentro.".into()),
        });
    }
    match row.written(2)? {
        None => {}
        Some(None) => order.act(format!("PERSIST {key}")),
        Some(Some(seconds)) => order.act(format!("EXPIRE {key} {}", word(&seconds))),
    }
    if let Some(name) = row.written(0)?.flatten() {
        let name = key_word(&name);
        order.check(format!("EXISTS {name}"), "0");
        order.act(format!("RENAME {key} {name}"));
    }
    Ok(order.write())
}

fn insert_key(row: &Row<'_>) -> Result<String, String> {
    let key = key_word(&row.needed(0)?);
    let value = row.needed(4)?;
    let kind = row.written(1)?.flatten();
    let kind = kind.map_or_else(
        || "string".into(),
        |kind| String::from_utf8_lossy(&kind).to_lowercase(),
    );
    let kind = kind.trim();
    let mut order = Guarded::new();
    order.check(format!("EXISTS {key}"), "0");
    let json = || {
        serde_json::from_slice::<Json>(&value)
            .map_err(|_| format!("El valor de una clave de tipo {kind} se escribe como JSON."))
    };
    let list = |json: Json| match json {
        Json::Array(items) if !items.is_empty() => Ok(items
            .iter()
            .map(|item| quoted(&plain(item)))
            .collect::<Vec<_>>()),
        _ => Err(format!(
            "Una clave de tipo {kind} necesita una lista con algo dentro: [\"a\", \"b\"]."
        )),
    };
    match kind {
        "string" => order.act(format!("SET {key} {}", quoted(&value))),
        "json" | "rejson-rl" => {
            json()?;
            order.act(format!("JSON.SET {key} $ {}", quoted(&value)));
        }
        "hash" => order.act(format!("HSET {key} {}", fields_of(&json()?)?)),
        "list" => order.act(format!("RPUSH {key} {}", list(json()?)?.join(" "))),
        "set" => order.act(format!("SADD {key} {}", list(json()?)?.join(" "))),
        "zset" => {
            let Json::Object(members) = json()? else {
                return Err("Escribe cada miembro con su puntuación: {\"ana\": 10}.".into());
            };
            let pairs = members.iter().map(|(member, score)| {
                let score = String::from_utf8_lossy(&plain(score)).into_owned();
                match score.parse::<f64>() {
                    Ok(number) if !number.is_nan() => {
                        Ok(format!("{score} {}", quoted(member.as_bytes())))
                    }
                    _ => Err(format!("La puntuación de «{member}» no es un número.")),
                }
            });
            let pairs = pairs.collect::<Result<Vec<_>, _>>()?;
            if pairs.is_empty() {
                return Err("Escribe cada miembro con su puntuación: {\"ana\": 10}.".into());
            }
            order.act(format!("ZADD {key} {}", pairs.join(" ")));
        }
        "stream" => {
            let entries = match json()? {
                Json::Array(entries) if !entries.is_empty() => entries,
                one @ Json::Object(_) => vec![one],
                _ => return Err("Escribe los campos de cada entrada: [{\"a\": \"1\"}].".into()),
            };
            for entry in entries {
                // Como se exportan: con su identificador y sus campos aparte.
                let (id, fields) = match (entry.get("id"), entry.get("campos")) {
                    (Some(id), Some(fields)) => (word(&plain(id)), fields),
                    _ => ("*".into(), &entry),
                };
                order.act(format!("XADD {key} {id} {}", fields_of(fields)?));
            }
        }
        other => {
            return Err(format!(
                "No se puede crear una clave de tipo «{other}». Los tipos son string, hash, list, \
                 set, zset, stream y json."
            ));
        }
    }
    if let Some(Some(seconds)) = row.written(2)? {
        order.act(format!("EXPIRE {key} {}", word(&seconds)));
    }
    Ok(order.write())
}

/// Un valor de JSON, como texto: las cadenas van sin comillas.
fn plain(json: &Json) -> Vec<u8> {
    match json {
        Json::String(text) => text.clone().into_bytes(),
        other => other.to_string().into_bytes(),
    }
}

/// Los campos de un objeto y sus valores, seguidos.
fn fields_of(json: &Json) -> Result<String, String> {
    match json {
        Json::Object(fields) if !fields.is_empty() => {
            let pairs = fields.iter().map(|(name, value)| {
                format!("{} {}", quoted(name.as_bytes()), quoted(&plain(value)))
            });
            Ok(pairs.collect::<Vec<_>>().join(" "))
        }
        _ => Err("Escribe los campos como un objeto: {\"nombre\": \"Ana\"}.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Value {
        Value::Text(text.into())
    }

    fn new(text: &str) -> NewValue {
        NewValue::Text(text.into())
    }

    fn written(family: Family, change: Change) -> Result<String, String> {
        let statement = RedisChanges.statement(&table(family, "k 1".into()), &change)?;
        dbv_rql::plan::plan(&statement).expect("se tiene que entender");
        Ok(statement)
    }

    #[test]
    fn a_change_checks_what_was_read() {
        let update = |key, before, after| Change::Update { key, before, after };
        let pair = || vec![(0, text("a")), (1, text("x"))];
        for (family, change, expected) in [
            (
                Family::String,
                update(vec![], vec![(0, text("a"))], vec![(0, new("b"))]),
                r#"IF GET "k 1" = "a" THEN SET "k 1" "b" KEEPTTL"#,
            ),
            (
                Family::String,
                update(vec![], vec![(0, Value::Null)], vec![(0, new("b"))]),
                r#"IF GET "k 1" = nil THEN SET "k 1" "b" KEEPTTL"#,
            ),
            (
                Family::Hash,
                update(
                    pair()[..1].to_vec(),
                    pair()[1..].to_vec(),
                    vec![(1, new("y"))],
                ),
                r#"IF HGET "k 1" "a" = "x" THEN HSET "k 1" "a" "y""#,
            ),
            (
                Family::Hash,
                update(pair(), vec![], vec![(0, new("b"))]),
                r#"IF HGET "k 1" "a" = "x" AND HGET "k 1" "b" = nil THEN HDEL "k 1" "a" THEN HSET "k 1" "b" "x""#,
            ),
            (
                Family::Set,
                update(pair()[..1].to_vec(), vec![], vec![(0, new("b"))]),
                r#"IF SISMEMBER "k 1" "a" = 1 AND SISMEMBER "k 1" "b" = 0 THEN SREM "k 1" "a" THEN SADD "k 1" "b""#,
            ),
            (
                Family::List,
                update(
                    vec![(0, Value::Int(2))],
                    vec![(1, text("x"))],
                    vec![(1, new("y"))],
                ),
                r#"IF LINDEX "k 1" 2 = "x" THEN LSET "k 1" 2 "y""#,
            ),
        ] {
            assert_eq!(written(family, change).unwrap(), expected);
        }
        let entry = update(
            vec![(0, text("1-1"))],
            vec![(1, text("x"))],
            vec![(1, new("{}"))],
        );
        assert!(written(Family::Stream, entry).is_err());
    }

    #[test]
    fn keys_of_every_kind_can_be_created() {
        let create = |kind: &str, value: &str| {
            let values = vec![
                (0, new("n")),
                (1, new(kind)),
                (2, new("60")),
                (4, new(value)),
            ];
            written(Family::Other, Change::Insert { values })
        };
        let after = |order: &str| format!("IF EXISTS n = 0 THEN {order} THEN EXPIRE n 60");
        assert_eq!(create("string", "a").unwrap(), after("SET n \"a\""));
        assert_eq!(
            create("hash", r#"{"a": 1}"#).unwrap(),
            after(r#"HSET n "a" "1""#)
        );
        assert_eq!(
            create("list", r#"["a", "b"]"#).unwrap(),
            after(r#"RPUSH n "a" "b""#)
        );
        assert_eq!(
            create("zset", r#"{"a": 1.5}"#).unwrap(),
            after(r#"ZADD n 1.5 "a""#)
        );
        let stream = r#"[{"id": "1-1", "campos": {"a": "b"}}]"#;
        assert_eq!(
            create("stream", stream).unwrap(),
            after(r#"XADD n 1-1 "a" "b""#)
        );
        assert_eq!(
            create("json", "[1]").unwrap(),
            after("JSON.SET n $ \"[1]\"")
        );
        for (kind, value) in [
            ("hash", "a"),
            ("list", "[]"),
            ("zset", r#"{"a": "x"}"#),
            ("raro", "a"),
        ] {
            assert!(create(kind, value).is_err());
        }
    }

    #[test]
    fn a_key_changes_all_at_once() {
        let key = vec![(0, text("THEN")), (1, text("string"))];
        let change = Change::Update {
            key: key.clone(),
            before: vec![(4, text("a")), (2, Value::Null)],
            after: vec![(0, new("m")), (2, new("9")), (4, new("b"))],
        };
        assert_eq!(
            written(Family::Other, change).unwrap(),
            "IF GET \"THEN\" = \"a\" AND EXISTS m = 0 THEN SET \"THEN\" \"b\" KEEPTTL \
             THEN EXPIRE \"THEN\" 9 THEN RENAME \"THEN\" m"
        );
        let change = Change::Update {
            key,
            before: vec![(2, Value::Int(5))],
            after: vec![(2, NewValue::Null)],
        };
        assert_eq!(
            written(Family::Other, change).unwrap(),
            "IF TYPE \"THEN\" = string THEN PERSIST \"THEN\""
        );
    }

    #[test]
    fn items_of_a_list_are_deleted_from_the_end() {
        let list = table(Family::List, "k".into());
        let delete = |at| Change::Delete {
            key: vec![(0, Value::Int(at))],
            before: vec![(1, text("x"))],
        };
        let rank = |change: &Change| RedisChanges.rank(&list, change);
        assert!(rank(&delete(5)) < rank(&delete(2)));
        assert!(rank(&delete(0)) < rank(&Change::Insert { values: vec![] }));
    }

    #[test]
    fn values_are_checked_before_sending_them() {
        let keys = columns(Family::Other);
        let check = |column: usize, before: Option<&Value>, value: NewValue| {
            RedisChanges.literal(&keys[column], before, &value)
        };
        assert!(check(2, None, new("-1")).is_err() && check(2, None, NewValue::Null).is_ok());
        assert!(check(4, Some(&Value::List(vec![])), new("a")).is_err());
        assert!(check(4, None, NewValue::Null).is_err());
        assert_eq!(
            check(4, Some(&Value::Bytes(vec![1])), new("0x00ff")).unwrap(),
            r#""\x00\xff""#
        );
        assert!(check(4, Some(&Value::Json("1".into())), new("{")).is_err());
        assert!(check(1, Some(&text("hash")), new("set")).is_err());
    }
}
