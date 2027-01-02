//! `KEYS`, sin parar el servidor: recorre las claves poco a poco y enseña cómo es cada una.

use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash as _, Hasher as _},
};

use dbv_core::{connector::DbResult, value::Value};
use dbv_rql::{commands::Family, plan::Words, source::Source};

use crate::{
    edit::shown_type,
    keys::{family, size_of},
    resp::Reply,
    rows,
    session::RedisSession,
    stream::Out,
};

/// Un texto más largo se recorta.
const LONG: i64 = 64 * 1024;
const PREVIEW: i64 = 200;

/// Con más elementos, solo se dice cuántos son.
const MANY: i64 = 500;

/// Claves que se piden de cada vez. Si casi ninguna encaja, se piden más.
const FEWEST: usize = 200;
const MOST: usize = 5_000;

struct Found {
    key: Vec<u8>,
    kind: String,
    family: Option<Family>,
    /// Milisegundos.
    expires: Option<i64>,
    size: Option<i64>,
}

pub(crate) async fn run(session: &mut RedisSession, pattern: &[u8], out: &mut Out) -> DbResult<()> {
    out.open(rows::of_source(&Source {
        family: Family::Other,
        key: pattern.to_vec(),
    }))
    .await;
    if !pattern.iter().any(|byte| b"*?[\\".contains(byte)) {
        show(session, vec![pattern.to_vec()], out).await?;
    } else {
        let mut seen = HashSet::new();
        let mut cursor = b"0".to_vec();
        let mut count = FEWEST;
        loop {
            session.check()?;
            let size = count.to_string();
            let order: [&[u8]; 6] = [
                b"SCAN",
                &cursor,
                b"MATCH",
                pattern,
                b"COUNT",
                size.as_bytes(),
            ];
            let mut parts = session.ask(&order).await?.items().into_iter();
            cursor = parts
                .next()
                .and_then(|cursor| cursor.bytes())
                .unwrap_or_default();
            let found = parts.next().unwrap_or(Reply::Nil).items();
            let keys = found.iter().filter_map(Reply::bytes);
            // Mientras se recorren, una clave puede salir dos veces.
            let keys: Vec<_> = keys.filter(|key| seen.insert(hash(key))).collect();
            if keys.len() < FEWEST / 4 {
                count = MOST.min(count * 2);
            } else {
                count = FEWEST;
            }
            for keys in keys.chunks(FEWEST) {
                session.check()?;
                show(session, keys.to_vec(), out).await?;
            }
            out.flush().await;
            if cursor == b"0" || cursor.is_empty() {
                break;
            }
        }
    }
    out.close().await;
    out.done(None).await;
    Ok(())
}

fn hash(key: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

fn order(words: &[&[u8]]) -> Words {
    words.iter().map(|word| word.to_vec()).collect()
}

async fn show(session: &mut RedisSession, keys: Vec<Vec<u8>>, out: &mut Out) -> DbResult<()> {
    let about = keys.iter().flat_map(|key| {
        let key = key.as_slice();
        [order(&[b"TYPE", key]), order(&[b"PTTL", key])]
    });
    let mut replies = session.all(&about.collect::<Vec<_>>()).await?.into_iter();
    let mut found = Vec::new();
    for key in keys {
        let kind = replies.next().unwrap_or(Reply::Nil).text();
        let expires = replies.next().and_then(|reply| reply.int());
        // Las que han caducado entretanto no salen.
        if kind != "none" {
            found.push(Found {
                key,
                family: family(&kind),
                kind,
                expires: expires.filter(|left| *left >= 0),
                size: None,
            });
        }
    }
    let sized = |found: &Found| found.family.and_then(size_of);
    let sizes = found.iter().filter_map(|found| {
        let name = sized(found)?;
        Some(order(&[name.as_bytes(), &found.key]))
    });
    let mut replies = session.all(&sizes.collect::<Vec<_>>()).await?.into_iter();
    for found in &mut found {
        if sized(found).is_some() {
            found.size = replies.next().and_then(|reply| reply.int());
        }
    }
    let values: Vec<_> = found.iter().filter_map(read).collect();
    let mut replies = session.all(&values).await?.into_iter();
    for found in found {
        let reply = read(&found).and_then(|_| replies.next());
        let seconds = |left: i64| Value::Int(left.saturating_add(999) / 1000);
        out.row(vec![
            rows::text(found.key.clone()),
            Value::Text(shown_type(&found.kind).to_owned()),
            found.expires.map_or(Value::Null, seconds),
            found.size.map_or(Value::Null, Value::Int),
            value(&found, reply),
        ])
        .await;
    }
    Ok(())
}

/// Cómo se lee el valor de una clave, si no es demasiado grande.
fn read(found: &Found) -> Option<Words> {
    let size = found.size.unwrap_or(0);
    let key = found.key.as_slice();
    let family = found.family?;
    if family == Family::String {
        let last = (PREVIEW - 1).to_string();
        return Some(match size > LONG {
            true => order(&[b"GETRANGE", key, b"0", last.as_bytes()]),
            false => order(&[b"GET", key]),
        });
    }
    if size > MANY {
        return None;
    }
    Some(match family {
        Family::Hash => order(&[b"HGETALL", key]),
        Family::List => order(&[b"LRANGE", key, b"0", b"-1"]),
        Family::Set => order(&[b"SMEMBERS", key]),
        Family::SortedSet => order(&[b"ZRANGE", key, b"0", b"-1", b"WITHSCORES"]),
        Family::Stream => order(&[b"XRANGE", key, b"-", b"+"]),
        Family::Json => order(&[b"JSON.GET", key]),
        Family::String | Family::Other => return None,
    })
}

fn value(found: &Found, reply: Option<Reply>) -> Value {
    let Some(family) = found.family else {
        return Value::Null;
    };
    let size = found.size.unwrap_or(0);
    let Some(reply) = reply else {
        return Value::Large {
            preview: format!("{size} elementos"),
            size: None,
            reference: None,
        };
    };
    match (family, reply) {
        // Ha cambiado de tipo entretanto, o no hay permiso para leerla.
        (_, Reply::Error(_) | Reply::Nil) => Value::Null,
        (Family::String, reply) if size > LONG => Value::Large {
            preview: reply.text(),
            size: u64::try_from(size).ok(),
            reference: None,
        },
        (Family::Json, reply) => Value::Json(reply.text()),
        (Family::Hash, reply) => rows::document(reply.pairs()),
        (Family::SortedSet, reply) => {
            let pairs = reply.pairs().into_iter();
            let member = |reply: &Reply| dbv_rql::write::name(&reply.bytes().unwrap_or_default());
            Value::Document(pairs.map(|(a, b)| (member(&a), rows::score(b))).collect())
        }
        (Family::Stream, reply) => {
            let entry = |reply| {
                let [id, fields] = rows::entry(reply);
                Value::Document(vec![("id".into(), id), ("campos".into(), fields)])
            };
            Value::List(reply.items().into_iter().map(entry).collect())
        }
        (_, reply) => rows::value(reply),
    }
}
