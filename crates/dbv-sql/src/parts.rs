//! Partes de una sentencia, con su sitio en el texto.

use std::ops::Range;

use dbv_core::capabilities::Syntax;

use crate::split::{Token, tokens};

pub(crate) struct Part<'a> {
    pub text: &'a str,
    pub range: Range<usize>,
    pub word: bool,
}

/// Todo lo que hay en `range`, espacios incluidos.
pub(crate) fn parts<'a>(
    text: &'a str,
    range: Range<usize>,
    syntax: &'a Syntax,
) -> impl Iterator<Item = Part<'a>> {
    let start = range.start;
    tokens(&text[range], syntax).map(move |(token, at)| {
        let range = start + at.start..start + at.end;
        Part {
            text: &text[range.clone()],
            range,
            word: matches!(token, Token::Word(_)),
        }
    })
}

/// Comillas de los nombres, las de abrir y las de cerrar.
pub(crate) fn quotes(syntax: &Syntax) -> (char, char) {
    match (syntax.backticks, syntax.brackets) {
        (true, _) => ('`', '`'),
        (_, true) => ('[', ']'),
        _ => ('"', '"'),
    }
}

/// Con qué se cierra lo que se abrió así, si es un nombre. SQL Server admite los dos.
pub(crate) fn closing(open: char, syntax: &Syntax) -> Option<char> {
    let (own, close) = quotes(syntax);
    match open {
        _ if open == own => Some(close),
        '"' if syntax.brackets => Some('"'),
        _ => None,
    }
}

impl Part<'_> {
    pub fn is(&self, word: &str) -> bool {
        self.word && self.text.eq_ignore_ascii_case(word)
    }

    pub fn is_any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is(word))
    }

    pub fn is_comment(&self) -> bool {
        let text = self.text;
        text.starts_with("--")
            || (text.starts_with("/*") && !text.starts_with("/*!"))
            || (!self.word && text.len() > 1 && text.starts_with('#'))
    }

    pub fn is_space(&self) -> bool {
        self.text.trim().is_empty() || self.is_comment()
    }

    /// Un nombre entre comillas, aunque aún no se hayan cerrado.
    pub fn is_quoted(&self, syntax: &Syntax) -> bool {
        let first = self.text.chars().next();
        !self.word && first.is_some_and(|first| closing(first, syntax).is_some())
    }

    /// Un nombre, sin sus comillas.
    pub fn name(&self, syntax: &Syntax) -> Option<String> {
        if self.word {
            return Some(self.text.to_owned());
        }
        let open = self.text.chars().next()?;
        let close = closing(open, syntax)?;
        let inside = self.text.strip_prefix(open)?.strip_suffix(close)?;
        let close = close.to_string();
        Some(inside.replace(&close.repeat(2), &close))
    }
}
