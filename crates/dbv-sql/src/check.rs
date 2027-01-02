//! Errores de sintaxis, sin preguntar al servidor.
//!
//! Más vale callar que señalar algo correcto: lo que la biblioteca no conoce de cada motor
//! se deja pasar, y el servidor dirá lo que sea al ejecutar.

use std::ops::Range;

use dbv_core::capabilities::{Language, Syntax};
use sqlparser::{
    dialect::{Dialect, MySqlDialect, PostgreSqlDialect},
    parser::{Parser, ParserError},
};

use crate::{
    mongo,
    parts::{Part, parts},
    redis,
    split::tokens,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Al ejecutarlo fallará.
    Error,
    /// Es probable que falle.
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub range: Range<usize>,
    pub severity: Severity,
    pub message: String,
    /// Texto que lo arregla.
    pub fix: Option<String>,
    /// Arreglarlo solo puede ser eso: son las comillas de un nombre con mayúsculas.
    pub certain: bool,
}

impl Problem {
    pub fn new(range: Range<usize>, severity: Severity, message: impl Into<String>) -> Self {
        Self {
            range,
            severity,
            message: message.into(),
            fix: None,
            certain: false,
        }
    }

    /// Propone cambiarlo por otra palabra.
    pub fn or_else(mut self, name: &str, text: impl Into<String>) -> Self {
        self.message = format!("{} ¿Querías decir «{name}»?", self.message);
        self.fix = Some(text.into());
        self
    }
}

/// Una sentencia más larga suele ser de datos, y tardaría demasiado.
const MAX_LENGTH: usize = 200_000;

/// Con estas palabras hay sintaxis correcta que la biblioteca no conoce.
#[rustfmt::skip]
const UNKNOWN: &[&str] = &[
    "distinctrow", "exclude", "json_table", "lock", "mod", "operator", "procedure", "rows",
    "sounds", "symmetric", "xmlelement", "xmlexists", "xmlforest", "xmlparse", "xmlroot",
    "xmlserialize", "xmltable",
];

/// Con qué se puede empezar una sentencia en alguno de los motores.
#[rustfmt::skip]
const VERBS: &[&str] = &[
    "abort", "alter", "analyze", "begin", "binlog", "cache", "call", "change", "check",
    "checkpoint", "checksum", "close", "clone", "cluster", "comment", "commit", "copy", "create",
    "deallocate", "declare", "delete", "desc", "describe", "discard", "do", "drop", "end",
    "execute", "explain", "fetch", "flush", "get", "grant", "handler", "help", "import", "insert",
    "install", "kill", "listen", "load", "lock", "merge", "move", "notify", "optimize", "prepare",
    "purge", "reassign", "refresh", "reindex", "release", "rename", "repair", "replace", "reset",
    "resignal", "restart", "revoke", "rollback", "savepoint", "security", "select", "set", "show",
    "shutdown", "signal", "start", "stop", "table", "truncate", "uninstall", "unlisten", "unlock",
    "update", "use", "vacuum", "values", "with", "xa",
];

/// Las que más se escriben, para reconocer una errata.
#[rustfmt::skip]
const COMMON: &[&str] = &[
    "alter", "begin", "between", "commit", "create", "delete", "distinct", "drop", "explain",
    "from", "group", "having", "inner", "insert", "into", "join", "left", "like", "limit",
    "offset", "order", "returning", "right", "rollback", "select", "truncate", "union", "update",
    "values", "where", "with",
];

