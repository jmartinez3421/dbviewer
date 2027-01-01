//! Qué se puede escribir en un punto de un script.
//!
//! No analiza la gramática: mira las palabras de alrededor. Ante la duda sugiere de más,
//! pero nunca dentro de un texto ni de un comentario.

use std::ops::Range;

use dbv_core::capabilities::Syntax;

use crate::split::{Token, at, statements, tokens};

/// Palabras que no sirven como nombre sin comillas ni como alias. También se sugieren.
pub const KEYWORDS: &[&str] = &[
    "all",
    "alter",
    "analyze",
    "and",
    "any",
    "as",
    "asc",
    "begin",
    "between",
    "by",
    "case",
    "cast",
    "check",
    "column",
    "commit",
    "constraint",
    "create",
    "cross",
    "default",
    "delete",
    "desc",
    "distinct",
    "drop",
    "else",
    "end",
    "except",
    "exists",
    "explain",
    "false",
    "fetch",
    "for",
    "foreign",
    "from",
    "full",
    "grant",
    "group",
    "having",
    "ilike",
    "in",
    "index",
    "inner",
    "insert",
    "intersect",
    "interval",
    "into",
    "is",
    "join",
    "key",
    "lateral",
    "left",
    "like",
    "limit",
    "natural",
    "not",
    "null",
    "offset",
    "on",
    "or",
    "order",
    "outer",
    "partition",
    "primary",
    "references",
    "returning",
    "revoke",
    "right",
    "rollback",
    "select",
    "set",
    "some",
    "table",
    "then",
    "true",
    "truncate",
    "union",
    "unique",
    "update",
    "using",
    "values",
    "view",
    "when",
    "where",
    "window",
    "with",
];

/// Funciones comunes a los motores.
pub const FUNCTIONS: &[&str] = &[
    "abs",
    "avg",
    "ceil",
    "coalesce",
    "concat",
    "count",
    "current_date",
    "current_timestamp",
    "dense_rank",
    "floor",
    "greatest",
    "lag",
    "lead",
    "least",
    "length",
    "lower",
    "max",
    "min",
    "now",
    "nullif",
    "rank",
    "replace",
    "round",
    "row_number",
    "substring",
    "sum",
    "trim",
    "upper",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    /// Dónde empieza la palabra que se está escribiendo.
    pub start: usize,
    /// Lo que ya se ha escrito de ella.
    pub prefix: String,
    pub place: Place,
    /// Tablas que usa la sentencia.
    pub tables: Vec<Table>,
    /// Consultas con nombre de un `with`.
    pub named: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// El principio de una sentencia.
    Start,
    /// El nombre de una tabla.
    Table,
    /// Detrás de un punto: un alias, una tabla o un esquema.
    Member(Vec<String>),
    /// Cualquier otro sitio, donde suele ir una columna.
    Expression,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub path: Vec<String>,
    pub alias: Option<String>,
}

impl Table {
    /// Como se llama en el resto de la sentencia.
    pub fn name(&self) -> &str {
        let last = self.path.last().map_or("", String::as_str);
        self.alias.as_deref().unwrap_or(last)
    }
}

/// `None` si en ese punto no hay nada que sugerir.
pub fn context(text: &str, cursor: usize, syntax: &Syntax) -> Option<Context> {
    let range = statement(text, cursor, syntax)?;
    let parts: Vec<Part<'_>> = tokens(&text[range.clone()], syntax)
        .map(|(token, at)| Part {
            text: &text[range.start + at.start..range.start + at.end],
            range: range.start + at.start..range.start + at.end,
            word: matches!(token, Token::Word(_)),
        })
        .collect();
    let (mut start, mut prefix) = (cursor, "");
    for part in &parts {
        if part.range.start >= cursor || part.range.end < cursor {
            continue;
        }
        if part.word {
            (start, prefix) = (part.range.start, &text[part.range.start..cursor]);
        } else if part.covers(cursor) {
            return None;
        }
    }
    if prefix.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let parts: Vec<Part<'_>> = parts.into_iter().filter(|part| !part.is_space()).collect();
    let before = parts
        .iter()
        .take_while(|part| part.range.end <= start)
        .count();
    Some(Context {
        start,
        prefix: prefix.to_owned(),
        place: place(&parts[..before], syntax),
        named: named(&parts, syntax),
        // Lo que se está escribiendo aún no es una tabla ni un alias.
        tables: tables(&without(parts, start, prefix), syntax),
    })
}

