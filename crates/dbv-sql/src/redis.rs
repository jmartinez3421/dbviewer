//! Las mismas respuestas para las órdenes de Redis.

use std::ops::Range;

use dbv_rql::{
    commands::{self, Command},
    complete, effect,
    lex::{self, Line},
    parts::{Part, parts},
    plan, source, write,
};

use crate::{
    check::{Problem, Severity, similar},
    effect::Danger,
    format::Formatted,
    functions::Function,
    roles::{Name, Role, Statement, TableUse},
};

pub fn first_word(text: &str) -> Option<String> {
    Some(lex::tokens(text).first()?.text())
}

pub fn read(text: &str, range: Range<usize>) -> Statement {
    let start = range.start;
    let moved = |range: &Range<usize>| start + range.start..start + range.end;
    let mut statement = Statement {
        opaque: true,
        ..Statement::default()
    };
    for line in lex::lines(&text[range.clone()]) {
        let tokens = match line {
            Line::Comment(range) => {
                statement.roles.push((moved(&range), Role::Comment));
                continue;
            }
            Line::Order(tokens) => tokens,
        };
        for (token, part) in tokens.iter().zip(parts(&tokens)) {
            let number = || {
                let text = std::str::from_utf8(&token.value).ok();
                text.is_some_and(|text| text.parse::<f64>().is_ok())
            };
            let role = match part {
                Part::Name => Role::Function,
                Part::Glue | Part::Option => Role::Keyword,
                Part::Key => Role::Table,
                Part::Field => Role::Column,
                Part::Value if token.quoted => Role::String,
                Part::Value if number() => Role::Number,
                Part::Value => Role::Plain,
            };
            let name = || Name {
                text: write::name(&token.value),
                // Siempre se distinguen las mayúsculas.
                quoted: true,
                range: moved(&token.range),
            };
            match part {
                Part::Key => statement.tables.push(TableUse {
                    path: vec![name()],
                    alias: None,
                }),
                Part::Field => statement.columns.push(vec![name()]),
                _ => {}
            }
            statement.roles.push((moved(&token.range), role));
        }
    }
    statement.data = source::read(&text[range]).is_some();
    statement
}

pub fn problem(text: &str, range: Range<usize>) -> Option<Problem> {
    let segment = &text[range.clone()];
    let order = lex::statements(segment).into_iter().next()?;
    let start = range.start + order.start;
    let order = &segment[order];
    let found = plan::problem(order)?;
    let severity = match found.doubtful {
        true => Severity::Warning,
        false => Severity::Error,
    };
    let place = start + found.range.start..start + found.range.end;
    let written = text[place.clone()].to_owned();
    let problem = Problem::new(place, severity, found.message);
    if !found.doubtful || written.contains(char::is_whitespace) {
        return Some(problem);
    }
    if written == ";" {
        return Some(Problem {
            fix: Some(String::new()),
            ..problem
        });
    }
    // Una errata en el nombre, o en su segunda palabra.
    let words = lex::tokens(order);
    let first = words.first()?.text();
    let second = found.range.start > 0 && !words[0].is("IF");
    let names: Vec<&str> = match second {
        true => commands::parts(&first).collect(),
        false => commands::all()
            .iter()
            .filter_map(|command| command.name.split(' ').next())
            .collect(),
    };
    Some(match similar(&written, names.into_iter()) {
        Some(other) => problem.or_else(other, other),
        None => problem,
    })
}

pub fn format(text: &str) -> Formatted {
    let mut out = String::with_capacity(text.len());
    let (mut copied, mut skipped) = (0, 0);
    for range in lex::statements(text) {
        let original = &text[range.clone()];
        out.push_str(&text[copied..range.start]);
        out.push_str(&dbv_rql::format::format(original).unwrap_or_else(|| {
            skipped += 1;
            original.to_owned()
        }));
        copied = range.end;
    }
    out.push_str(&text[copied..]);
    Formatted { text: out, skipped }
}

pub fn danger(text: &str) -> Option<Danger> {
    Some(match effect::danger(text)? {
        effect::Danger::DeletesAll => Danger::DeletesAll,
        effect::Danger::Stops => Danger::Drops,
    })
}

fn signature(command: &Command) -> Function {
    Function {
        name: command.name,
        arguments: Some(command.usage()),
    }
}

pub fn function(name: &str) -> Option<Function> {
    commands::find(&[name]).map(signature)
}

pub fn call(text: &str, cursor: usize) -> Option<(Function, usize)> {
    complete::call(text, cursor).map(|(command, at)| (signature(command), at))
}

#[cfg(test)]
mod tests {
    use dbv_core::capabilities::Syntax;

    use crate::{check, format, roles, secret, source, split};

    const SYNTAX: &Syntax = &Syntax::REDIS;

    #[test]
    fn mistakes_are_located_and_fixed() {
        let text = "GET a\n# x\nHGTE b c\nconfig gte x\nGET a;";
        let all = roles::segments(text, SYNTAX).into_iter();
        let found = all.filter_map(|range| check::problem(text, range, SYNTAX));
        let found: Vec<_> = found
            .map(|problem| (&text[problem.range], problem.fix.unwrap()))
            .collect();
        let expected = [("HGTE", "HGET"), ("gte", "GET"), (";", "")];
        assert_eq!(found, expected.map(|(a, b)| (a, b.to_owned())));
    }

    #[test]
    fn keys_are_tables_and_fields_are_columns() {
        let text = "PING\n# x\nHGET 'a b' c";
        let all = roles::segments(text, SYNTAX);
        let found = roles::read(text, all[1].clone(), SYNTAX);
        assert_eq!(&text[found.tables[0].path[0].range.clone()], "'a b'");
        assert_eq!(found.tables[0].path[0].text, "a b");
        assert_eq!(found.columns[0][0].text, "c");
        assert_eq!(found.roles.len(), 4);
    }

    #[test]
    fn a_script_has_an_order_in_each_line() {
        let text = "get a\n\n# x\nhgetall  b\n";
        assert_eq!(split::statements(text, SYNTAX).len(), 2);
        let formatted = format::format(text, SYNTAX);
        assert_eq!(formatted.text, "GET a\n\n# x\nHGETALL b\n");
        let clean = secret::without_secrets("AUTH x\nGET a".into(), SYNTAX);
        assert!(clean.starts_with("# Aquí") && clean.ends_with("GET a"));
        assert_eq!(
            source::single_table("hgetall  b", SYNTAX).as_deref(),
            Some("b")
        );
        assert!(split::statement_is("# x\nget a", "GET", SYNTAX));
    }
}
