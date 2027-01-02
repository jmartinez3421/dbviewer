//! Las claves como un árbol, con carpetas que salen de sus dos puntos.

use std::time::{Duration, Instant};

use dbv_core::{
    connector::{Cursor, DbResult, Field, Listing, Object, ObjectKind, ValueKind},
    error::ErrorKind,
    value::LogicalType,
};
use dbv_rql::{
    commands::Family,
    plan::Words,
    write::{key, name, quoted, starting_with, word},
};

use crate::{edit::shown_type, resp::Reply, session::RedisSession};

/// Claves que se recorren como mucho para hacer el árbol, y cuánto tiempo.
const LIMIT: usize = 200_000;
const TIME: Duration = Duration::from_secs(5);

/// Cuánto sirve lo que se leyó, comparado con lo que se tardó.
const FRESH: Duration = Duration::from_secs(3);

const PAGE: usize = 2_000;

/// Campos de un hash que se enseñan en el árbol.
const FIELDS: usize = 100;

/// Elementos que se escriben al enseñar cómo se crea una clave.
const WRITTEN: usize = 10_000;

/// Letras de un valor que caben en el árbol.
const PREVIEW: usize = 40;

/// Las claves que había al mirar, por orden.
pub(crate) struct Tree {
    /// Lo que tienen todas al principio.
    prefix: String,
    keys: Vec<Vec<u8>>,
    complete: bool,
    read: Instant,
    took: Duration,
}

/// La clave que forman los nombres de una ruta.
pub(crate) fn full_name(path: &[String]) -> Vec<u8> {
    key(&path.concat())
}

pub(crate) fn is_folder(path: &[String]) -> bool {
    path.last().is_some_and(|last| last.ends_with(':'))
}

pub(crate) fn family(kind: &str) -> Option<Family> {
    Some(match shown_type(kind) {
        "string" => Family::String,
        "hash" => Family::Hash,
        "list" => Family::List,
        "set" => Family::Set,
        "zset" => Family::SortedSet,
        "stream" => Family::Stream,
        "json" => Family::Json,
        _ => return None,
    })
}

fn kind(kind: &str) -> ValueKind {
    match family(kind) {
        Some(Family::String) => ValueKind::Text,
        Some(Family::Hash) => ValueKind::Hash,
        Some(Family::List) => ValueKind::List,
        Some(Family::Set) => ValueKind::Set,
        Some(Family::SortedSet) => ValueKind::SortedSet,
        Some(Family::Stream) => ValueKind::Stream,
        Some(Family::Json) => ValueKind::Json,
        _ => ValueKind::Other,
    }
}

async fn scan(session: &mut RedisSession, prefix: &str) -> DbResult<Tree> {
    let start = Instant::now();
    let pattern = starting_with(prefix);
    let mut keys = Vec::new();
    let mut cursor = b"0".to_vec();
    let complete = loop {
        let mut order: Vec<&[u8]> = vec![b"SCAN", &cursor, b"COUNT", b"2000"];
        if !prefix.is_empty() {
            order.extend([&b"MATCH"[..], &pattern]);
        }
        let mut parts = session.ask(&order).await?.items().into_iter();
        cursor = parts
            .next()
            .and_then(|cursor| cursor.bytes())
            .unwrap_or_default();
        let found = parts.next().unwrap_or(Reply::Nil).items();
        keys.extend(found.iter().filter_map(Reply::bytes));
        if cursor == b"0" || cursor.is_empty() {
            break true;
        }
        if keys.len() >= LIMIT || start.elapsed() > TIME {
            break false;
        }
    };
    keys.sort_unstable();
    // Mientras se recorren, una clave puede salir dos veces.
    keys.dedup();
    Ok(Tree {
        prefix: prefix.to_owned(),
        keys,
        complete,
        read: Instant::now(),
        took: start.elapsed(),
    })
}

/// Lo que hay directamente en una carpeta: más carpetas, o claves enteras.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Entry {
    Folder(String),
    Key(String, Vec<u8>),
}

