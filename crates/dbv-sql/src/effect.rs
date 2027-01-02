//! Qué haría una sentencia, para avisar antes. Es una ayuda y no una barrera: no ve lo
//! que hacen las funciones, los disparadores o el SQL dinámico.

use dbv_core::capabilities::{Language, Syntax};

use crate::split::{Token, tokens, words};
use crate::{mongo, redis, tsql};

/// Indica si alguna de las sentencias, ejecutadas en orden, confirmaría por su cuenta
/// cambios que aún se podían revertir. `open` es si ya hay una transacción y `manual`,
/// si se abre una cuando no la hay.
pub fn commits_silently<'a>(
    statements: impl IntoIterator<Item = &'a str>,
    mut open: bool,
    manual: bool,
    syntax: &Syntax,
) -> bool {
    if !syntax.ddl_commits {
        return false;
    }
    statements.into_iter().any(|text| {
        let kind = transaction(text, syntax);
        let silent = open && matches!(kind, Kind::Begins | Kind::Commits);
        open = match kind {
            Kind::Begins => true,
            Kind::Commits | Kind::Ends => false,
            Kind::Other => open || manual,
        };
        silent
    })
}

enum Kind {
    Begins,
    /// Confirma lo anterior como efecto secundario.
    Commits,
    /// La cierra porque así se pidió.
    Ends,
    Other,
}

fn transaction(text: &str, syntax: &Syntax) -> Kind {
    let text = text.to_ascii_lowercase();
    let mut words = words(&text, syntax);
    let first = words.next().unwrap_or_default();
    let mut next = || words.next().unwrap_or_default();
    match first {
        "begin" => Kind::Begins,
        "start" if next() == "transaction" => Kind::Begins,
        "commit" => Kind::Ends,
        "rollback" => match next() {
            "to" => Kind::Other,
            "work" if next() == "to" => Kind::Other,
            _ => Kind::Ends,
        },
        // Las tablas temporales son de la sesión y no confirman nada.
        "create" | "drop" if next() == "temporary" => Kind::Other,
        "lock" if next() == "instance" => Kind::Other,
        "set" if next() == "password" => Kind::Commits,
        "alter" | "analyze" | "cache" | "change" | "check" | "create" | "drop" | "flush"
        | "grant" | "install" | "lock" | "optimize" | "rename" | "repair" | "reset" | "revoke"
        | "start" | "stop" | "truncate" | "uninstall" => Kind::Commits,
        _ => Kind::Other,
    }
}

/// Las sentencias se pueden ejecutar en una sola transacción y revertir todas juntas: no
/// abren ni cierran ninguna, y el motor admite ahí lo que hacen.
pub fn is_revertible<'a>(statements: impl IntoIterator<Item = &'a str>, syntax: &Syntax) -> bool {
    statements.into_iter().all(|text| {
        if syntax.brackets {
            return tsql::is_revertible(text);
        }
        // Para conocer una sentencia basta con su principio, y puede ser enorme.
        let words: Vec<_> = words(text, syntax)
            .take(6)
            .map(str::to_ascii_lowercase)
            .collect();
        let start: Vec<_> = words.iter().map(String::as_str).collect();
        let apart = match start[..] {
            // En PostgreSQL equivalen a `commit` y `rollback`.
            ["end" | "abort" | "vacuum", ..] => true,
            ["create" | "drop", "database" | "tablespace", ..] | ["alter", "system", ..] => true,
            ["create" | "drop" | "reindex", ..] => start.contains(&"concurrently"),
            _ => false,
        };
        !apart
            && match transaction(&start.join(" "), syntax) {
                Kind::Begins | Kind::Ends => false,
                Kind::Commits => !syntax.ddl_commits,
                Kind::Other => true,
            }
    })
}

/// Crea, cambia o borra tablas: lo que se sabía de ellas ya no vale.
pub fn restructures(text: &str, syntax: &Syntax) -> bool {
    if syntax.language == Language::MongoDb {
        return dbv_mql::effect::restructures(text);
    }
    if syntax.language == Language::Redis {
        return dbv_rql::effect::restructures(text);
    }
    if syntax.brackets {
        return tsql::restructures(text);
    }
    let text = text.to_ascii_lowercase();
    let first = words(&text, syntax).next();
    first.is_some_and(|word| matches!(word, "create" | "alter" | "drop" | "rename"))
}

/// Algo que puede destruir muchos datos de una vez.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Danger {
    /// Un `update` sin `where`.
    UpdatesAll,
    /// Un `delete` sin `where`.
    DeletesAll,
    Drops,
    Truncates,
    /// El resultado sustituye a lo que hubiera en otra parte.
    Replaces,
}

