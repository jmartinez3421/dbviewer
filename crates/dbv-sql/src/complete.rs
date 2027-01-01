//! Qué se puede escribir en un punto de un script.
//!
//! No analiza la gramática: mira las palabras de alrededor. Ante la duda sugiere de más,
//! pero nunca dentro de un texto ni de un comentario.

use std::ops::Range;

use dbv_core::capabilities::{Language, Syntax};

use crate::{
    parts::{Part, parts, quote},
    split::{at, statements},
};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    /// Dónde empieza la palabra que se está escribiendo.
    pub start: usize,
    /// Dónde acaba lo que hay que sustituir: el cursor, o las comillas que tenga detrás.
    pub end: usize,
    /// Lo que ya se ha escrito de ella, sin las comillas.
    pub prefix: String,
    /// Se está escribiendo entre comillas: solo puede ser un nombre.
    pub quoted: bool,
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
    /// El de otra tabla que se une a las anteriores.
    Join,
    /// Detrás de un punto: un alias, una tabla o un esquema.
    Member(Vec<String>),
    /// La condición de un `join`.
    On,
    /// Un tipo, detrás de `::` o en `cast(… as …)`.
    Type,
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
    if let Some(open) = quoted_at(text, range.clone(), cursor, syntax) {
        return inside_quotes(text, open, cursor, syntax);
    }
    let parts: Vec<Part<'_>> = parts(text, range, syntax).collect();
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
        end: cursor,
        prefix: prefix.to_owned(),
        quoted: false,
        place: place(&parts[..before], syntax),
        named: named(&parts, syntax),
        // Lo que se está escribiendo aún no es una tabla ni un alias.
        tables: tables(&without(parts, start, prefix), syntax),
    })
}

/// Dónde se abren las comillas del nombre en el que está el cursor.
fn quoted_at(text: &str, range: Range<usize>, cursor: usize, syntax: &Syntax) -> Option<usize> {
    let mut parts = parts(text, range, syntax);
    let part = parts.find(|part| part.range.end >= cursor && part.range.start < cursor)?;
    let inside = text.get(part.range.start + 1..cursor)?;
    let fits = !inside.contains(['\n', quote(syntax)]);
    (part.is_quoted(syntax) && fits).then_some(part.range.start)
}

/// Como si no estuvieran las comillas: pueden faltar las del final y no se entendería el
/// resto de la sentencia.
fn inside_quotes(text: &str, open: usize, cursor: usize, syntax: &Syntax) -> Option<Context> {
    let prefix = &text[open + 1..cursor];
    let closed = text[cursor..].starts_with(quote(syntax));
    let plain = |c: char| match c.is_alphanumeric() {
        true => c.to_string(),
        false => "_".repeat(c.len_utf8()),
    };
    let word: String = prefix.chars().map(plain).collect();
    let after = &text[cursor + usize::from(closed)..];
    let space = if closed { " " } else { "" };
    let bare = [&text[..open], " ", &word, space, after].concat();
    let context = context(&bare, cursor, syntax)?;
    Some(Context {
        start: open,
        end: cursor + usize::from(closed),
        prefix: prefix.to_owned(),
        quoted: true,
        ..context
    })
}

fn without<'a>(mut parts: Vec<Part<'a>>, start: usize, prefix: &str) -> Vec<Part<'a>> {
    parts.retain(|part| prefix.is_empty() || part.range.start != start);
    parts
}

/// Un nombre como hay que escribirlo: entre comillas solo si hace falta.
pub fn identifier(name: &str, syntax: &Syntax) -> String {
    if syntax.language == Language::MongoDb {
        return name.to_owned();
    }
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
    quoted(name, syntax)
}

/// Un nombre entre comillas.
pub fn quoted(name: &str, syntax: &Syntax) -> String {
    let quote = quote(syntax).to_string();
    format!("{quote}{}{quote}", name.replace(&quote, &quote.repeat(2)))
}

/// Con qué columnas de otra tabla se corresponden las de una.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKey {
    pub columns: Vec<String>,
    pub table: Vec<String>,
    pub referenced: Vec<String>,
}

/// Lee `(a, b) references t (c, d)`, como lo escribe el motor.
pub fn foreign_key(definition: &str, syntax: &Syntax) -> Option<ForeignKey> {
    let parts = parts(definition, 0..definition.len(), syntax);
    let parts: Vec<_> = parts.filter(|part| !part.is_space()).collect();
    let (before, after) = parts.split_at(parts.iter().position(|part| part.is("references"))?);
    let names = |parts: &[Part<'_>]| -> Vec<String> {
        parts.iter().filter_map(|part| part.name(syntax)).collect()
    };
    let open = after.iter().position(|part| part.text == "(")?;
    let close = after.iter().position(|part| part.text == ")")?;
    let key = ForeignKey {
        columns: names(before),
        table: names(&after[1..open]),
        referenced: names(after.get(open..close)?),
    };
    (key.columns.len() == key.referenced.len() && !key.table.is_empty()).then_some(key)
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

impl Part<'_> {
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
    if last.is("on") {
        return Place::On;
    }
    let cast = |opener: &Part<'_>| opener.is_any(&["cast", "try_cast"]);
    let casts = || {
        let opens = before.iter().rposition(|part| part.text == "(");
        let opener = opens.and_then(|at| at.checked_sub(1));
        last.is("as") && opener.is_some_and(|at| cast(&before[at]))
    };
    if matches!(before, [.., a, b] if a.text == ":" && b.text == ":") || casts() {
        return Place::Type;
    }
    if last.is("join") {
        return Place::Join;
    }
    if last.is_any(&["from", "into", "update", "table", "truncate"]) {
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
            ("select * from a join t|", Place::Join, "t"),
            ("select a, n| from t", Place::Expression, "n"),
            (
                "select * from a where x in (select 1), y|",
                Place::Expression,
                "y",
            ),
            ("select * from a join b on |", Place::On, ""),
            ("select * from a join b on a.x = |", Place::Expression, ""),
            ("select a::nu|", Place::Type, "nu"),
            ("select cast(a as |", Place::Type, ""),
            ("select \"Mi C|\" from t", Place::Expression, "Mi C"),
            ("select * from \"Mi| where a = \"b\"", Place::Table, "Mi"),
            ("select c.\"No|\" from t c", member(&["c"]), "No"),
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
            "select $$ \"fr|\" $$",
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
    fn the_quotes_are_part_of_what_is_replaced() {
        let context = at_mark("select \"No|\" from t", &Syntax::POSTGRES).unwrap();
        assert_eq!((context.start, context.end, context.quoted), (7, 11, true));
        assert_eq!(context.tables[0].path, ["t"]);
        let context = at_mark("select `No| from t", &Syntax::MYSQL).unwrap();
        assert_eq!((context.start, context.end), (7, 10));
        assert!(at_mark("select \"No|\" from t", &Syntax::MYSQL).is_none());
    }

    #[test]
    fn a_foreign_key_is_understood() {
        let key = |text, syntax| {
            let key = foreign_key(text, syntax).unwrap();
            [key.columns, key.table, key.referenced].map(|names| names.join("."))
        };
        let text = "(\"Cliente\", b) REFERENCES ventas.\"Mi T\"(id, x) ON DELETE CASCADE";
        assert_eq!(
            key(text, &Syntax::POSTGRES),
            ["Cliente.b", "ventas.Mi T", "id.x"]
        );
        assert_eq!(
            key("(a) REFERENCES t(id)", &Syntax::MYSQL),
            ["a", "t", "id"]
        );
        assert_eq!(foreign_key("(a)", &Syntax::MYSQL), None);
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
