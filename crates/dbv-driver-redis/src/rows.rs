//! Convierte respuestas en filas.

use dbv_core::value::{Column, ColumnOrigin, LogicalType, Value};
use dbv_rql::{commands::Family, source::Source, write};

use crate::{
    edit::{columns, mark},
    resp::{Head, Reply},
};

pub(crate) fn text(bytes: Vec<u8>) -> Value {
    match String::from_utf8(bytes) {
        Ok(text) => Value::Text(text),
        Err(error) => Value::Bytes(error.into_bytes()),
    }
}

pub(crate) fn value(reply: Reply) -> Value {
    match reply {
        Reply::Nil => Value::Null,
        Reply::Status(text) => Value::Text(text),
        Reply::Error(text) => Value::Native {
            type_name: "error".into(),
            text,
        },
        Reply::Int(number) => Value::Int(number),
        Reply::Double(number) => Value::Float(number),
        Reply::Bool(value) => Value::Bool(value),
        Reply::Big(text) => Value::Decimal(text),
        Reply::Bulk(bytes) => text(bytes),
        Reply::List(items) | Reply::Push(items) => {
            Value::List(items.into_iter().map(value).collect())
        }
        Reply::Map(pairs) => document(pairs),
    }
}

pub(crate) fn document(pairs: Vec<(Reply, Reply)>) -> Value {
    let name = |reply: Reply| write::name(&reply.bytes().unwrap_or_default());
    let fields = pairs.into_iter().map(|(a, b)| (name(a), value(b)));
    Value::Document(fields.collect())
}

/// En la versión 2 del protocolo llega como texto.
pub(crate) fn score(reply: Reply) -> Value {
    match reply.text().parse() {
        Ok(number) => Value::Float(number),
        Err(_) => value(reply),
    }
}

/// Una entrada de un stream: su identificador y sus campos.
pub(crate) fn entry(reply: Reply) -> [Value; 2] {
    let mut items = reply.items().into_iter();
    let id = items.next().map_or(Value::Null, value);
    let fields = items.next().map_or(Value::Null, |all| match all {
        // Se pidió una entrada que ya se borró.
        Reply::Nil => Value::Null,
        all => document(all.pairs()),
    });
    [id, fields]
}

/// Cómo se reparten en filas los elementos de una lista.
enum Kind {
    Plain,
    /// Con la posición de cada uno.
    Numbered(i64),
    /// Dos en cada fila, seguidos o juntos.
    Pairs {
        first: Option<Reply>,
        scores: bool,
    },
    Entries,
    /// Cada uno responde a algo que se pidió por su nombre.
    Named(std::vec::IntoIter<Vec<u8>>),
}

pub(crate) struct Rows {
    pub(crate) columns: Vec<Column>,
    kind: Kind,
}

fn plain(names: &[&str]) -> Vec<Column> {
    let column = |name: &&str| Column {
        name: (*name).to_owned(),
        native_type: String::new(),
        logical_type: LogicalType::Unknown,
        nullable: None,
        origin: None,
    };
    names.iter().map(column).collect()
}

/// Las columnas de una clave, que se pueden cambiar.
pub(crate) fn of_source(source: &Source) -> Vec<Column> {
    let table = vec![mark(source.family).to_owned(), write::name(&source.key)];
    let all = columns(source.family).into_iter();
    all.map(|column| Column {
        name: column.name,
        native_type: column.native_type,
        logical_type: column.logical_type,
        nullable: Some(column.nullable),
        origin: Some(ColumnOrigin {
            table: table.clone(),
            column: column.id,
        }),
    })
    .collect()
}

/// Columnas del valor suelto que devuelve una orden.
pub(crate) fn single(source: Option<&Source>) -> Vec<Column> {
    match source {
        Some(source) if matches!(source.family, Family::String | Family::Json) => of_source(source),
        _ => plain(&["resultado"]),
    }
}

