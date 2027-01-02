//! De qué tabla lee una consulta.

use dbv_core::capabilities::{Language, Syntax};
use dbv_mql::{
    plan::{Action, plan},
    value::Value,
};

use crate::split::{Token, tokens};

/// Nombre de la tabla, sin su esquema, si la consulta lee filas sueltas de una sola.
///
/// Ante la duda devuelve `None`: con dos tablas, aunque fueran la misma, una fila del
/// resultado ya no es una fila de la tabla.
pub fn single_table(statement: &str, syntax: &Syntax) -> Option<String> {
    if syntax.language == Language::MongoDb {
        return collection(statement);
    }
    if syntax.language == Language::Redis {
        return dbv_rql::source::read(statement).map(|source| dbv_rql::write::name(&source.key));
    }
    let mut depth = 0_usize;
    let mut started = false;
    // `None` antes de `from` y `Some(false)` detrás de sus tablas.
    let mut from = None;
    let mut name: Option<String> = None;
    let mut expects_name = false;
    // Unas comillas dobladas llegan como dos textos seguidos.
    let mut quoted_until = None;
    for (token, range) in tokens(statement, syntax) {
        let text = &statement[range.clone()];
        match token {
            Token::Space => {}
            Token::Word(word) => {
                let word = word.to_ascii_lowercase();
                if !started {
                    started = true;
                    if word != "select" {
                        return None;
                    }
                    continue;
                }
                if depth > 0 {
                    continue;
                }
                if syntax.brackets {
                    match word.as_str() {
                        // Otra sentencia detrás, o filas que ya no son las de la tabla.
                        "select" | "insert" | "update" | "delete" | "merge" | "exec"
                        | "execute" | "declare" | "if" | "print" | "apply" | "pivot"
                        | "unpivot" | "for" => return None,
                        "with" | "option" if from == Some(true) && !expects_name => {
                            from = Some(false);
                            continue;
                        }
                        _ => {}
                    }
                }
                match word.as_str() {
                    "from" if from.is_some() => {
                        // `is distinct from` compara dos valores.
                        if from == Some(true) {
                            return None;
                        }
                    }
                    "from" => {
                        from = Some(true);
                        expects_name = true;
                    }
                    "union" | "intersect" | "except" | "minus" | "join" | "straight_join"
                    | "group" | "having" | "into" => return None,
                    "where" | "order" | "limit" | "offset" | "fetch" | "for" | "window"
                    | "lock" | "use" | "force" | "ignore"
                        if from == Some(true) && !expects_name =>
                    {
                        from = Some(false);
                    }
                    "only" if expects_name && name.is_none() => {}
                    _ if expects_name => {
                        name = Some(text.to_owned());
                        expects_name = false;
                    }
                    _ => {}
                }
            }
            Token::Symbol if !started => return None,
            // MySQL ejecuta lo que hay dentro.
            Token::Symbol if text.starts_with("/*") => return None,
            Token::Symbol if quoted_until == Some(range.start) && quoted(text).is_some() => {
                name.iter_mut().for_each(|name| {
                    name.extend(text.chars().next());
                    name.extend(quoted(text));
                });
                quoted_until = Some(range.end);
            }
            Token::Symbol => {
                let listing = from == Some(true);
                match text {
                    "(" | "," if listing && depth == 0 => return None,
                    "(" => depth += 1,
                    ")" => depth = depth.checked_sub(1)?,
                    "." if listing && depth == 0 => expects_name = true,
                    _ if expects_name && depth == 0 => {
                        let inside = quoted(text)?;
                        name = Some(match text.starts_with('[') {
                            true => inside.replace("]]", "]"),
                            false => inside.to_owned(),
                        });
                        quoted_until = Some(range.end);
                        expects_name = false;
                    }
                    _ => {}
                }
            }
        }
    }
    name.filter(|_| !expects_name)
}

/// Colección de la que lee un `find()`.
fn collection(statement: &str) -> Option<String> {
    let Action::Cursor(command) = plan(statement).ok()?.action else {
        return None;
    };
    match command.into_iter().next()? {
        (name, node) if name.text == "find" => match node.value {
            Value::Text(name) => Some(name),
            _ => None,
        },
        _ => None,
    }
}

/// Lo que hay entre las comillas de un nombre.
fn quoted(text: &str) -> Option<&str> {
    let open = text
        .chars()
        .next()
        .filter(|c| matches!(c, '"' | '`' | '['))?;
    let close = if open == '[' { ']' } else { open };
    text.strip_prefix(open)?.strip_suffix(close)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn reads(sql: &str, table: Option<&str>) {
        let found = single_table(sql, &Syntax::POSTGRES);
        assert_eq!(found.as_deref(), table, "{sql}");
    }

    #[test]
    fn rows_of_one_table_are_found() {
        for (sql, table) in [
            ("select * from t", "t"),
            (
                "-- todo\nSELECT a, b AS c FROM app.\"Mi \"\"T\"\"\" x",
                "Mi \"T\"",
            ),
            (
                "select * from only a.b.t as x where a in (select 1 from y, z)",
                "t",
            ),
            (
                "select extract(year from d), (select max(a) from b) from t limit 5",
                "t",
            ),
            ("select * from t where a is distinct from b order by 1", "t"),
            ("select * from t for update", "t"),
        ] {
            reads(sql, Some(table));
        }
        let mysql = single_table("select * from `a`.`b``c` force index (x)", &Syntax::MYSQL);
        assert_eq!(mysql.as_deref(), Some("b`c"));
        for (sql, table) in [
            (
                "select top 5 * from a.[b]]c] x with (nolock) where d = 1 option (recompile)",
                Some("b]c"),
            ),
            ("select * from #t", Some("#t")),
            ("select * from t select * from u", None),
            ("select * from t cross apply f(t.a)", None),
            ("select * from t for json auto", None),
        ] {
            let found = single_table(sql, &Syntax::SQLSERVER);
            assert_eq!(found.as_deref(), table, "{sql}");
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for sql in [
            "",
            "select 1",
            "select * from t, t b",
            "select * from t a join t b on true",
            "select * from (select * from t) x",
            "select * from f(1)",
            "select * from t union all select * from t",
            "(select * from t)",
            "with t as (select 1) select * from t",
            "select a from t group by a",
            "select a into b from t",
            "delete from t",
            "select * from",
            "select * from t.",
        ] {
            reads(sql, None);
        }
    }
}