/// El primer error de una sentencia, que puede llevar delante el separador de la anterior.
pub fn problem(text: &str, range: Range<usize>, syntax: &Syntax) -> Option<Problem> {
    if syntax.language == Language::MongoDb {
        return mongo::problem(text, range);
    }
    if syntax.language == Language::Redis {
        return redis::problem(text, range);
    }
    let dialect: &dyn Dialect = match (syntax.dollar_quotes, syntax.backticks) {
        (true, _) => &PostgreSqlDialect {},
        (_, true) => &MySqlDialect {},
        // No es SQL, o es uno que no se conoce.
        _ => return None,
    };
    let all: Vec<Part<'_>> = parts(text, range, syntax).collect();
    if let Some(open) = all.last().filter(|part| is_open(part, syntax)) {
        let what = match open.text.as_bytes() {
            [b'/', ..] => "Falta cerrar este comentario.",
            [b'$', ..] => "Falta cerrar este texto.",
            _ => "Falta cerrar estas comillas.",
        };
        let line = open.text.lines().next().unwrap_or_default();
        let range = open.range.start..open.range.start + line.len();
        return Some(Problem::new(range, Severity::Error, what));
    }
    let mut code: Vec<_> = all.into_iter().filter(|part| !part.is_space()).collect();
    // El separador de la anterior.
    if code.first().is_some_and(|part| part.text == ";") {
        code.remove(0);
    }
    let error =
        |part: &Part<'_>, what: &str| Some(Problem::new(part.range.clone(), Severity::Error, what));
    let mut open = Vec::new();
    for part in &code {
        match part.text {
            "(" => open.push(part),
            ")" if open.pop().is_none() => return error(part, "Sobra este paréntesis."),
            _ => {}
        }
    }
    let first = code.first()?;
    if first.word && !first.is_any(VERBS) && first.text.is_ascii() {
        let what = format!("Ninguna sentencia empieza por «{}».", first.text);
        let problem = Problem::new(first.range.clone(), Severity::Error, what);
        return Some(match similar(first.text, VERBS.iter().copied()) {
            Some(verb) => problem.or_else(verb, like(verb, first.text)),
            None => problem,
        });
    }
    if let Some(part) = open.pop() {
        return error(part, "Falta cerrar este paréntesis.");
    }
    let queries = [
        "delete", "insert", "replace", "select", "update", "values", "with",
    ];
    let (start, end) = (first.range.start, code.last()?.range.end);
    let skipped = !(first.is_any(&queries) || first.text == "(")
        || end - start > MAX_LENGTH
        || code
            .iter()
            .any(|part| part.is_any(UNKNOWN) || part.text == "!")
        || code.windows(2).any(|pair| {
            // `char(65 using utf8mb4)` y `:nombre`.
            syntax.backticks && (pair[0].is("using") || pair[0].text == ":")
                || pair[0].is("char") && pair[1].text == "("
        });
    if skipped {
        return None;
    }
    let parsed = Parser::new(dialect).try_with_sql(&text[start..end]);
    let message = match parsed.and_then(|mut parser| parser.parse_statements()) {
        Err(ParserError::ParserError(message) | ParserError::TokenizerError(message)) => message,
        Ok(_) | Err(ParserError::RecursionLimitExceeded) => return None,
    };
    let Some(place) = position(&message, &text[start..end]).map(|at| start + at) else {
        let last = code.last()?;
        return error(last, "La sentencia está incompleta.").map(|problem| {
            // Sigue hasta el final, que es donde falta algo.
            Problem {
                range: last.range.start..end,
                ..problem
            }
        });
    };
    let index = code.iter().rposition(|part| part.range.start <= place)?;
    // `select id form clientes`: el error se nota en la palabra siguiente.
    for part in code[index.saturating_sub(1)..=index].iter().rev() {
        if !part.word || part.is_any(COMMON) {
            continue;
        }
        if let Some(word) = similar(part.text, COMMON.iter().copied()) {
            let what = format!("No se entiende «{}».", part.text);
            let problem = Problem::new(part.range.clone(), Severity::Error, what);
            return Some(problem.or_else(word, like(word, part.text)));
        }
    }
    let part = &code[index];
    error(part, &format!("No se esperaba «{}» aquí.", part.text))
}

/// Con las mayúsculas que se estaban usando.
fn like(word: &str, written: &str) -> String {
    match written.chars().all(|c| c.is_ascii_uppercase()) {
        true => word.to_uppercase(),
        false => word.to_owned(),
    }
}

/// Un texto, un nombre o un comentario sin su final: lo que se añada detrás será suyo.
fn is_open(part: &Part<'_>, syntax: &Syntax) -> bool {
    let quoted = part.text.starts_with(['\'', '"', '`', '$', 'e', 'E']) && !part.word;
    if !quoted && !part.text.starts_with("/*") {
        return false;
    }
    let longer = format!("{} ", part.text);
    let (_, first) = tokens(&longer, syntax).next().expect("no está vacío");
    first.end == longer.len()
}