impl Rows {
    /// `name` es la orden, en mayúsculas.
    pub(crate) fn new(name: &str, words: &[Vec<u8>], source: Option<&Source>, head: Head) -> Self {
        let pairs = |scores| Kind::Pairs {
            first: None,
            scores,
        };
        let sized = |count: usize| matches!(head, Head::List(found) if found == count);
        if let Some(source) = source {
            let first = words.get(2).map(|start| String::from_utf8_lossy(start));
            let kind = match source.family {
                Family::Hash => pairs(false),
                Family::SortedSet => pairs(true),
                Family::List => {
                    let first = first.and_then(|first| first.parse().ok());
                    Kind::Numbered(first.unwrap_or(0))
                }
                Family::Stream => Kind::Entries,
                _ => Kind::Plain,
            };
            return Self {
                columns: of_source(source),
                kind,
            };
        }
        let (names, kind): (&[&str], _) = match name {
            "MGET" if sized(words.len() - 1) => {
                let keys = Vec::from(&words[1..]).into_iter();
                (&["clave", "valor"], Kind::Named(keys))
            }
            "HMGET" if words.len() > 2 && sized(words.len() - 2) => {
                let fields = Vec::from(&words[2..]).into_iter();
                (&["campo", "valor"], Kind::Named(fields))
            }
            "CONFIG GET" => (&["parámetro", "valor"], pairs(false)),
            "XRANGE" | "XREVRANGE" => (&["id", "campos"], Kind::Entries),
            "HKEYS" => (&["campo"], Kind::Plain),
            _ if matches!(head, Head::Map(_)) => (&["nombre", "valor"], pairs(false)),
            _ => (&["resultado"], Kind::Plain),
        };
        Self {
            columns: plain(names),
            kind,
        }
    }

    /// Añade un elemento. Devuelve una fila si con él se completa.
    pub(crate) fn push(&mut self, item: Reply) -> Option<Vec<Value>> {
        Some(match &mut self.kind {
            Kind::Plain => vec![value(item)],
            Kind::Numbered(next) => {
                *next += 1;
                vec![Value::Int(*next - 1), value(item)]
            }
            Kind::Entries => entry(item).into(),
            Kind::Named(names) => {
                vec![text(names.next().unwrap_or_default()), value(item)]
            }
            Kind::Pairs { first, scores } => {
                let (a, b) = match (first.take(), item) {
                    (Some(a), b) => (a, b),
                    (None, Reply::List(pair)) if pair.len() == 2 => {
                        let mut pair = pair.into_iter();
                        pair.next().zip(pair.next())?
                    }
                    (None, a) => {
                        *first = Some(a);
                        return None;
                    }
                };
                let second = if *scores { score(b) } else { value(b) };
                vec![value(a), second]
            }
        })
    }
}

/// Un resultado que se entiende entero, con lo que haya que avisar.
pub(crate) struct Table {
    pub(crate) columns: Vec<Column>,
    pub(crate) rows: Vec<Vec<Value>>,
    pub(crate) notice: Option<String>,
}

/// Lo que devuelven `SCAN` y similares: por dónde seguir y lo encontrado.
pub(crate) fn scanned(name: &str, reply: Reply) -> Table {
    let mut parts = reply.items().into_iter();
    let cursor = parts.next().map(|cursor| cursor.text()).unwrap_or_default();
    let found = parts.next().unwrap_or(Reply::Nil);
    let (names, rows): (&[&str], Vec<_>) = match name {
        "HSCAN" | "ZSCAN" => {
            let scored = name == "ZSCAN";
            let second = |b| if scored { score(b) } else { value(b) };
            let rows = found.pairs().into_iter();
            let names = match scored {
                true => &["miembro", "puntuación"],
                false => &["campo", "valor"],
            };
            (
                names,
                rows.map(|(a, b)| vec![value(a), second(b)]).collect(),
            )
        }
        _ => {
            let rows = found.items().into_iter().map(|item| vec![value(item)]);
            let names = match name {
                "SCAN" => &["clave"],
                _ => &["miembro"],
            };
            (names, rows.collect())
        }
    };
    let notice = match cursor.as_str() {
        "0" => "No quedan más.".to_owned(),
        cursor => format!("Hay más: sigue con el cursor {cursor}."),
    };
    Table {
        columns: plain(names),
        rows,
        notice: Some(notice),
    }
}

/// `INFO`, que llega como un texto con una línea por dato.
pub(crate) fn info(reply: &Reply) -> Table {
    let text = reply.text();
    let mut section = Value::Null;
    let mut rows = Vec::new();
    for line in text.lines() {
        if let Some(title) = line.strip_prefix("# ") {
            section = Value::Text(title.trim().into());
        } else if let Some((name, value)) = line.split_once(':') {
            let cells = [name, value.trim()].map(|text| Value::Text(text.into()));
            rows.push([vec![section.clone()], cells.into()].concat());
        }
    }
    Table {
        columns: plain(&["sección", "nombre", "valor"]),
        rows,
        notice: None,
    }
}

