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

/// Comillas de los nombres.
pub(crate) fn quote(syntax: &Syntax) -> char {
    if syntax.backticks { '`' } else { '"' }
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
            || (text.len() > 1 && text.starts_with('#'))
    }

    pub fn is_space(&self) -> bool {
        self.text.trim().is_empty() || self.is_comment()
    }

    /// Un nombre entre comillas, aunque aún no se hayan cerrado.
    pub fn is_quoted(&self, syntax: &Syntax) -> bool {
        !self.word && self.text.starts_with(quote(syntax))
    }

    /// Un nombre, sin sus comillas.
    pub fn name(&self, syntax: &Syntax) -> Option<String> {
        if self.word {
            return Some(self.text.to_owned());
        }
        let quote = quote(syntax);
        let inside = self.text.strip_prefix(quote)?.strip_suffix(quote)?;
        let doubled = quote.to_string().repeat(2);
        Some(inside.replace(&doubled, &quote.to_string()))
    }
}
