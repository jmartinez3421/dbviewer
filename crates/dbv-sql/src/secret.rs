//! Sentencias que contienen una contraseña y no deben guardarse.

use dbv_core::capabilities::{Language, Syntax};

use crate::{
    split::{statements, words},
    tsql,
};

/// Ocupa el lugar de una sentencia que no se guarda.
const REMOVED: &str = "Aquí había una sentencia con una contraseña, que no se guarda.\n";

/// Indica si una sentencia define una contraseña o un secreto. Ante la duda dice que
/// sí, pero no mira los datos: `insert into usuarios …` no se reconoce.
pub fn defines_secret(statement: &str, syntax: &Syntax) -> bool {
    if syntax.language == Language::MongoDb {
        return dbv_mql::effect::defines_secret(statement);
    }
    if syntax.language == Language::Redis {
        return dbv_rql::effect::defines_secret(statement);
    }
    if syntax.brackets {
        return tsql::defines_secret(statement);
    }
    let text = statement.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
    // Almacén de secretos de Supabase.
    if has(&["vault.create_secret", "vault.update_secret"]) {
        return true;
    }
    let mut words = words(&text, syntax);
    let first = words.next().unwrap_or_default();
    let defines = match first {
        "create" | "alter" => {
            // «create or replace …»: lo que se crea está entre las primeras palabras.
            let kinds = ["user", "role", "group", "server", "subscription"];
            words.take(3).any(|word| kinds.contains(&word))
        }
        "set" | "grant" | "change" | "start" | "do" => true,
        _ => false,
    };
    defines && has(&["password", "passwd", "identified"])
}

/// El mismo texto sin las sentencias que definen una contraseña.
pub fn without_secrets(text: String, syntax: &Syntax) -> String {
    let mut clean = String::new();
    let mut copied = 0;
    for range in statements(&text, syntax) {
        if defines_secret(&text[range.clone()], syntax) {
            clean.push_str(&text[copied..range.start]);
            clean.push_str(match syntax.language {
                Language::Sql => "-- ",
                Language::MongoDb => "// ",
                Language::Redis => "# ",
            });
            clean.push_str(REMOVED);
            copied = range.end;
        }
    }
    if copied == 0 {
        return text;
    }
    clean.push_str(&text[copied..]);
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_with_a_password_are_recognized() {
        for text in [
            "create role ana login password 'clave'",
            "-- alta\nALTER USER ana WITH ENCRYPTED PASSWORD 'clave'",
            "create user mapping for ana server s options (user 'a', password 'clave')",
            "create subscription s connection 'host=h password=clave' publication p",
            "do $$ begin execute 'alter role ana password ''clave'''; end $$",
            "select vault.create_secret('clave', 'nombre')",
        ] {
            assert!(defines_secret(text, &Syntax::POSTGRES), "{text}");
        }
        for text in [
            "create user if not exists 'ana'@'%' identified by 'clave'",
            "# alta\nset password for 'ana' = 'clave'",
            "grant all on *.* to 'ana' identified by 'clave'",
            "change replication source to source_password = 'clave'",
            "create server s foreign data wrapper mysql options (password 'clave')",
        ] {
            assert!(defines_secret(text, &Syntax::MYSQL), "{text}");
        }
    }

    #[test]
    fn mentioning_a_password_is_not_enough() {
        for text in [
            "",
            "select password_hash from users",
            "create table users (id int, password text)",
            "alter role ana createdb",
            "set search_path = ventas",
        ] {
            assert!(!defines_secret(text, &Syntax::POSTGRES), "{text}");
        }
    }

    #[test]
    fn only_the_secret_statements_are_removed() {
        let clean = |text: &str| without_secrets(text.into(), &Syntax::POSTGRES);
        let text = "select 1;\nselect 'password'";
        assert_eq!(clean(text), text);
        let text = "select 1;\ncreate role a password 'x;y';\nselect 2;";
        assert_eq!(clean(text), format!("select 1;\n-- {REMOVED};\nselect 2;"));
        // También mientras se escribe, con las comillas sin cerrar.
        assert_eq!(clean("alter role a password 'cla"), format!("-- {REMOVED}"));
    }
}
