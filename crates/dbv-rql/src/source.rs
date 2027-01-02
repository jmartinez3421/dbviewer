//! De qué clave lee una orden.

use crate::{
    commands::Family,
    plan::{Words, plan},
};

/// Una orden que devuelve el contenido de una clave de forma que se puede cambiar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// [`Family::Other`] si lo que lista son claves.
    pub family: Family,
    /// La clave, o el patrón que encaja con varias.
    pub key: Vec<u8>,
}

pub fn of(words: &Words) -> Option<Source> {
    let text = |at: usize| Some(String::from_utf8_lossy(words.get(at)?).to_ascii_uppercase());
    let count = words.len();
    let family = match text(0)?.as_str() {
        "GET" if count == 2 => Family::String,
        "HGETALL" if count == 2 => Family::Hash,
        "SMEMBERS" if count == 2 => Family::Set,
        "JSON.GET" if count == 2 => Family::Json,
        "KEYS" if count == 2 => Family::Other,
        // Contando desde el final no se sabe en qué posición está cada uno.
        "LRANGE" if count == 4 && text(2)?.parse::<u64>().is_ok() => Family::List,
        "XRANGE" | "XREVRANGE" if count >= 4 => Family::Stream,
        "ZRANGE" | "ZREVRANGE" | "ZRANGEBYSCORE" | "ZREVRANGEBYSCORE" => {
            let scored = (4..count).any(|at| text(at).as_deref() == Some("WITHSCORES"));
            scored.then_some(Family::SortedSet)?
        }
        _ => return None,
    };
    Some(Source {
        family,
        key: words.get(1)?.clone(),
    })
}

/// La de un texto con una sola orden.
pub fn read(text: &str) -> Option<Source> {
    match plan(text).ok()?.as_slice() {
        [order] if order.checks.is_empty() => of(&order.commands[0]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_keys_can_be_changed() {
        let family = |text| read(text).map(|source| source.family);
        assert_eq!(family("get a"), Some(Family::String));
        assert_eq!(family("LRANGE a 0 -1"), Some(Family::List));
        assert_eq!(family("LRANGE a -5 -1"), None);
        assert_eq!(family("ZRANGE a 0 -1"), None);
        assert_eq!(family("ZRANGE a 0 -1 withscores"), Some(Family::SortedSet));
        assert_eq!(family("KEYS *"), Some(Family::Other));
        assert_eq!(family("HGET a b"), None);
        assert_eq!(family("GET a\nGET b"), None);
    }
}