fn entries(keys: &[Vec<u8>], prefix: &str) -> Vec<Entry> {
    let inside = keys.iter().filter(|key| key.starts_with(prefix.as_bytes()));
    let mut found: Vec<Entry> = Vec::new();
    // La carpeta que se está viendo, con su primera clave y cuántas lleva.
    let mut open: Option<(&str, &str, usize)> = None;
    let close = |open: Option<(&str, &str, usize)>, found: &mut Vec<Entry>| match open {
        // Con una sola clave dentro no merece la pena.
        Some((_, rest, 1)) => {
            found.push(Entry::Key(rest.into(), [prefix, rest].concat().into()));
        }
        Some((folder, ..)) => found.push(Entry::Folder(folder.into())),
        None => {}
    };
    for key in inside {
        let Ok(text) = std::str::from_utf8(key) else {
            if prefix.is_empty() {
                found.push(Entry::Key(name(key), key.clone()));
            }
            continue;
        };
        let rest = &text[prefix.len()..];
        let folder = rest.find(':').map(|at| &rest[..=at]);
        match folder.filter(|folder| folder.len() < rest.len()) {
            Some(folder) => match &mut open {
                Some((opened, _, count)) if *opened == folder => *count += 1,
                _ => close(open.replace((folder, rest, 1)), &mut found),
            },
            None => found.push(Entry::Key(rest.into(), key.clone())),
        }
    }
    close(open, &mut found);
    found.sort_unstable();
    found
}

pub(crate) async fn list(
    session: &mut RedisSession,
    prefix: &str,
    cursor: Option<Cursor>,
) -> DbResult<Listing> {
    let start = cursor.and_then(|cursor| cursor.0.parse::<usize>().ok());
    // Abrir una carpeta detrás de otra no lo lee todo cada vez. Actualizar, sí.
    let usable = session.tree.as_ref().is_some_and(|tree| {
        let fresh = tree.read.elapsed() < FRESH.max(tree.took * 20);
        let inside = prefix.starts_with(&tree.prefix) && (tree.complete || tree.prefix == prefix);
        inside && (start.is_some() || fresh && prefix != tree.prefix)
    });
    let tree = match session.tree.take().filter(|_| usable) {
        Some(tree) => tree,
        None => scan(session, prefix).await?,
    };
    let all = entries(&tree.keys, prefix);
    let start = start.unwrap_or(0).min(all.len());
    let end = all.len().min(start + PAGE);
    let note = (!tree.complete && end == all.len()).then(|| {
        format!(
            "Solo se han mirado {} claves. Para buscar otras, usa KEYS con un patrón.",
            tree.keys.len()
        )
    });
    session.tree = Some(tree);
    let page = &all[start..end];
    let types: Vec<Words> = page
        .iter()
        .filter_map(|entry| match entry {
            Entry::Key(_, key) => Some(vec![b"TYPE".to_vec(), key.clone()]),
            Entry::Folder(_) => None,
        })
        .collect();
    let mut types = session.all(&types).await?.into_iter();
    let objects = page.iter().filter_map(|entry| match entry {
        Entry::Folder(name) => Some(Object {
            name: name.clone(),
            kind: ObjectKind::Schema,
        }),
        Entry::Key(name, _) => {
            let found = types.next()?.text();
            // Ha caducado o la han borrado.
            (found != "none").then(|| Object {
                name: name.clone(),
                kind: ObjectKind::Key(kind(&found)),
            })
        }
    });
    Ok(Listing {
        objects: objects.collect(),
        next: (end < all.len()).then(|| Cursor(end.to_string())),
        note,
    })
}

/// Cuántos elementos tiene una clave, o cuánto ocupa un texto.
pub(crate) fn size_of(family: Family) -> Option<&'static str> {
    Some(match family {
        Family::String => "STRLEN",
        Family::Hash => "HLEN",
        Family::List => "LLEN",
        Family::Set => "SCARD",
        Family::SortedSet => "ZCARD",
        Family::Stream => "XLEN",
        Family::Json | Family::Other => return None,
    })
}