/// Lo más peligroso que haría una sentencia, si hay algo.
pub fn danger(text: &str, syntax: &Syntax) -> Option<Danger> {
    if syntax.language == Language::MongoDb {
        return mongo::danger(text);
    }
    if syntax.language == Language::Redis {
        return redis::danger(text);
    }
    let text = text.to_ascii_lowercase();
    if syntax.brackets {
        return tsql::danger(&text);
    }
    let mut all = words(&text, syntax);
    match all.next()? {
        "drop" => return Some(Danger::Drops),
        "truncate" => return Some(Danger::Truncates),
        "alter" if all.any(|word| word == "drop") => return Some(Danger::Drops),
        // Solo `explain analyze` ejecuta la sentencia.
        "explain" if !all.take(5).any(|word| word == "analyze") => return None,
        "update" | "delete" | "with" | "explain" | "select" | "insert" => {}
        _ => return None,
    }
    // Cambios sin `where` hasta ahora, con la profundidad de paréntesis de cada uno.
    let mut open: Vec<(usize, Danger)> = Vec::new();
    let mut depth = 0;
    // Ahí puede empezar una orden: «for update» o una columna «delete» no lo son.
    let mut starts = true;
    for (token, range) in tokens(&text, syntax) {
        match token {
            Token::Space => continue,
            Token::Word("where") => open.retain(|(at, _)| *at != depth),
            Token::Word("update") if starts => open.push((depth, Danger::UpdatesAll)),
            Token::Word("delete") if starts => open.push((depth, Danger::DeletesAll)),
            Token::Word("explain" | "analyze" | "verbose") if starts => continue,
            Token::Word(_) => {}
            Token::Symbol => {
                for symbol in text[range].chars() {
                    match symbol {
                        '(' => depth += 1,
                        ')' => {
                            // Terminó sin `where`: ya no puede aparecer.
                            if let Some((_, danger)) = open.iter().find(|(at, _)| *at == depth) {
                                return Some(*danger);
                            }
                            depth = depth.saturating_sub(1);
                        }
                        _ => {
                            starts = false;
                            continue;
                        }
                    }
                    starts = true;
                }
                continue;
            }
        }
        starts = false;
    }
    open.first().map(|(_, danger)| *danger)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_cannot_be_reverted_is_recognized() {
        let whole = |text, syntax| is_revertible([text], &syntax);
        for text in [
            "begin",
            "commit",
            "/* ya */ END",
            "vacuum t",
            "create unique index concurrently i on t (a)",
            "create database d",
        ] {
            assert!(!whole(text, Syntax::POSTGRES), "{text}");
        }
        for text in ["create table t (a int)", "insert into t values ('commit')"] {
            assert!(whole(text, Syntax::POSTGRES), "{text}");
        }
        assert!(!whole("create table t (a int)", Syntax::MYSQL));
        assert!(whole("create temporary table t (a int)", Syntax::MYSQL));
        assert!(whole("insert into t values (1)", Syntax::MYSQL));
    }

    #[test]
    fn what_destroys_many_rows_is_recognized() {
        let found = |text| danger(text, &Syntax::POSTGRES);
        for (text, expected) in [
            ("update t set a = 1", Danger::UpdatesAll),
            ("/* ya */ DELETE FROM t", Danger::DeletesAll),
            ("delete from t -- where id = 1", Danger::DeletesAll),
            ("update t set a = 'where'", Danger::UpdatesAll),
            (
                "update t set a = (select b from u where u.id = 1)",
                Danger::UpdatesAll,
            ),
            (
                "with x as (select 1 where true) delete from t",
                Danger::DeletesAll,
            ),
            (
                "with x as (delete from t returning *) select * from x where a",
                Danger::DeletesAll,
            ),
            ("explain analyze update t set a = 1", Danger::UpdatesAll),
            ("explain (analyze) delete from t", Danger::DeletesAll),
            ("drop table t", Danger::Drops),
            ("alter table t drop column a", Danger::Drops),
            ("truncate t", Danger::Truncates),
        ] {
            assert_eq!(found(text), Some(expected), "{text}");
        }
        for text in [
            "",
            "update t set a = 1 where id = 1",
            "update t set a = (select 1) where id = 1",
            "with x as (select 1) update t set a = 1 where b in (select 2)",
            "select * from t for update",
            "insert into t values (1) on conflict (id) do update set a = 1",
            "select \"delete\" from t",
            "alter table t add a int",
            "explain delete from t",
            "create table t (id int references u on delete cascade)",
            "grant update on t to ana",
        ] {
            assert_eq!(found(text), None, "{text}");
        }
    }

    fn commits(script: &[&str], open: bool, manual: bool) -> bool {
        commits_silently(script.iter().copied(), open, manual, &Syntax::MYSQL)
    }

    #[test]
    fn changing_the_structure_commits_what_was_pending() {
        for text in [
            "create table t (id int)",
            "-- borra\nDROP TABLE t",
            "truncate t",
            "set password = 'x'",
            "start transaction",
            "begin",
        ] {
            assert!(commits(&[text], true, false), "{text}");
            assert!(
                !commits(&[text], false, true),
                "{text}: no había nada pendiente"
            );
        }
        for text in [
            "insert into t values (1)",
            "create temporary table t (id int)",
            "set names utf8mb4",
            "rollback to savepoint a",
            "commit",
            "rollback",
        ] {
            assert!(!commits(&[text], true, true), "{text}");
        }
    }

    #[test]
    fn a_script_is_followed_step_by_step() {
        let (insert, create) = ("insert into t values (1)", "create table u (id int)");
        assert!(commits(&[insert, create], false, true));
        assert!(
            !commits(&[insert, create], false, false),
            "cada una se confirma sola"
        );
        assert!(!commits(&[insert, "commit", create], false, true));
        assert!(commits(&["begin", insert, create], false, false));
        assert!(commits(&[insert, "rollback to a", create], false, true));
    }

    #[test]
    fn it_does_not_happen_where_ddl_is_transactional() {
        let script = ["insert into t values (1)", "drop table t"];
        assert!(!commits_silently(script, true, true, &Syntax::POSTGRES));
    }
}
