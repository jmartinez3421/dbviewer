//! Da a una orden su forma habitual: el nombre en mayúsculas y un espacio entre palabras.

use crate::{
    lex::tokens,
    parts::{Part, parts},
};

/// `None` si tiene comillas sin cerrar.
pub fn format(text: &str) -> Option<String> {
    let tokens = tokens(text);
    if tokens.is_empty() || tokens.iter().any(|token| token.open) {
        return None;
    }
    let words = tokens.iter().zip(parts(&tokens)).map(|(token, part)| {
        let written = &text[token.range.clone()];
        match part {
            Part::Name | Part::Glue | Part::Option if !token.quoted => written.to_ascii_uppercase(),
            _ => written.to_owned(),
        }
    });
    Some(words.collect::<Vec<_>>().join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_fixed_changes() {
        let formatted = |text| format(text).unwrap();
        assert_eq!(formatted("hset  k f  'a  b'"), "HSET k f 'a  b'");
        assert_eq!(formatted("set nx xx ex 10"), "SET nx xx EX 10");
        assert_eq!(
            formatted("if get a = 1 then del a"),
            "IF GET a = 1 THEN DEL a"
        );
        assert_eq!(format("get 'a"), None);
    }
}
