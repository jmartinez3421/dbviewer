//! Qué es cada palabra de una orden. Sirve también para lo que está a medio escribir.

use std::ops::Range;

use crate::lex::{Kind, Token, tokens_in};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Keyword,
    /// `find`, `aggregate`…
    Method,
    /// `ObjectId`, `ISODate`…
    Constructor,
    Database,
    Collection,
    Field,
    /// `$gt`, `$match`…
    Operator,
    Text,
    Regex,
    Number,
    Comment,
    Punctuation,
    Plain,
}

/// Una colección, como está escrita.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    pub database: Option<Named>,
    pub collection: Named,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// Sin las comillas.
    pub text: String,
    /// Sin las comillas.
    pub range: Range<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Statement {
    /// Qué es cada parte, en orden y sin los espacios.
    pub roles: Vec<(Range<usize>, Role)>,
    pub collection: Option<Use>,
    /// Solo lee.
    pub reads: bool,
}

pub(crate) fn bare<'a>(token: &Token<'a>) -> &'a str {
    match token.kind {
        Kind::Text => {
            let inside = &token.text[1..];
            match token.open {
                true => inside,
                false => &inside[..inside.len() - 1],
            }
        }
        _ => token.text,
    }
}

/// Lo que hacen las órdenes que solo leen.
const READS: &[&str] = &[
    "aggregate",
    "count",
    "countDocuments",
    "distinct",
    "estimatedDocumentCount",
    "find",
    "findOne",
    "getIndexes",
    "stats",
];

/// Analiza una orden, que puede tener delante el separador de la anterior.
pub fn read(text: &str, range: Range<usize>) -> Statement {
    let mut found = Statement::default();
    let all = tokens_in(text, range);
    let mut code: Vec<Token<'_>> = Vec::new();
    for token in all {
        match token.kind {
            Kind::Space => {}
            Kind::Comment => found.roles.push((token.range, Role::Comment)),
            _ => code.push(token),
        }
    }
    let mut database = None;
    let mut collection: Option<Named> = None;
    let mut depth = 0usize;
    let mut called = false;
    let first = code.iter().position(|token| !token.is(";")).unwrap_or(0);
    for (index, token) in code.iter().enumerate() {
        let before = |n: usize| index.checked_sub(n).map(|at| &code[at]);
        let after = code.get(index + 1);
        let followed = |symbol: &str| after.is_some_and(|token| token.is(symbol));
        let preceded = |symbol: &str| before(1).is_some_and(|token| token.is(symbol));
        let named = || Named {
            text: bare(token).to_owned(),
            range: match token.kind {
                Kind::Text => token.range.start + 1..token.range.start + 1 + bare(token).len(),
                _ => token.range.clone(),
            },
        };
        // El nombre que recibe `getCollection("…")`.
        let given = |function: &str| {
            preceded("(") && before(2).is_some_and(|token| token.is_word(function)) && depth == 1
        };
        let is_key = (preceded("{") || preceded(",")) && followed(":");
        let role = match token.kind {
            Kind::Symbol => {
                match token.text {
                    "(" | "[" | "{" => depth += 1,
                    ")" | "]" | "}" => depth = depth.saturating_sub(1),
                    _ => {}
                }
                Role::Punctuation
            }
            Kind::Number => Role::Number,
            Kind::Regex => Role::Regex,
            Kind::Text if given("getSiblingDB") => {
                database = Some(named());
                Role::Database
            }
            Kind::Text if given("getCollection") => {
                collection = Some(named());
                Role::Collection
            }
            Kind::Text if depth == 1 && preceded("[") && collection.is_none() && !called => {
                collection = Some(named());
                Role::Collection
            }
            Kind::Text | Kind::Word if is_key => match bare(token).starts_with('$') {
                true => Role::Operator,
                false => Role::Field,
            },
            // `"$precio"` es el valor de un campo.
            Kind::Text if bare(token).starts_with('$') => Role::Field,
            Kind::Text => Role::Text,
            _ if depth > 0 => match token.text {
                "true" | "false" | "null" | "undefined" | "new" | "NaN" | "Infinity" => {
                    Role::Keyword
                }
                "MinKey" | "MaxKey" => Role::Constructor,
                _ if followed("(") => Role::Constructor,
                _ => Role::Plain,
            },
            _ if index == first && matches!(token.text, "db" | "use" | "show" | "explain") => {
                Role::Keyword
            }
            _ if token.text == "db" && before(1).is_some_and(|t| t.is_word("explain")) => {
                Role::Keyword
            }
            _ if preceded(".") && followed("(") => {
                let moves = matches!(token.text, "getSiblingDB" | "getCollection");
                if !called && !moves {
                    found.reads = READS.contains(&token.text);
                    called = true;
                }
                Role::Method
            }
            _ if preceded(".") && !called => {
                collection = Some(match collection.take() {
                    Some(start) => Named {
                        text: format!("{}.{}", start.text, token.text),
                        range: start.range.start..token.range.end,
                    },
                    None => named(),
                });
                Role::Collection
            }
            _ if code[first].is_word("use") => Role::Database,
            _ if before(1).is_some_and(|token| token.is_word("show")) => Role::Keyword,
            _ => Role::Plain,
        };
        found.roles.push((token.range.clone(), role));
    }
    found.roles.sort_by_key(|(range, _)| range.start);
    found.collection = collection.map(|collection| Use {
        database,
        collection,
    });
    found
}