fn without<'a>(mut parts: Vec<Part<'a>>, start: usize, prefix: &str) -> Vec<Part<'a>> {
    parts.retain(|part| prefix.is_empty() || part.range.start != start);
    parts
}

/// Un nombre como hay que escribirlo: entre comillas solo si hace falta.
pub fn identifier(name: &str, syntax: &Syntax) -> String {
    let plain = |c: char| {
        // PostgreSQL pasa a minúsculas lo que no va entre comillas.
        c == '_'
            || c.is_ascii_lowercase()
            || c.is_ascii_digit()
            || (syntax.backticks && c.is_ascii_uppercase())
    };
    let digit = name.starts_with(|c: char| c.is_ascii_digit());
    let reserved = KEYWORDS.contains(&name.to_ascii_lowercase().as_str());
    if !name.is_empty() && !digit && !reserved && name.chars().all(plain) {
        return name.to_owned();
    }
    let quote = if syntax.backticks { "`" } else { "\"" };
    format!("{quote}{}{quote}", name.replace(quote, &quote.repeat(2)))
}

/// Sentencia en la que está el cursor. Los espacios de detrás son suyos, pero no lo que
/// haya después de su separador.
fn statement(text: &str, cursor: usize, syntax: &Syntax) -> Option<Range<usize>> {
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let all = statements(text, syntax);
    let Some(range) = at(&all, cursor).map(|index| all[index].clone()) else {
        return Some(0..cursor);
    };
    if cursor < range.start {
        return Some(cursor..cursor);
    }
    let after = text.get(range.end..cursor).unwrap_or_default();
    Some(match after.trim().is_empty() {
        true => range.start..range.end.max(cursor),
        // Puede ser un comentario sin sentencia: también hay que reconocerlo.
        false => range.end + after.len() - after.trim_start().len() + 1..cursor,
    })
}

struct Part<'a> {
    text: &'a str,
    range: Range<usize>,
    word: bool,
}

impl Part<'_> {
    fn is(&self, word: &str) -> bool {
        self.word && self.text.eq_ignore_ascii_case(word)
    }

    fn is_any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is(word))
    }

    fn is_space(&self) -> bool {
        let text = self.text;
        text.trim().is_empty()
            || text.starts_with("--")
            || text.starts_with("/*")
            || (text.len() > 1 && text.starts_with('#'))
    }

    /// El cursor está dentro de un texto, un comentario o un nombre entre comillas.
    fn covers(&self, cursor: usize) -> bool {
        let text = self.text;
        if text.trim().is_empty() || text.len() == 1 && !text.starts_with(['\'', '"', '`']) {
            return false;
        }
        let line = text.starts_with("--") || text.starts_with('#');
        let closed = match text.chars().next_back() {
            _ if line => false,
            Some(last @ ('\'' | '"' | '`')) => {
                text.len() > 1 && text.contains(last) && text.find(last) != Some(text.len() - 1)
            }
            Some('/') => text.len() > 3,
            Some('$') => text.len() > 3,
            _ => false,
        };
        cursor < self.range.end || !closed
    }

    /// Un nombre, sin sus comillas.
    fn name(&self, syntax: &Syntax) -> Option<String> {
        if self.word {
            return Some(self.text.to_owned());
        }
        let quote = if syntax.backticks { '`' } else { '"' };
        let inside = self.text.strip_prefix(quote)?.strip_suffix(quote)?;
        let doubled = quote.to_string().repeat(2);
        Some(inside.replace(&doubled, &quote.to_string()))
    }
}