pub(crate) fn messages(pattern: bool) -> Vec<Column> {
    match pattern {
        true => plain(&["patrón", "canal", "mensaje"]),
        false => plain(&["canal", "mensaje"]),
    }
}

pub(crate) fn orders() -> Vec<Column> {
    plain(&["orden", "base de datos", "cliente", "momento"])
}

/// Una línea de `MONITOR`: `1700000000.123456 [0 127.0.0.1:5000] "GET" "a"`.
pub(crate) fn order(line: &str) -> Vec<Value> {
    let parts = line.split_once(" [").and_then(|(time, rest)| {
        let (origin, order) = rest.split_once("] ")?;
        let (database, client) = origin.split_once(' ')?;
        Some([order, database, client, time])
    });
    let parts = parts.unwrap_or([line, "", "", ""]);
    parts.map(|part| Value::Text(part.into())).into()
}

/// Cuántas cosas ha cambiado una orden, si su respuesta lo dice.
pub(crate) fn affected(name: &str, words: &[Vec<u8>], reply: &Reply) -> Option<u64> {
    match name {
        // No cuentan los que ya existían.
        "HSET" => Some(words.len().saturating_sub(2) as u64 / 2),
        "SET" | "RESTORE" | "HMSET" | "MSET" | "LSET" | "RENAME" | "JSON.SET" | "XADD" => {
            Some(u64::from(*reply != Reply::Nil))
        }
        "LPUSH" | "RPUSH" => Some(words.len().saturating_sub(2) as u64),
        "DEL" | "UNLINK" | "HSETNX" | "HDEL" | "SADD" | "SREM" | "ZREM" | "XDEL" | "XTRIM"
        | "LREM" | "RENAMENX" | "PERSIST" | "EXPIRE" | "PEXPIRE" | "EXPIREAT" | "PEXPIREAT"
        | "SETNX" | "MSETNX" | "COPY" | "MOVE" | "SMOVE" | "ZREMRANGEBYSCORE"
        | "ZREMRANGEBYRANK" | "ZREMRANGEBYLEX" | "JSON.DEL" => match reply {
            Reply::Int(count) => u64::try_from(*count).ok(),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bulk(text: &str) -> Reply {
        Reply::Bulk(text.into())
    }

    #[test]
    fn a_monitored_order_is_split() {
        let found = order(r#"1700000000.5 [3 127.0.0.1:50] "GET" "a] b""#);
        let expected = [r#""GET" "a] b""#, "3", "127.0.0.1:50", "1700000000.5"];
        assert_eq!(found, expected.map(|part| Value::Text(part.into())));
        assert_eq!(order("otra cosa")[0], Value::Text("otra cosa".into()));
    }

    fn words(text: &str) -> Vec<Vec<u8>> {
        text.split(' ')
            .map(|word| word.as_bytes().to_vec())
            .collect()
    }

    #[test]
    fn rows_are_the_same_in_both_versions() {
        let order = words("ZRANGE k 0 -1 WITHSCORES");
        let source = dbv_rql::source::of(&order);
        let rows = |items: Vec<Reply>| {
            let head = Head::List(items.len());
            let mut rows = Rows::new("ZRANGE", &order, source.as_ref(), head);
            items
                .into_iter()
                .filter_map(|item| rows.push(item))
                .collect::<Vec<_>>()
        };
        let flat = rows(vec![bulk("a"), bulk("1.5")]);
        let nested = rows(vec![Reply::List(vec![bulk("a"), Reply::Double(1.5)])]);
        assert_eq!(flat, nested);
        assert_eq!(flat, [vec![Value::Text("a".into()), Value::Float(1.5)]]);
    }

    #[test]
    fn what_is_not_text_keeps_its_bytes() {
        assert_eq!(value(Reply::Bulk(vec![0xff])), Value::Bytes(vec![0xff]));
        let all = Reply::Map(vec![(bulk("a"), Reply::List(vec![Reply::Int(1)]))]);
        let list = Value::List(vec![Value::Int(1)]);
        assert_eq!(value(all), Value::Document(vec![("a".into(), list)]));
    }

    #[test]
    fn the_server_information_is_a_table() {
        let found = info(&bulk(
            "# Server\r\nredis_version:8\r\n\r\n# Keyspace\r\ndb0:keys=1\r\n",
        ));
        assert_eq!(found.rows.len(), 2);
        assert_eq!(found.rows[1][0], Value::Text("Keyspace".into()));
    }
}
