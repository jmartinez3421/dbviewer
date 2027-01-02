//! Qué se puede escribir en un punto de un script.
//!
//! No analiza la gramática: mira las palabras de alrededor. Ante la duda sugiere de más,
//! pero nunca dentro de un texto ni de un comentario.

use std::ops::Range;

use dbv_core::capabilities::{Language, Syntax};

use crate::{
    parts::{Part, closing, parts, quotes},
    split::{at, statements},
    tsql,
};

/// Palabras que no sirven como nombre sin comillas ni como alias.
const KEYWORDS: &[&str] = &[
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

/// De las anteriores, las que no son de SQL Server.
const NOT_SQLSERVER: &[&str] = &[
    "analyze",
    "explain",
    "false",
    "ilike",
    "interval",
    "lateral",
    "limit",
    "natural",
    "returning",
    "true",
    "using",
    "window",
];

/// Las demás que SQL Server reserva.
#[rustfmt::skip]
const SQLSERVER: &[&str] = &[
    "add", "authorization", "backup", "break", "browse", "bulk", "cascade", "checkpoint", "close",
    "clustered", "coalesce", "collate", "compute", "contains", "containstable", "continue",
    "convert", "current", "current_date", "current_time", "current_timestamp", "current_user",
    "cursor", "database", "dbcc", "deallocate", "declare", "deny", "disk", "distributed",
    "double", "dump", "errlvl", "escape", "exec", "execute", "exit", "external", "file",
    "fillfactor", "freetext", "freetexttable", "function", "goto", "holdlock", "identity",
    "identity_insert", "identitycol", "if", "kill", "lineno", "load", "merge", "national",
    "nocheck", "nonclustered", "nullif", "of", "off", "offsets", "open", "opendatasource",
    "openquery", "openrowset", "openxml", "option", "over", "percent", "pivot", "plan",
    "precision", "print", "proc", "procedure", "public", "raiserror", "read", "readtext",
    "reconfigure", "replication", "restore", "restrict", "return", "revert", "rowcount",
    "rowguidcol", "rule", "save", "schema", "securityaudit", "session_user", "setuser",
    "shutdown", "statistics", "system_user", "tablesample", "textsize", "to", "top", "tran",
    "transaction", "trigger", "try_convert", "tsequal", "unpivot", "updatetext", "use", "user",
    "varying", "waitfor", "while", "within", "writetext",
];

/// Lo que se sugiere de lo que escribe SQL Server, además de sus palabras reservadas.
const SUGGESTED: &[&str] = &["apply", "begin try", "nocount", "output", "throw"];

/// Las que se sugieren al escribir.
pub fn keywords(syntax: &Syntax) -> impl Iterator<Item = &'static str> {
    let (own, more) = match syntax.brackets {
        true => (SQLSERVER, SUGGESTED),
        false => (&[][..], &[][..]),
    };
    let all = KEYWORDS.iter().filter(|word| is_reserved(word, syntax));
    all.chain(own).chain(more).copied()
}

/// No sirve como nombre sin comillas ni como alias.
pub fn is_reserved(word: &str, syntax: &Syntax) -> bool {
    let has = |list: &[&str]| list.iter().any(|other| word.eq_ignore_ascii_case(other));
    match syntax.brackets {
        true => has(KEYWORDS) && !has(NOT_SQLSERVER) || has(SQLSERVER),
        false => has(KEYWORDS),
    }
}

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
    // Las variables no se conocen.
    let variable = syntax.brackets && text[..start].ends_with('@');
    if variable || prefix.starts_with(|c: char| c.is_ascii_digit()) {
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
    let close = closing(part.text.chars().next()?, syntax)?;
    let fits = !inside.contains(['\n', close]);
    (part.is_quoted(syntax) && fits).then_some(part.range.start)
}

/// Como si no estuvieran las comillas: pueden faltar las del final y no se entendería el
/// resto de la sentencia.
fn inside_quotes(text: &str, open: usize, cursor: usize, syntax: &Syntax) -> Option<Context> {
    let prefix = &text[open + 1..cursor];
    let close = closing(text[open..].chars().next()?, syntax)?;
    let closed = text[cursor..].starts_with(close);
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
    if syntax.language != Language::Sql {
        return name.to_owned();
    }
    let plain = |c: char| {
        // PostgreSQL pasa a minúsculas lo que no va entre comillas.
        c == '_'
            || c.is_ascii_lowercase()
            || c.is_ascii_digit()
            || ((syntax.backticks || syntax.brackets) && c.is_ascii_uppercase())
    };
    let digit = name.starts_with(|c: char| c.is_ascii_digit());
    // `#tabla` y `##tabla` son las temporales.
    let plain_name = match syntax.brackets {
        true => name.trim_start_matches('#'),
        false => name,
    };
    let reserved = is_reserved(name, syntax);
    if !plain_name.is_empty() && !digit && !reserved && plain_name.chars().all(plain) {
        return name.to_owned();
    }
    quoted(name, syntax)
}