/// Recorta un valor para que quepa en una línea.
fn short(reply: &Reply) -> String {
    let text = reply.text();
    let mut letters = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut short: String = letters.by_ref().take(PREVIEW).collect();
    if letters.next().is_some() {
        short.push('…');
    }
    short
}

fn field(name: impl Into<String>, native_type: String, inferred: bool) -> Field {
    Field {
        name: name.into(),
        native_type,
        logical_type: LogicalType::Text,
        inferred,
    }
}

pub(crate) fn lifetime(seconds: i64) -> String {
    let (size, unit) = match seconds {
        ..120 => (1, "s"),
        120..7_200 => (60, "min"),
        7_200..172_800 => (3_600, "h"),
        _ => (86_400, "días"),
    };
    format!("{} {unit}", seconds / size)
}

/// Lo que hay dentro de un hash; de lo demás, cómo es.
pub(crate) async fn fields(session: &mut RedisSession, key: &[u8]) -> DbResult<Vec<Field>> {
    let found = session.ask(&[b"TYPE", key]).await?.text();
    let family = family(&found);
    if family == Some(Family::Hash) {
        let count = FIELDS.to_string();
        let order: [&[u8]; 5] = [b"HSCAN", key, b"0", b"COUNT", count.as_bytes()];
        let found = session.ask(&order).await?.items().pop();
        let pairs = found.unwrap_or(Reply::Nil).pairs();
        let fields = pairs.iter().take(FIELDS).map(|(field_name, value)| {
            let field_name = name(&field_name.bytes().unwrap_or_default());
            field(field_name, short(value), true)
        });
        let mut fields: Vec<_> = fields.collect();
        fields.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        return Ok(fields);
    }
    let order = |name: &str| vec![name.as_bytes().to_vec(), key.to_vec()];
    let mut orders = vec![order("TTL")];
    orders.extend(family.and_then(size_of).map(order));
    let mut replies = session.all(&orders).await?.into_iter();
    let ttl = replies.next().and_then(|reply| reply.int()).unwrap_or(-1);
    let mut all = Vec::new();
    if let Some(size) = replies.next().and_then(|reply| reply.int()) {
        all.push(match family {
            Some(Family::String) => field("tamaño", format!("{size} bytes"), false),
            _ => field("elementos", size.to_string(), false),
        });
    }
    let expires = match ttl {
        ..0 => "nunca".to_owned(),
        seconds => format!("en {}", lifetime(seconds)),
    };
    all.push(field("caduca", expires, false));
    Ok(all)
}

