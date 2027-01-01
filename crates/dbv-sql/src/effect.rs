//! Qué haría una sentencia, para avisar antes. Es una ayuda y no una barrera: no ve lo
//! que hacen las funciones, los disparadores o el SQL dinámico.

use dbv_core::capabilities::Syntax;

use crate::split::words;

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

#[cfg(test)]
mod tests {
    use super::*;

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
