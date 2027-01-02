//! Lo que hay que enviar al servidor.

use crate::{
    Problem,
    commands::{Command, find},
    lex::{Line, Token, lines},
};

/// Una orden como se envía: sus palabras.
pub type Words = Vec<Vec<u8>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    /// Dónde empieza en el texto.
    pub start: usize,
    /// Lo que se tiene que cumplir. Si no hay nada, es una orden de Redis tal cual.
    pub checks: Vec<Check>,
    /// Lo que se hace, todo junto.
    pub commands: Vec<Words>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Check {
    pub command: Words,
    pub expected: Expected,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Expected {
    /// La orden no devuelve nada.
    Nil,
    /// La orden devuelve esto, o un número igual.
    Value(Vec<u8>),
}

/// La clave con la que trabaja una orden, si se sabe.
pub fn key(words: &[Vec<u8>]) -> Option<&[u8]> {
    let place = find(words).map_or(0, |command: &Command| command.key);
    (place > 0).then(|| words.get(place).map(Vec::as_slice))?
}

/// Lee una orden o varias. No comprueba que existan: eso lo sabe el servidor.
pub fn plan(text: &str) -> Result<Vec<Order>, Problem> {
    let orders: Vec<_> = lines(text)
        .into_iter()
        .filter_map(|line| match line {
            Line::Order(tokens) => Some(order(&tokens)),
            Line::Comment(_) => None,
        })
        .collect::<Result<_, _>>()?;
    match orders.is_empty() {
        true => Err(Problem::new(0..text.len(), "No hay ninguna orden.")),
        false => Ok(orders),
    }
}

fn order(tokens: &[Token]) -> Result<Order, Problem> {
    if let Some(open) = tokens.iter().find(|token| token.open) {
        let message = "Falta cerrar estas comillas.";
        return Err(Problem::new(open.range.clone(), message));
    }
    let first = &tokens[0];
    let values = |tokens: &[Token]| tokens.iter().map(|token| token.value.clone()).collect();
    let mut order = Order {
        start: first.range.start,
        checks: Vec::new(),
        commands: Vec::new(),
    };
    if !first.is("IF") {
        order.commands.push(values(tokens));
        return Ok(order);
    }
    let end = tokens[tokens.len() - 1].range.end;
    let missing = |what: &str| Problem::new(first.range.start..end, what);
    let mut rest = &tokens[1..];
    loop {
        let equals = rest.iter().position(|token| token.is("="));
        let equals = equals
            .filter(|at| *at > 0)
            .ok_or_else(|| missing("Falta con qué se compara: IF orden = valor THEN orden."))?;
        let expected = rest.get(equals + 1);
        let expected = expected.ok_or_else(|| missing("Falta el valor detrás del signo igual."))?;
        order.checks.push(Check {
            command: values(&rest[..equals]),
            expected: match expected.is("nil") {
                true => Expected::Nil,
                false => Expected::Value(expected.value.clone()),
            },
        });
        rest = &rest[equals + 2..];
        match rest.first() {
            Some(next) if next.is("AND") => rest = &rest[1..],
            Some(next) if next.is("THEN") => break,
            _ => return Err(missing("Detrás del valor va THEN y lo que hay que hacer.")),
        }
    }
    for command in rest[1..].split(|token| token.is("THEN")) {
        if command.is_empty() {
            return Err(missing("Detrás de THEN va lo que hay que hacer."));
        }
        order.commands.push(values(command));
    }
    Ok(order)
}

/// Algo que casi seguro está mal en una línea.
pub fn problem(text: &str) -> Option<Problem> {
    let orders = match plan(text) {
        Ok(orders) => orders,
        Err(problem) => return Some(problem),
    };
    let tokens = crate::lex::tokens(text);
    if orders.len() != 1 {
        return None;
    }
    for range in crate::parts::orders(&tokens) {
        let words = &tokens[range];
        let values: Vec<_> = words.iter().map(|token| &token.value).collect();
        let (Some(first), Some(last)) = (words.first(), words.last()) else {
            continue;
        };
        let doubt = |range, message: String| {
            Some(Problem {
                doubtful: true,
                ..Problem::new(range, message)
            })
        };
        let Some(command) = find(&values) else {
            let name = first.text();
            let mut subcommands = crate::commands::parts(&name).peekable();
            if subcommands.peek().is_none() {
                return doubt(
                    first.range.clone(),
                    format!("No se conoce la orden «{name}»."),
                );
            }
            return match words.get(1) {
                Some(word) => doubt(
                    word.range.clone(),
                    format!("{} no tiene «{}».", name.to_uppercase(), word.text()),
                ),
                None => doubt(first.range.clone(), "Falta la segunda palabra.".into()),
            };
        };
        let count = words.len() as i32;
        let fits = match command.arity {
            exact if exact >= 0 => count == exact,
            least => count >= -least,
        };
        if !fits {
            let whole = first.range.start..last.range.end;
            let usage = format!("Se escribe {} {}", command.name, command.arguments);
            return doubt(whole, usage.trim_end().to_owned());
        }
    }
    let last = tokens.last()?;
    if !last.quoted && last.value.len() > 1 && last.value.ends_with(b";") {
        let at = last.range.end - 1;
        let message = "En Redis no se separa con punto y coma: formaría parte de la palabra.";
        return Some(Problem {
            doubtful: true,
            ..Problem::new(at..at + 1, message)
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Words {
        text.split(' ')
            .map(|word| word.as_bytes().to_vec())
            .collect()
    }

    #[test]
    fn a_condition_is_checked_before_acting() {
        let text = "IF GET k = \"nil\" AND EXISTS k2 = 0 THEN DEL k THEN SET k2 THEN THEN PING";
        assert!(plan(text).is_err());
        let text = "# x\nIF GET k = \"nil\" AND GET b = nil THEN DEL k THEN SET k2 \"THEN\"";
        let order = plan(text).unwrap().remove(0);
        assert_eq!(order.start, 4);
        assert_eq!(order.checks[0].expected, Expected::Value(b"nil".to_vec()));
        assert_eq!(order.checks[1].expected, Expected::Nil);
        assert_eq!(order.commands, [words("DEL k"), words("SET k2 THEN")]);
        for wrong in [
            "IF",
            "IF GET k",
            "IF GET k =",
            "IF GET k = 1",
            "IF GET k = 1 THEN",
        ] {
            assert!(plan(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn several_orders_are_read_together() {
        let orders = plan("GET a\nSET b 'c d'").unwrap();
        assert_eq!(orders[1].start, 6);
        assert_eq!(key(&orders[1].commands[0]), Some(&b"b"[..]));
        assert_eq!(key(&words("PING")), None);
        assert!(plan(" # nada").is_err());
    }

    #[test]
    fn likely_mistakes_are_marked() {
        let message = |text| problem(text).map(|problem| problem.message);
        assert_eq!(message("GET a"), None);
        assert_eq!(message("IF TYPE a = hash THEN DEL a"), None);
        assert!(message("GTE a").unwrap().contains("GTE"));
        assert!(message("GET a b").unwrap().contains("GET key"));
        assert!(message("CONFIG GTE a").unwrap().contains("GTE"));
        assert!(message("GET a;").unwrap().contains("punto y coma"));
        assert!(message("IF GTE a = 1 THEN DEL a").is_some());
        assert!(!problem("GET \"a").unwrap().doubtful);
    }
}
