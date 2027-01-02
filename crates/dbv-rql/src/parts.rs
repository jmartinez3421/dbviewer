//! Qué es cada palabra de una orden.

use crate::{
    commands::{Command, Family, find, parts as subcommands},
    lex::Token,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// El nombre de la orden.
    Name,
    /// `IF`, `AND`, `=` y `THEN`, que son de la aplicación.
    Glue,
    Key,
    /// El campo de un hash.
    Field,
    /// Una palabra fija, como `NX`.
    Option,
    Value,
}

/// Las órdenes que hay en una línea. Cada una es dónde empiezan y acaban sus palabras.
pub fn orders(tokens: &[Token]) -> Vec<std::ops::Range<usize>> {
    if !tokens.first().is_some_and(|token| token.is("IF")) {
        let whole = 0..tokens.len();
        return vec![whole];
    }
    let (mut found, mut start) = (Vec::new(), 1);
    let mut acting = false;
    let mut expected = false;
    for (at, token) in tokens.iter().enumerate().skip(1) {
        let then = token.is("THEN");
        let equals = !acting && token.is("=");
        if !then && !equals && !(expected && token.is("AND")) {
            continue;
        }
        if !expected {
            found.push(start..at);
        }
        expected = equals;
        acting |= then;
        start = at + 1;
    }
    if !expected {
        found.push(start..tokens.len());
    }
    found
}

/// Lo que es cada palabra de una línea.
pub fn parts(tokens: &[Token]) -> Vec<Part> {
    let orders = orders(tokens);
    let conditional = tokens.first().is_some_and(|token| token.is("IF"));
    let outside = if conditional { Part::Glue } else { Part::Value };
    let mut found = vec![outside; tokens.len()];
    for order in &orders {
        let words = &tokens[order.clone()];
        for (at, part) in found[order.clone()].iter_mut().enumerate() {
            *part = part_at(words, at);
        }
    }
    if conditional {
        // El valor que se espera va detrás del signo igual.
        for at in 1..tokens.len() {
            let inside = orders.iter().any(|order| order.contains(&at));
            if !inside && tokens[at - 1].is("=") {
                found[at] = Part::Value;
            }
        }
    }
    found
}

/// Lo que es una palabra de una orden, o lo que sería si se escribiera ahí.
pub fn part_at(words: &[Token], at: usize) -> Part {
    let values: Vec<_> = words.iter().map(|word| &word.value).collect();
    let Some(command) = find(&values) else {
        let first = words.first().map(Token::text).unwrap_or_default();
        let named = at == 0 || (at == 1 && subcommands(&first).next().is_some());
        return if named { Part::Name } else { Part::Value };
    };
    let Some(place) = at.checked_sub(command.words()) else {
        return Part::Name;
    };
    let written = words.get(at);
    let place = place_name(command, place);
    if place.contains("key") && place != "numkeys" {
        return Part::Key;
    }
    if matches!(place, "source" | "destination") && command.family != Family::Other {
        return Part::Key;
    }
    if command.family == Family::Hash && place == "field" {
        return Part::Field;
    }
    let options = command.options();
    let fixed = |word: &Token| options.iter().any(|option| word.is(option));
    match written.is_some_and(fixed) && !matches!(place, "member" | "element" | "value") {
        true => Part::Option,
        false => Part::Value,
    }
}

/// Cómo se llama lo que va en ese sitio. Vacío si puede ir cualquier cosa.
fn place_name(command: &Command, place: usize) -> &'static str {
    let fixed: Vec<_> = command.places().collect();
    if let Some(name) = fixed.get(place) {
        return name;
    }
    // «key [key …]» o «key field value [field value …]».
    let repeated = command.arguments.rsplit_once('[').map(|(_, last)| last);
    let Some(repeated) = repeated.and_then(|last| last.strip_suffix(" ...]")) else {
        return "";
    };
    let repeated: Vec<_> = repeated.split(' ').collect();
    let simple = command.arguments.matches('[').count() == 1;
    match simple {
        true => repeated[(place - fixed.len()) % repeated.len()],
        false => "",
    }
}

#[cfg(test)]
mod tests {
    use super::{Part::*, *};
    use crate::lex::tokens;

    #[track_caller]
    fn are(text: &str, expected: &[Part]) {
        assert_eq!(parts(&tokens(text)), expected, "{text}");
    }

    #[test]
    fn each_word_has_its_place() {
        are("hset k f v g w", &[Name, Key, Field, Value, Field, Value]);
        are("DEL a b c", &[Name, Key, Key, Key]);
        are(
            "SET k NX EX 10 nx",
            &[Name, Key, Value, Option, Value, Option],
        );
        are("CONFIG GET *", &[Name, Name, Value]);
        are("RENAME a b", &[Name, Key, Key]);
        are("KEYS a*", &[Name, Value]);
        are("nada x", &[Name, Value]);
    }

    #[test]
    fn a_condition_has_several_orders() {
        are(
            "IF HGET k f = \"a\" AND TYPE k = hash THEN HDEL k f THEN DEL k",
            &[
                Glue, Name, Key, Field, Glue, Value, Glue, Name, Key, Glue, Value, Glue, Name, Key,
                Field, Glue, Name, Key,
            ],
        );
        let words = tokens("IF GET AND = THEN THEN SET = \"THEN\"");
        let orders = orders(&words);
        assert_eq!(orders[0], 1..3);
    }
}