/// Un nombre entre comillas.
pub fn quoted(name: &str, syntax: &Syntax) -> String {
    let (open, close) = quotes(syntax);
    let close = close.to_string();
    format!("{open}{}{close}", name.replace(&close, &close.repeat(2)))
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
        false if syntax.brackets => range.end + tsql::after_separators(after)..cursor,
        // Puede ser un comentario sin sentencia: también hay que reconocerlo.
        false => range.end + after.len() - after.trim_start().len() + 1..cursor,
    })
}

impl Part<'_> {
    /// El cursor está dentro de un texto, un comentario o un nombre entre comillas.
    fn covers(&self, cursor: usize) -> bool {
        let text = self.text;
        if text.trim().is_empty() || text.len() == 1 && !text.starts_with(['\'', '"', '`', '[']) {
            return false;
        }
        let line = text.starts_with("--") || text.starts_with('#');
        let closed = match text.chars().next_back() {
            _ if line => false,
            Some(last @ ('\'' | '"' | '`')) => {
                text.len() > 1 && text.contains(last) && text.find(last) != Some(text.len() - 1)
            }
            Some(']') => true,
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
    if last.is_any(&["from", "into", "update", "table", "truncate", "apply"]) {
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
        let starts = list || parts[at].is_any(&["join", "into", "update", "table", "apply"]);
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
            at = after_hints(parts, at, syntax);
            if !list || parts.get(at).is_none_or(|part| part.text != ",") {
                break;
            }
            at += 1;
        }
    }
    found
}

/// Detrás de `with (nolock)`, si está.
fn after_hints(parts: &[Part<'_>], at: usize, syntax: &Syntax) -> usize {
    let is = |at: usize, symbol| parts.get(at).is_some_and(|part| part.text == symbol);
    let with = parts.get(at).is_some_and(|part| part.is("with"));
    if !syntax.brackets || !with || !is(at + 1, "(") {
        return at;
    }
    let mut depth = 0;
    for (place, part) in parts.iter().enumerate().skip(at + 1) {
        match part.text {
            "(" => depth += 1,
            ")" if depth == 1 => return place + 1,
            ")" => depth -= 1,
            _ => {}
        }
    }
    parts.len()
}

/// Una tabla con su alias, y la posición de lo que sigue.
fn table(parts: &[Part<'_>], mut at: usize, syntax: &Syntax) -> Option<(Table, usize)> {
    let name = |at: usize| {
        let part = parts.get(at)?;
        let keyword = part.word && is_reserved(part.text, syntax);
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
        for (name, sqlserver) in [
            ("Clientes", "Clientes"),
            ("limit", "limit"),
            ("user", "[user]"),
            ("mi ]t", "[mi ]]t]"),
            ("#t", "#t"),
            ("a#", "[a#]"),
        ] {
            assert_eq!(identifier(name, &Syntax::SQLSERVER), sqlserver);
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
        let context = at_mark("select [No|] from t", &Syntax::SQLSERVER).unwrap();
        assert_eq!((context.start, context.end, context.quoted), (7, 11, true));
        let context = at_mark("select \"No| from t", &Syntax::SQLSERVER).unwrap();
        assert_eq!((context.start, context.end), (7, 10));
    }

    #[test]
    fn sql_server_has_its_own_places() {
        let place = |text| at_mark(text, &Syntax::SQLSERVER).map(|found| found.place);
        for (text, expected) in [
            ("select 1\ngo\nsel|", Some(Place::Start)),
            ("select 1;\n-- a|", None),
            ("select * from a cross apply |", Some(Place::Table)),
            ("select @va|", None),
            ("select [a] |", Some(Place::Expression)),
            ("select [a|", Some(Place::Expression)),
            (
                "select d.[a].| from t",
                Some(Place::Member(vec!["d".into(), "a".into()])),
            ),
        ] {
            assert_eq!(place(text), expected, "{text}");
        }
        let text = "select | from [mi t] x with (nolock) join #b on 1 = 1";
        let tables = at_mark(text, &Syntax::SQLSERVER).unwrap().tables;
        let names: Vec<_> = tables.iter().map(Table::name).collect();
        assert_eq!(names, ["x", "#b"]);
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
        let text = "select 'ñ', $a$ x $a$ -- é\nfrom `a`.\"b\" [c]] d]. /* ç */ where e'\\'; delimiter // x";
        for cursor in 0..=text.len() {
            for syntax in [Syntax::POSTGRES, Syntax::MYSQL, Syntax::SQLSERVER] {
                let _ = context(text, cursor, &syntax);
                let _ = context(&text[..text.floor_char_boundary(cursor)], cursor, &syntax);
            }
        }
    }
}
