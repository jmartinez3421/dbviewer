//! Las mismas respuestas para el lenguaje de MongoDB.

use std::ops::Range;

use dbv_mql::{
    effect, lex,
    methods::any,
    operators::{ACCUMULATORS, EXPRESSIONS, PUSH, QUERY, STAGES, TOP, UPDATE},
    plan::plan,
    roles,
};

use crate::{
    check::{Problem, Severity, similar},
    effect::Danger,
    format::Formatted,
    functions::Function,
    roles::{Name, Role, Statement, TableUse},
};

pub fn first_word(text: &str) -> Option<&str> {
    let first = lex::tokens(text).into_iter().find(lex::Token::is_code)?;
    (first.kind == lex::Kind::Word).then_some(first.text)
}

pub fn read(text: &str, range: Range<usize>) -> Statement {
    let found = roles::read(text, range);
    let name = |named: roles::Named| Name {
        text: named.text,
        // Siempre se distinguen las mayúsculas.
        quoted: true,
        range: named.range,
    };
    let tables = found.collection.map(|used| TableUse {
        path: used
            .database
            .into_iter()
            .chain([used.collection])
            .map(name)
            .collect(),
        alias: None,
    });
    let fields = found
        .roles
        .iter()
        .filter(|(_, role)| *role == roles::Role::Field);
    let columns = fields.map(|(range, _)| {
        let written = text[range.clone()].trim_matches(['"', '\'', '`']);
        vec![name(roles::Named {
            text: written.trim_start_matches('$').to_owned(),
            range: range.clone(),
        })]
    });
    Statement {
        columns: columns.collect(),
        data: found.reads,
        tables: tables.into_iter().collect(),
        // Los campos se deducen de una muestra: puede haber otros.
        opaque: true,
        roles: found
            .roles
            .into_iter()
            .map(|(range, role)| (range, like(role)))
            .collect(),
        ..Statement::default()
    }
}

fn like(role: roles::Role) -> Role {
    match role {
        roles::Role::Keyword | roles::Role::Operator => Role::Keyword,
        roles::Role::Method | roles::Role::Constructor => Role::Function,
        roles::Role::Database => Role::Schema,
        roles::Role::Collection => Role::Table,
        roles::Role::Field => Role::Column,
        roles::Role::Text | roles::Role::Regex => Role::String,
        roles::Role::Number => Role::Number,
        roles::Role::Comment => Role::Comment,
        roles::Role::Punctuation => Role::Punctuation,
        roles::Role::Plain => Role::Plain,
    }
}

pub fn problem(text: &str, range: Range<usize>) -> Option<Problem> {
    let segment = &text[range.clone()];
    let skipped = segment.len()
        - segment
            .trim_start_matches([';', ' ', '\t', '\r', '\n'])
            .len();
    let range = range.start + skipped..range.end;
    let statement = &text[range.clone()];
    if !lex::tokens(statement).iter().any(lex::Token::is_code) {
        return None;
    }
    if let Err(wrong) = plan(statement) {
        let place = range.start + wrong.range.start..range.start + wrong.range.end;
        return Some(Problem::new(place, Severity::Error, wrong.message));
    }
    // El servidor puede conocer operadores nuevos: solo se señalan las erratas.
    let known = [TOP, QUERY, UPDATE, PUSH, STAGES, ACCUMULATORS, EXPRESSIONS].concat();
    let roles = roles::read(text, range).roles;
    let mut operators = roles
        .into_iter()
        .filter(|(_, role)| *role == roles::Role::Operator);
    operators.find_map(|(range, _)| {
        let written = text[range.clone()].trim_matches(['"', '\'', '`']);
        if known.contains(&written) {
            return None;
        }
        let other = similar(written, known.iter().copied())?;
        let what = format!("No se conoce «{written}».");
        let quote = text[range.clone()].chars().next().filter(|c| *c != '$');
        let quote = quote.map(String::from).unwrap_or_default();
        let fix = format!("{quote}{other}{quote}");
        Some(Problem::new(range, Severity::Warning, what).or_else(other, fix))
    })
}

pub fn format(text: &str) -> Formatted {
    let mut out = String::with_capacity(text.len() * 2);
    let (mut copied, mut skipped) = (0, 0);
    for range in dbv_mql::split::statements(text) {
        let original = &text[range.clone()];
        out.push_str(&text[copied..range.start]);
        out.push_str(&dbv_mql::format::format(original).unwrap_or_else(|| {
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
        effect::Danger::UpdatesAll => Danger::UpdatesAll,
        effect::Danger::DeletesAll => Danger::DeletesAll,
        effect::Danger::Drops => Danger::Drops,
        effect::Danger::Replaces => Danger::Replaces,
    })
}

fn signature(method: &dbv_mql::methods::Method) -> Function {
    Function {
        name: method.name,
        arguments: Some(method.arguments),
    }
}

pub fn function(name: &str) -> Option<Function> {
    any(name).map(signature)
}

pub fn call(text: &str, cursor: usize) -> Option<(Function, usize)> {
    let (method, argument) = dbv_mql::complete::call(text, cursor)?;
    Some((signature(method), argument))
}

#[cfg(test)]
mod tests {
    use dbv_core::capabilities::Syntax;

    use super::*;
    use crate::{check, format, roles as sql, secret, split};

    const SYNTAX: &Syntax = &Syntax::MONGODB;

    #[test]
    fn errors_are_located_in_the_whole_text() {
        let text = "db.a.find({});\n// ya\ndb.b.find({ x: })\n;";
        let all = sql::segments(text, SYNTAX);
        let found: Vec<_> = all
            .into_iter()
            .filter_map(|range| check::problem(text, range, SYNTAX))
            .collect();
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].range,
            text.find("})")
                .map(|at| {
                    let at = text[at + 2..].find("})").unwrap() + at + 2;
                    at..at + 1
                })
                .unwrap()
        );
    }

    #[test]
    fn misspelled_operators_are_marked() {
        let text = "db.a.find({ x: { '$exsits': true, $nuevo: 1 } })";
        let found = check::problem(text, 0..text.len(), SYNTAX).unwrap();
        assert_eq!(found.severity, Severity::Warning);
        assert_eq!(found.fix.as_deref(), Some("'$exists'"));
    }

    #[test]
    fn collections_are_tables() {
        let text = "; db.getSiblingDB('t')['a b'].find({ 'x.y': '$z' })";
        let found = sql::read(text, 0..text.len(), SYNTAX);
        let path: Vec<_> = found.tables[0]
            .path
            .iter()
            .map(|name| &text[name.range.clone()])
            .collect();
        assert_eq!(path, ["t", "a b"]);
        let columns: Vec<_> = found
            .columns
            .iter()
            .map(|path| path[0].text.as_str())
            .collect();
        assert_eq!(columns, ["x.y", "z"]);
        assert!(found.data && found.opaque);
    }

    #[test]
    fn the_rest_of_the_script_is_kept() {
        let text = "db.a.find({x:1});\n\ndb.b.find( ) // dos\n";
        let found = format::format(text, SYNTAX);
        assert_eq!(found.text, "db.a.find({ x: 1 });\n\ndb.b.find() // dos\n");
        assert_eq!(found.skipped, 0);
        let text = "db.runCommand({ createUser: 'a', pwd: 'b' });\ndb.a.find()";
        let clean = secret::without_secrets(text.into(), SYNTAX);
        assert!(clean.starts_with("// Aquí") && clean.ends_with("db.a.find()"));
        assert!(split::statement_is(
            "/* x */ explain db.a.find()",
            "explain",
            SYNTAX
        ));
    }
}