/// Lugar que dice el final del mensaje: ` at Line: 1, Column: 8`.
fn position(message: &str, text: &str) -> Option<usize> {
    if message.contains("found: EOF") {
        return None;
    }
    let (_, place) = message.rsplit_once(" at Line: ")?;
    let (line, column) = place.split_once(", Column: ")?;
    let (line, column): (usize, usize) = (line.parse().ok()?, column.trim().parse().ok()?);
    let line = text.split_inclusive('\n').nth(line.checked_sub(1)?)?;
    let inside = line.char_indices().nth(column.checked_sub(1)?)?.0;
    Some(line.as_ptr() as usize - text.as_ptr() as usize + inside)
}

/// La palabra que más se parece, si se parece lo bastante para ser una errata.
pub fn similar<'a>(word: &str, others: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let word: Vec<char> = word.to_lowercase().chars().collect();
    let limit = match word.len() {
        0..=2 => return None,
        3..=5 => 1,
        _ => 2,
    };
    others
        .filter(|other| other.len().abs_diff(word.len()) <= 2 * limit)
        .filter_map(|other| {
            let letters: Vec<char> = other.to_lowercase().chars().collect();
            let distance = distance(&word, &letters);
            (distance > 0 && distance <= limit).then_some((distance, other))
        })
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, other)| other)
}

/// Letras que hay que poner, quitar, cambiar o intercambiar con la de al lado.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut rows = vec![vec![0; b.len() + 1]; a.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let changed = rows[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
            let mut best = changed.min(rows[i - 1][j] + 1).min(rows[i][j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = best;
        }
    }
    rows[a.len()][b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::segments;

    /// Cada error, con lo que señala y cómo se arregla.
    fn problems(text: &str, syntax: &Syntax) -> Vec<(String, String, Option<String>)> {
        let segments = segments(text, syntax).into_iter();
        let found = segments.filter_map(|range| problem(text, range, syntax));
        found
            .map(|p| (text[p.range].to_owned(), p.message, p.fix))
            .collect()
    }

    #[test]
    fn what_is_wrong_is_pointed_at() {
        for (text, place, message) in [
            (
                "select 1; select 'ab",
                "'ab",
                "Falta cerrar estas comillas.",
            ),
            (
                "select \"ab\nfrom t",
                "\"ab",
                "Falta cerrar estas comillas.",
            ),
            ("select /* a", "/* a", "Falta cerrar este comentario."),
            ("do $$ begin", "$$ begin", "Falta cerrar este texto."),
            ("select (1", "(", "Falta cerrar este paréntesis."),
            ("select 1)", ")", "Sobra este paréntesis."),
            (
                "select 1;\nselect año from where x",
                "where",
                "No se esperaba «where» aquí.",
            ),
            ("select a, from t", "t", "No se esperaba «t» aquí."),
            (
                "select * from t where",
                "where",
                "La sentencia está incompleta.",
            ),
            ("hola", "hola", "Ninguna sentencia empieza por «hola»."),
        ] {
            let found = problems(text, &Syntax::POSTGRES);
            assert_eq!(found, [(place.into(), message.into(), None)], "{text}");
        }
    }

    #[test]
    fn a_typo_has_a_fix() {
        for (text, place, fix) in [
            ("SELCT 1", "SELCT", "SELECT"),
            ("select id form clientes", "form", "from"),
            ("select * from t c wehre c.a = 1", "wehre", "where"),
            ("select * from t where a = 1 gruop by a", "gruop", "group"),
        ] {
            let found = problems(text, &Syntax::POSTGRES);
            assert_eq!(found.len(), 1, "{text}");
            assert_eq!((&*found[0].0, found[0].2.as_deref()), (place, Some(fix)));
        }
    }

    #[test]
    fn what_the_server_accepts_is_not_marked() {
        let postgres = include_str!("../tests/valid/postgres.sql");
        assert_eq!(problems(postgres, &Syntax::POSTGRES), []);
        let mysql = include_str!("../tests/valid/mysql.sql");
        assert_eq!(problems(mysql, &Syntax::MYSQL), []);
        let schema = include_str!("../tests/valid/esquema-postgres.sql");
        assert_eq!(problems(schema, &Syntax::POSTGRES), []);
        assert_eq!(problems("rows 20", &Syntax::default()), []);
    }
}