fn place(before: &[Part<'_>], syntax: &Syntax) -> Place {
    let Some(last) = before.last() else {
        return Place::Start;
    };
    if last.text == "." {
        let mut path = Vec::new();
        let mut rest = before;
        while let [inside @ .., name, dot] = rest {
            let Some(name) = name.name(syntax).filter(|_| dot.text == ".") else {
                break;
            };
            path.insert(0, name);
            rest = inside;
        }
        return Place::Member(path);
    }
    if last.is_any(&["from", "join", "into", "update", "table", "truncate"]) {
        return Place::Table;
    }
    if last.text == "," {
        // En la lista de un `from` va otra tabla; en las demás, otra expresión.
        let mut depth = 0;
        for part in before.iter().rev() {
            match part.text {
                ")" => depth += 1,
                "(" if depth == 0 => break,
                "(" => depth -= 1,
                _ if depth > 0 => {}
                _ if part.is("from") => return Place::Table,
                _ if part.is_any(&["select", "on", "using", "where", "by", "set", "values"]) => {
                    break;
                }
                _ => {}
            }
        }
    }
    Place::Expression
}

fn tables(parts: &[Part<'_>], syntax: &Syntax) -> Vec<Table> {
    let mut found: Vec<Table> = Vec::new();
    let mut at = 0;
    while at < parts.len() {
        let list = parts[at].is("from");
        let starts = list || parts[at].is_any(&["join", "into", "update", "table"]);
        at += 1;
        if !starts {
            continue;
        }
        loop {
            while parts
                .get(at)
                .is_some_and(|part| part.is_any(&["only", "lateral"]))
            {
                at += 1;
            }
            let Some((table, next)) = table(parts, at, syntax) else {
                break;
            };
            at = next;
            if !found.contains(&table) {
                found.push(table);
            }
            if !list || parts.get(at).is_none_or(|part| part.text != ",") {
                break;
            }
            at += 1;
        }
    }
    found
}

/// Una tabla con su alias, y la posición de lo que sigue.
fn table(parts: &[Part<'_>], mut at: usize, syntax: &Syntax) -> Option<(Table, usize)> {
    let name = |at: usize| {
        let part = parts.get(at)?;
        let keyword = part.word && KEYWORDS.iter().any(|word| part.is(word));
        part.name(syntax).filter(|_| !keyword)
    };
    let mut path = vec![name(at)?];
    at += 1;
    while parts.get(at).is_some_and(|part| part.text == ".") {
        at += 1;
        // Detrás del punto falta el nombre: aún no es una tabla.
        path.push(name(at)?);
        at += 1;
    }
    if parts.get(at).is_some_and(|part| part.is("as")) {
        at += 1;
    }
    let alias = name(at);
    at += usize::from(alias.is_some());
    Some((Table { path, alias }, at))
}

/// `with nombre as (…)`, también con sus columnas.
fn named(parts: &[Part<'_>], syntax: &Syntax) -> Vec<String> {
    if !parts.first().is_some_and(|part| part.is("with")) {
        return Vec::new();
    }
    let mut names = Vec::new();
    let mut depth = 0;
    let mut expected = true;
    for part in &parts[1..] {
        match part.text {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ if depth > 0 => {}
            "," => expected = true,
            _ if part.is("recursive") => {}
            _ if expected => {
                names.extend(part.name(syntax));
                expected = false;
            }
            _ if part.is_any(&["select", "insert", "update", "delete"]) => break,
            _ => {}
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    /// El cursor está en `|`.
    fn at_mark(text: &str, syntax: &Syntax) -> Option<Context> {
        let cursor = text.find('|').unwrap();
        context(&text.replacen('|', "", 1), cursor, syntax)
    }

    fn place_of(text: &str) -> Option<(Place, String)> {
        let context = at_mark(text, &Syntax::POSTGRES)?;
        Some((context.place, context.prefix))
    }

    #[test]
    fn the_words_before_say_what_goes_next() {
        let member = |path: &[&str]| Place::Member(path.iter().map(|s| (*s).into()).collect());
        for (text, place, prefix) in [
            ("|", Place::Start, ""),
            ("sel|", Place::Start, "sel"),
            ("select 1; upd|", Place::Start, "upd"),
            ("select 1;\n|", Place::Start, ""),
            ("select * from |", Place::Table, ""),
            ("select * from cli|entes where a", Place::Table, "cli"),
            ("select * from a, b|", Place::Table, "b"),
            ("insert into t|", Place::Table, "t"),
            ("select a, n| from t", Place::Expression, "n"),
            (
                "select * from a where x in (select 1), y|",
                Place::Expression,
                "y",
            ),
            ("select * from a join b on |", Place::Expression, ""),
            ("select c.| from clientes c", member(&["c"]), ""),
            ("select v.\"Mi T\".no| from t", member(&["v", "Mi T"]), "no"),
            ("select 'a' |", Place::Expression, ""),
            ("select año| from t", Place::Expression, "año"),
        ] {
            assert_eq!(place_of(text), Some((place, prefix.into())), "{text}");
        }
    }

    #[test]
    fn nothing_is_suggested_inside_texts_and_comments() {
        for text in [
            "select 'fr|om'",
            "select 'fr|",
            "select 1 -- fr|",
            "select 1; -- fr|",
            "select /* fr| */ 1",
            "select $$ fr| $$",
            "select \"fr|\"",
            "select 12|",
        ] {
            assert_eq!(place_of(text), None, "{text}");
        }
    }

    #[test]
    fn the_tables_of_the_statement_are_found() {
        let text = "select | from ventas.pedidos as p, \"Mi T\" join clientes c on c.id = p.id \
                    left join only otra where x; select * from fuera";
        let tables = at_mark(text, &Syntax::POSTGRES).unwrap().tables;
        let found: Vec<_> = tables
            .iter()
            .map(|t| (t.path.join("."), t.name()))
            .collect();
        let expected = [
            ("ventas.pedidos", "p"),
            ("Mi T", "Mi T"),
            ("clientes", "c"),
            ("otra", "otra"),
        ];
        assert_eq!(found, expected.map(|(path, name)| (path.to_owned(), name)));

        let text = "select * from clientes whe|";
        let tables = at_mark(text, &Syntax::POSTGRES).unwrap().tables;
        assert_eq!(tables[0].alias, None);

        let text = "with recursive a as (select 1, 2), b(x) as (select 2) select * from |";
        assert_eq!(at_mark(text, &Syntax::POSTGRES).unwrap().named, ["a", "b"]);
        let text = "update `mi t` set | where a";
        let tables = at_mark(text, &Syntax::MYSQL).unwrap().tables;
        assert_eq!(tables[0].path, ["mi t"]);
    }

    #[test]
    fn names_are_quoted_only_when_needed() {
        for (name, postgres, mysql) in [
            ("clientes", "clientes", "clientes"),
            ("Clientes", "\"Clientes\"", "Clientes"),
            ("order", "\"order\"", "`order`"),
            ("mi \"t", "\"mi \"\"t\"", "`mi \"t`"),
            ("2024", "\"2024\"", "`2024`"),
        ] {
            assert_eq!(identifier(name, &Syntax::POSTGRES), postgres);
            assert_eq!(identifier(name, &Syntax::MYSQL), mysql);
        }
    }

    #[test]
    fn any_cursor_is_accepted() {
        let text = "select 'ñ', $a$ x $a$ -- é\nfrom `a`.\"b\" /* ç */ where e'\\'; delimiter // x";
        for cursor in 0..=text.len() {
            for syntax in [Syntax::POSTGRES, Syntax::MYSQL] {
                let _ = context(text, cursor, &syntax);
                let _ = context(&text[..text.floor_char_boundary(cursor)], cursor, &syntax);
            }
        }
    }
}
