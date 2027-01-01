//! Partes de un texto, sin entender todavía lo que dicen.

use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Space,
    Comment,
    Word,
    Number,
    /// Entre comillas simples, dobles o acentos graves.
    Text,
    /// `/patrón/opciones`.
    Regex,
    Symbol,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token<'a> {
    pub kind: Kind,
    pub text: &'a str,
    pub range: Range<usize>,
    /// Le falta el cierre.
    pub open: bool,
}

impl Token<'_> {
    /// Dice algo: no es un espacio ni un comentario.
    pub fn is_code(&self) -> bool {
        !matches!(self.kind, Kind::Space | Kind::Comment)
    }

    pub fn is(&self, symbol: &str) -> bool {
        self.kind == Kind::Symbol && self.text == symbol
    }

    pub fn is_word(&self, word: &str) -> bool {
        self.kind == Kind::Word && self.text == word
    }
}

/// Todas las partes de un texto, en orden y sin dejarse nada.
pub fn tokens(text: &str) -> Vec<Token<'_>> {
    tokens_in(text, 0..text.len())
}

/// Las de un trozo, con sus posiciones en el texto entero.
pub fn tokens_in(text: &str, range: Range<usize>) -> Vec<Token<'_>> {
    let mut found: Vec<Token<'_>> = Vec::new();
    // Detrás de un valor, una barra es una división y no empieza una expresión regular.
    let mut after_value = false;
    let mut at = range.start;
    while at < range.end {
        let (kind, length, open) = next(&text[at..range.end], after_value);
        let range = at..at + length;
        let token = Token {
            kind,
            text: &text[range.clone()],
            range,
            open,
        };
        if token.is_code() {
            after_value = match kind {
                Kind::Symbol => matches!(token.text, ")" | "]" | "}"),
                _ => true,
            };
        }
        at += length;
        found.push(token);
    }
    found
}

pub fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn next(rest: &str, after_value: bool) -> (Kind, usize, bool) {
    let first = rest.chars().next().unwrap_or_default();
    let run = |accept: fn(char) -> bool| rest.find(|c| !accept(c)).unwrap_or(rest.len());
    match first {
        c if c.is_whitespace() => (Kind::Space, run(char::is_whitespace), false),
        '/' if rest.starts_with("//") => {
            (Kind::Comment, rest.find('\n').unwrap_or(rest.len()), false)
        }
        '/' if rest.starts_with("/*") => match rest[2..].find("*/") {
            Some(end) => (Kind::Comment, end + 4, false),
            None => (Kind::Comment, rest.len(), true),
        },
        '/' if !after_value => match regex(rest) {
            Some(length) => (Kind::Regex, length, false),
            None => (Kind::Symbol, 1, false),
        },
        '"' | '\'' | '`' => quoted(rest, first),
        '0'..='9' => (Kind::Number, number(rest), false),
        '.' if rest[1..].starts_with(|c: char| c.is_ascii_digit()) && !after_value => {
            (Kind::Number, number(rest), false)
        }
        c if is_name(c) => (Kind::Word, run(is_name), false),
        c => (Kind::Symbol, c.len_utf8(), false),
    }
}

/// Un texto sin cerrar termina en su línea, para no arrastrar a las demás.
fn quoted(rest: &str, quote: char) -> (Kind, usize, bool) {
    let mut chars = rest.char_indices().skip(1);
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '\n' if quote != '`' => return (Kind::Text, at, true),
            c if c == quote => return (Kind::Text, at + 1, false),
            _ => {}
        }
    }
    (Kind::Text, rest.len(), true)
}

fn regex(rest: &str) -> Option<usize> {
    let mut class = false;
    let mut chars = rest.char_indices().skip(1);
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '\n' => return None,
            '[' => class = true,
            ']' => class = false,
            '/' if !class => {
                let flags = &rest[at + 1..];
                let end = flags.find(|c: char| !c.is_ascii_alphabetic());
                return Some(at + 1 + end.unwrap_or(flags.len()));
            }
            _ => {}
        }
    }
    None
}

fn number(rest: &str) -> usize {
    let bytes = rest.as_bytes();
    let mut at = 0;
    while let Some(byte) = bytes.get(at) {
        let sign = matches!(byte, b'+' | b'-')
            && matches!(bytes[at - 1], b'e' | b'E')
            && !rest.starts_with("0x");
        if !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_') || (at > 0 && sign)) {
            break;
        }
        at += 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(Kind, &str)> {
        let code = tokens(text).into_iter().filter(Token::is_code);
        code.map(|token| (token.kind, token.text)).collect()
    }

    #[test]
    fn nothing_is_left_out() {
        for text in [
            "db.a.find({ 'ñ': /a[/]b/i }) // fin\n/* sin cerrar",
            "\"sin cerrar\n'x\\'",
            "1.5e-3 - .5 / 2",
            "¿日本?",
            "",
        ] {
            let joined: String = tokens(text).iter().map(|token| token.text).collect();
            assert_eq!(joined, text);
        }
    }

    #[test]
    fn a_slash_is_a_regex_only_where_a_value_fits() {
        assert_eq!(kinds("{a: /x/i}")[3], (Kind::Regex, "/x/i"));
        assert_eq!(kinds("4 / 2 / 1")[1], (Kind::Symbol, "/"));
    }

    #[test]
    fn numbers_keep_their_exponent() {
        assert_eq!(kinds("1.5e-3")[0], (Kind::Number, "1.5e-3"));
        assert_eq!(kinds("3-1").len(), 3);
    }
}
