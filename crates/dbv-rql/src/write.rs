//! Escribe palabras que se leen igual.

use crate::lex::tokens;

/// Una palabra, entre comillas solo si hace falta.
pub fn word(value: &[u8]) -> String {
    let plain = |byte: &u8| byte.is_ascii_graphic() || *byte >= 0x80;
    let text = std::str::from_utf8(value).ok().filter(|text| {
        !text.is_empty()
            && value.iter().all(plain)
            && !text.contains(['"', '\''])
            && !text.contains(char::is_whitespace)
            && !text.chars().any(char::is_control)
    });
    match text {
        Some(text) => text.to_owned(),
        None => quoted(value),
    }
}

/// Un valor, siempre entre comillas.
pub fn quoted(value: &[u8]) -> String {
    // Con comillas simples, un JSON se lee mucho mejor.
    if let Ok(text) = std::str::from_utf8(value)
        && text.contains('"')
        && !text.contains(['\'', '\\'])
        && !text.chars().any(char::is_control)
    {
        return format!("'{text}'");
    }
    let mut out = String::from("\"");
    for chunk in value.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if c.is_ascii_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
                c => out.push(c),
            }
        }
        for byte in chunk.invalid() {
            out.push_str(&format!("\\x{byte:02x}"));
        }
    }
    out.push('"');
    out
}

/// Cómo se llama una clave en la aplicación. Las que no son texto van entre comillas, con
/// sus bytes en hexadecimal.
pub fn name(key: &[u8]) -> String {
    match std::str::from_utf8(key) {
        Ok(text) => text.to_owned(),
        Err(_) => quoted(key),
    }
}

/// La clave que tiene ese nombre.
pub fn key(name: &str) -> Vec<u8> {
    if name.starts_with('"')
        && let [token] = tokens(name).as_slice()
        && std::str::from_utf8(&token.value).is_err()
    {
        return token.value.clone();
    }
    name.as_bytes().to_vec()
}

/// Un patrón que solo encaja con lo que empieza así.
pub fn starting_with(prefix: &str) -> Vec<u8> {
    let mut pattern = Vec::new();
    for byte in prefix.bytes() {
        if matches!(byte, b'*' | b'?' | b'[' | b']' | b'\\') {
            pattern.push(b'\\');
        }
        pattern.push(byte);
    }
    pattern.push(b'*');
    pattern
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whatever_is_written_is_read_back() {
        for value in [
            &b"a:1"[..],
            b"",
            b"a b",
            "ñ\u{a0}x".as_bytes(),
            b"{\"a\": 1}",
            b"it's \"x\"\\ \n\t\x00\x7f",
            b"\xff\xfe\"",
            b"App\\Models\\User",
            b"#a",
        ] {
            for text in [word(value), quoted(value)] {
                let read = tokens(&format!("GET {text}"));
                assert_eq!(read.len(), 2, "{text}");
                assert_eq!(read[1].value, value, "{text}");
            }
        }
        assert_eq!(word(b"App\\User"), "App\\User");
        assert_eq!(quoted(b"{\"a\":1}"), "'{\"a\":1}'");
    }

    #[test]
    fn binary_keys_have_a_name() {
        for value in [&b"\xff\x00a"[..], b"\"a\"", b"a", b"\"\\x41\""] {
            assert_eq!(key(&name(value)), value);
        }
        assert_eq!(starting_with("a*[1]:"), b"a\\*\\[1\\]:*");
    }
}
