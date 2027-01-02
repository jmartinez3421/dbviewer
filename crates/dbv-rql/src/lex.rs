//! Palabras de un texto, con las reglas de `redis-cli`.

use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub range: Range<usize>,
    /// Lo que se envía, ya sin comillas.
    pub value: Vec<u8>,
    /// Lleva comillas en alguna parte.
    pub quoted: bool,
    /// Faltan las de cierre.
    pub open: bool,
}

impl Token {
    /// Lo escrito es esa palabra, sin comillas. No distingue mayúsculas.
    pub fn is(&self, word: &str) -> bool {
        !self.quoted && self.value.eq_ignore_ascii_case(word.as_bytes())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.value).into_owned()
    }
}

/// Una orden, o una línea que solo es un comentario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Comment(Range<usize>),
    Order(Vec<Token>),
}

/// Recorre un texto entero.
pub fn lines(text: &str) -> Vec<Line> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_whitespace() {
            at += 1;
            continue;
        }
        if text[at..].starts_with('#') || text[at..].starts_with("//") {
            let length = text[at..].find('\n').unwrap_or(text.len() - at);
            let length = text[at..at + length].trim_end().len();
            found.push(Line::Comment(at..at + length));
            at += length;
            continue;
        }
        let mut tokens = Vec::new();
        while at < bytes.len() && bytes[at] != b'\n' {
            if bytes[at].is_ascii_whitespace() {
                at += 1;
                continue;
            }
            let token = word(text, at);
            at = token.range.end;
            tokens.push(token);
        }
        found.push(Line::Order(tokens));
    }
    found
}

/// Las palabras de una sola orden.
pub fn tokens(text: &str) -> Vec<Token> {
    lines(text)
        .into_iter()
        .find_map(|line| match line {
            Line::Order(tokens) => Some(tokens),
            Line::Comment(_) => None,
        })
        .unwrap_or_default()
}

/// Lugar de cada orden. Los comentarios no forman parte de ninguna.
pub fn statements(text: &str) -> Vec<Range<usize>> {
    let orders = lines(text).into_iter().filter_map(|line| match line {
        Line::Order(tokens) => Some(tokens.first()?.range.start..tokens.last()?.range.end),
        Line::Comment(_) => None,
    });
    orders.collect()
}

fn word(text: &str, start: usize) -> Token {
    let bytes = text.as_bytes();
    let mut value = Vec::new();
    let (mut at, mut quoted, mut open) = (start, false, false);
    while at < bytes.len() && !bytes[at].is_ascii_whitespace() {
        let quote = bytes[at];
        if !matches!(quote, b'"' | b'\'') {
            value.push(quote);
            at += 1;
            continue;
        }
        (quoted, open) = (true, true);
        at += 1;
        while at < bytes.len() {
            let rest = &bytes[at..];
            match rest[0] {
                b'\\' if quote == b'"' => {
                    let (byte, length) = escape(rest);
                    value.push(byte);
                    at += length;
                }
                b'\\' if rest.get(1) == Some(&b'\'') => {
                    value.push(b'\'');
                    at += 2;
                }
                byte if byte == quote => {
                    open = false;
                    at += 1;
                    break;
                }
                byte => {
                    value.push(byte);
                    at += 1;
                }
            }
        }
        // Tras unas comillas de cierre, `redis-cli` exige un espacio.
        if !open && at < bytes.len() && !bytes[at].is_ascii_whitespace() {
            continue;
        }
        break;
    }
    Token {
        range: start..at,
        value,
        quoted,
        open,
    }
}

/// El byte que representa una barra con lo que tiene detrás, y lo que ocupa.
fn escape(rest: &[u8]) -> (u8, usize) {
    let hex = |at: usize| {
        let digit = rest.get(at).map(|byte| char::from(*byte));
        digit.and_then(|digit| digit.to_digit(16))
    };
    match rest.get(1) {
        None => (b'\\', 1),
        Some(b'x') if hex(2).is_some() && hex(3).is_some() => {
            let byte = hex(2).unwrap_or(0) * 16 + hex(3).unwrap_or(0);
            (byte as u8, 4)
        }
        Some(b'n') => (b'\n', 2),
        Some(b'r') => (b'\r', 2),
        Some(b't') => (b'\t', 2),
        Some(b'b') => (8, 2),
        Some(b'a') => (7, 2),
        Some(other) => (*other, 2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(text: &str) -> Vec<String> {
        tokens(text).iter().map(Token::text).collect()
    }

    #[test]
    fn words_are_read_as_in_the_console() {
        assert_eq!(values("  SET a:1   b;c "), ["SET", "a:1", "b;c"]);
        assert_eq!(
            values(r#"SET "a b" '{"x": 1}' ''"#),
            ["SET", "a b", r#"{"x": 1}"#, ""]
        );
        assert_eq!(
            values(r#"ECHO "\x41\n\"\\" 'it\'s \n'"#),
            ["ECHO", "A\n\"\\", r"it's \n"]
        );
        assert_eq!(tokens(r#"GET "\xff""#)[1].value, [0xff]);
        assert!(tokens("GET \"a b")[1].open);
    }

    #[test]
    fn each_line_is_an_order() {
        let text = "# uno\nGET a\n\n  // dos\nSET b \"x\ny\"\r\nDEL é";
        let found: Vec<_> = statements(text).into_iter().map(|r| &text[r]).collect();
        assert_eq!(found, ["GET a", "SET b \"x\ny\"", "DEL é"]);
    }
}