/// Las órdenes que crean una clave igual.
pub(crate) async fn definition(session: &mut RedisSession, key: &[u8]) -> DbResult<String> {
    let found = session.ask(&[b"TYPE", key]).await?.text();
    let name = word(key);
    let count = WRITTEN.to_string();
    let last = (WRITTEN - 1).to_string();
    let mut cut = false;
    let mut lines = Vec::new();
    let write = |reply: &Reply| quoted(&reply.bytes().unwrap_or_default());
    let mut several = |order: &str, items: Vec<String>, group: usize| {
        cut = items.len() >= WRITTEN * group;
        for chunk in items.chunks(50 * group) {
            lines.push(format!("{order} {name} {}", chunk.join(" ")));
        }
    };
    match family(&found) {
        Some(Family::String) => {
            let value = session.ask(&[b"GET", key]).await?;
            lines.push(format!("SET {name} {}", write(&value)));
        }
        Some(Family::Json) => {
            let value = session.ask(&[b"JSON.GET", key]).await?;
            lines.push(format!("JSON.SET {name} $ {}", write(&value)));
        }
        Some(Family::List) => {
            let order: [&[u8]; 4] = [b"LRANGE", key, b"0", last.as_bytes()];
            let items = session.ask(&order).await?.items();
            several("RPUSH", items.iter().map(write).collect(), 1);
        }
        Some(Family::SortedSet) => {
            let order: [&[u8]; 5] = [b"ZRANGE", key, b"0", last.as_bytes(), b"WITHSCORES"];
            let pairs = session.ask(&order).await?.pairs();
            let items = pairs
                .iter()
                .flat_map(|(member, score)| [score.text(), write(member)]);
            several("ZADD", items.collect(), 2);
        }
        Some(Family::Hash) => {
            let pairs = walk(session, "HSCAN", key).await?.pairs();
            let items = pairs
                .iter()
                .flat_map(|(field, value)| [write(field), write(value)]);
            several("HSET", items.collect(), 2);
        }
        Some(Family::Set) => {
            let items = walk(session, "SSCAN", key).await?.items();
            several("SADD", items.iter().map(write).collect(), 1);
        }
        Some(Family::Stream) => {
            let order: [&[u8]; 6] = [b"XRANGE", key, b"-", b"+", b"COUNT", count.as_bytes()];
            let entries = session.ask(&order).await?.items();
            cut = entries.len() >= WRITTEN;
            for entry in entries {
                let mut parts = entry.items().into_iter();
                let id = parts.next().map(|id| id.text()).unwrap_or_default();
                let fields = parts.next().unwrap_or(Reply::Nil).pairs();
                let fields = fields
                    .iter()
                    .flat_map(|(field, value)| [write(field), write(value)]);
                let fields = fields.collect::<Vec<_>>().join(" ");
                lines.push(format!("XADD {name} {id} {fields}"));
            }
        }
        _ if found == "none" => {
            return Err(session.error(ErrorKind::Server, "Esa clave ya no existe."));
        }
        _ => {
            let message = format!("No se sabe cómo se crea una clave de tipo {found}.");
            return Err(session.error(ErrorKind::Unsupported, message));
        }
    }
    let ttl = session.ask(&[b"TTL", key]).await?.int().unwrap_or(-1);
    if ttl > 0 {
        lines.push(format!("EXPIRE {name} {ttl}"));
    }
    if cut {
        lines.insert(0, format!("# Solo los primeros {WRITTEN} elementos."));
    }
    Ok(lines.join("\n"))
}

/// Junta lo que dan varias vueltas de `HSCAN` o `SSCAN`.
async fn walk(session: &mut RedisSession, order: &str, key: &[u8]) -> DbResult<Reply> {
    let group = if order == "HSCAN" { 2 } else { 1 };
    let mut items = Vec::new();
    let mut cursor = b"0".to_vec();
    loop {
        let words: [&[u8]; 5] = [order.as_bytes(), key, &cursor, b"COUNT", b"1000"];
        let mut parts = session.ask(&words).await?.items().into_iter();
        cursor = parts
            .next()
            .and_then(|cursor| cursor.bytes())
            .unwrap_or_default();
        items.extend(parts.next().unwrap_or(Reply::Nil).items());
        if cursor == b"0" || cursor.is_empty() || items.len() >= WRITTEN * group {
            items.truncate(WRITTEN * group);
            return Ok(Reply::List(items));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colons_make_folders() {
        let mut keys: Vec<Vec<u8>> = ["a", "a:", "a:1", "a:2:x", "a:2:y", "a:3:x:y", "b:1:2", "c"]
            .map(Into::into)
            .to_vec();
        keys.push(b"d:\xff".to_vec());
        keys.sort();
        let seen = |prefix: &str| -> Vec<String> {
            let all = entries(&keys, prefix).into_iter();
            all.map(|entry| match entry {
                Entry::Folder(name) => format!("[{name}]"),
                Entry::Key(name, key) => {
                    assert_eq!(full_name(&[prefix.into(), name.clone()]), key);
                    name
                }
            })
            .collect()
        };
        assert_eq!(seen(""), ["[a:]", "\"d:\\xff\"", "a", "a:", "b:1:2", "c"]);
        assert_eq!(seen("a:"), ["[2:]", "", "1", "3:x:y"]);
        assert_eq!(seen("a:2:"), ["x", "y"]);
    }

    #[test]
    fn times_are_short() {
        assert_eq!(lifetime(59), "59 s");
        assert_eq!(lifetime(600), "10 min");
        assert_eq!(lifetime(400_000), "4 días");
    }
}