/// La base de datos que elige el último `use` de un texto.
pub fn used(text: &str) -> Option<String> {
    let all = crate::split::statements(text).into_iter().rev();
    all.into_iter().find_map(|range| {
        let statement = crate::parse::parse(&text[range]).ok()?;
        match statement.order {
            crate::parse::Order::Use(name) => Some(name.text),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles(text: &str) -> Vec<(&str, Role)> {
        let found = read(text, 0..text.len()).roles;
        let seen = found.into_iter().map(|(range, role)| (&text[range], role));
        seen.filter(|(_, role)| *role != Role::Punctuation)
            .collect()
    }

    #[test]
    fn each_word_has_a_role() {
        use Role::*;
        let text = "db.getSiblingDB('t').ventas.find({ 'a.b': { $gt: ISODate('x') }, c: \
                    null }).sort({ d: 1 }) // ya";
        assert_eq!(
            roles(text),
            [
                ("db", Keyword),
                ("getSiblingDB", Method),
                ("'t'", Database),
                ("ventas", Collection),
                ("find", Method),
                ("'a.b'", Field),
                ("$gt", Operator),
                ("ISODate", Constructor),
                ("'x'", Text),
                ("c", Field),
                ("null", Keyword),
                ("sort", Method),
                ("d", Field),
                ("1", Number),
                ("// ya", Comment),
            ]
        );
        assert_eq!(roles("; use t")[0], ("use", Keyword));
        assert_eq!(roles("; use t")[1], ("t", Database));
    }

    #[test]
    fn the_collection_is_located() {
        for (text, name, reads) in [
            ("db.a.b.find({})", "a.b", true),
            ("db['a b'].drop()", "a b", false),
            ("db.getCollection(\"a\").insertOne({})", "a", false),
        ] {
            let found = read(text, 0..text.len());
            assert_eq!(found.collection.unwrap().collection.text, name, "{text}");
            assert_eq!(found.reads, reads, "{text}");
        }
        let text = "db.runCommand({ ping: 1 })";
        assert_eq!(read(text, 0..text.len()).collection, None);
    }

    #[test]
    fn anything_can_be_read() {
        let text = "db.getCollection('ñ').find({ a: [1, { b: \"\\\"x\" }] }).sort(";
        for (at, _) in text.char_indices() {
            read(text, 0..at);
            read(text, at..text.len());
        }
    }

    #[test]
    fn the_last_use_counts() {
        assert_eq!(
            used("use a\ndb.x.find()\nuse b;\ndb.").as_deref(),
            Some("b")
        );
        assert_eq!(used("db.x.find()"), None);
    }
}
