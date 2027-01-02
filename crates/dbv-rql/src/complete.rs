//! Qué se puede escribir en un punto de un texto. Mira solo lo que hay delante.

use crate::{
    commands::{Command, Family, find},
    lex::{Line, Token, lines},
    parts::{Part, orders, part_at},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    /// Dónde empieza lo que se está escribiendo, con su comilla.
    pub start: usize,
    /// Dónde acaba lo que hay que sustituir.
    pub end: usize,
    /// Lo que ya se ha escrito, sin comillas.
    pub prefix: String,
    /// Ha abierto unas comillas.
    pub quoted: bool,
    pub place: Place,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// El nombre de una orden.
    Name,
    /// La segunda palabra de una orden que tiene varias.
    Second(String),
    /// Una clave de las que sirven para esa orden.
    Key(Family),
    /// Un campo de ese hash.
    Field(Vec<u8>),
    /// Las palabras fijas que quedan por poner.
    Options(Vec<&'static str>),
}

/// Las palabras de la línea hasta el cursor, sin la que se está escribiendo.
struct Before {
    tokens: Vec<Token>,
    current: Option<Token>,
}

fn before(text: &str, cursor: usize) -> Option<Before> {
    let text = text.get(..cursor)?;
    let line = lines(text).pop();
    let mut tokens = match line {
        // En un comentario no hay nada que sugerir.
        Some(Line::Comment(range)) if !text[range.start..].contains('\n') => return None,
        Some(Line::Order(tokens)) => tokens,
        _ => Vec::new(),
    };
    // La última línea puede estar vacía todavía.
    if let Some(last) = tokens.last()
        && !last.open
        && text[last.range.end..].contains('\n')
    {
        tokens.clear();
    }
    let current = tokens.pop_if(|last| last.open || last.range.end == cursor);
    Some(Before { tokens, current })
}

/// Las palabras de la orden que se está escribiendo.
fn order(tokens: &[Token]) -> &[Token] {
    let Some(last) = orders(tokens).pop() else {
        return &[];
    };
    &tokens[last.start.min(tokens.len())..]
}

pub fn context(text: &str, cursor: usize) -> Option<Context> {
    let Before { tokens, current } = before(text, cursor)?;
    if tokens.last().is_some_and(|last| last.is("=")) && tokens[0].is("IF") {
        return None;
    }
    let words = order(&tokens);
    let place = match words.first() {
        None => Place::Name,
        Some(first) => {
            let values: Vec<_> = words.iter().map(|word| &word.value).collect();
            match find(&values) {
                None if words.len() == 1 => Place::Second(first.text()),
                None => return None,
                Some(command) => inside(command, words)?,
            }
        }
    };
    let start = current.as_ref().map_or(cursor, |token| token.range.start);
    let quoted = current.as_ref().is_some_and(|token| token.quoted);
    let rest = text[cursor..].bytes();
    let more = match quoted {
        // Se sustituye también la comilla que puso el editor.
        true => usize::from(text[cursor..].starts_with(['"', '\''])),
        false => rest.take_while(|byte| !byte.is_ascii_whitespace()).count(),
    };
    Some(Context {
        start,
        end: cursor + more,
        prefix: current.map(|token| token.text()).unwrap_or_default(),
        quoted,
        place,
    })
}

fn inside(command: &Command, words: &[Token]) -> Option<Place> {
    Some(match part_at(words, words.len()) {
        // Lo que se busca suele empezar como alguna clave.
        _ if command.name == "KEYS" => Place::Key(Family::Other),
        Part::Key => Place::Key(command.family),
        Part::Field => Place::Field(words.get(command.key)?.value.clone()),
        _ => {
            let left = command.options().into_iter();
            let left = left.filter(|option| !words.iter().any(|word| word.is(option)));
            let needed = command.words() + command.places().count();
            let left: Vec<_> = left.collect();
            if left.is_empty() || words.len() < needed {
                return None;
            }
            Place::Options(left)
        }
    })
}

/// La orden que se está escribiendo y por qué argumento va, para recordar cómo sigue. De los que
/// son opcionales, el primero.
pub fn call(text: &str, cursor: usize) -> Option<(&'static Command, usize)> {
    let Before { tokens, .. } = before(text, cursor)?;
    let values: Vec<_> = order(&tokens).iter().map(|word| &word.value).collect();
    let command = find(&values)?;
    let written = values.len() - command.words();
    Some((command, written.min(command.places().count())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La barra es el cursor.
    fn at(text: &str) -> Option<Context> {
        let cursor = text.find('|').unwrap();
        context(&text.replace('|', ""), cursor)
    }

    #[track_caller]
    fn is(text: &str, place: Place, prefix: &str) {
        let found = at(text).unwrap();
        assert_eq!(
            (found.place, found.prefix.as_str()),
            (place, prefix),
            "{text}"
        );
    }

    #[test]
    fn the_argument_being_written_is_known() {
        let at = |text: &str| call(text, text.len()).map(|(command, at)| (command.name, at));
        assert_eq!(at("hget "), Some(("HGET", 0)));
        assert_eq!(at("hget a n"), Some(("HGET", 1)));
        assert_eq!(at("config get x"), Some(("CONFIG GET", 0)));
        assert_eq!(at("SET a 1 EX 2"), Some(("SET", 2)));
        assert_eq!(at("nada "), None);
    }

    #[test]
    fn the_place_depends_on_what_is_before() {
        is("|", Place::Name, "");
        is("GET a\nhg|", Place::Name, "hg");
        is("GET a\n|", Place::Name, "");
        is("config |", Place::Second("config".into()), "");
        is("HGET cli|", Place::Key(Family::Hash), "cli");
        is("DEL a \"b c|\"", Place::Key(Family::Other), "b c");
        is("HGET cli:1 no|", Place::Field(b"cli:1".to_vec()), "no");
        is(
            "IF GET a = 1 THEN HDEL h |",
            Place::Field(b"h".to_vec()),
            "",
        );
        is(
            "SET a b N|",
            Place::Options(
                at("SET a b |")
                    .map(|c| match c.place {
                        Place::Options(all) => all,
                        _ => unreachable!(),
                    })
                    .unwrap(),
            ),
            "N",
        );
        assert_eq!(at("# GE|"), None);
        assert_eq!(at("SET a |"), None);
        assert_eq!(at("IF GET a = |"), None);
        let found = at("DEL \"b|\"").unwrap();
        assert_eq!((found.start, found.end, found.quoted), (4, 7, true));
    }

    #[test]
    fn the_current_order_is_known() {
        assert_eq!(call("GET a\nhset k ", 13).unwrap().0.name, "HSET");
        assert!(call("hset", 4).is_none());
    }
}
