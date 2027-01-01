//! Cómo se escriben nombres y textos para que se vuelvan a leer igual.

use crate::{
    lex::is_name,
    methods::{Owner, method},
};

/// Un texto entre comillas.
pub fn text(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Lo que lee `BinData`.
pub fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let byte = |index: usize| u32::from(group.get(index).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for place in 0..4 {
            out.push(match place <= group.len() {
                true => char::from(DIGITS[(bits >> (18 - 6 * place) & 63) as usize]),
                false => '=',
            });
        }
    }
    out
}

/// Sirve como nombre sin comillas.
fn is_plain(name: &str) -> bool {
    !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()) && name.chars().all(is_name)
}

/// El nombre de un campo, con comillas solo si hacen falta.
pub fn key(name: &str) -> String {
    match is_plain(name) {
        true => name.to_owned(),
        false => text(name),
    }
}

/// Lo que se escribe detrás de `db` para llegar a una colección.
pub fn collection(name: &str) -> String {
    let taken = method(Owner::Database, name).is_some();
    match !taken && name.split('.').all(is_plain) {
        true => format!(".{name}"),
        false => format!(".getCollection({})", text(name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::{Order, parse};

    #[test]
    fn names_are_read_back() {
        for name in [
            "ventas",
            "a.b",
            "stats",
            "a b",
            "2026",
            "con \"comillas\" y \\",
            "ñ.",
            "a\n",
        ] {
            let order = parse(&format!("db{}.find()", collection(name)))
                .unwrap()
                .order;
            let Order::Calls { collection, .. } = order else {
                panic!("no es una llamada");
            };
            assert_eq!(collection.unwrap().text, name);
        }
        assert_eq!(collection("a.b"), ".a.b");
        assert_eq!(collection("stats"), ".getCollection(\"stats\")");
        assert_eq!((key("a"), key("a.b")), ("a".into(), "\"a.b\"".into()));
    }
}
