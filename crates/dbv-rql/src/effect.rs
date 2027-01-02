//! Qué haría una orden, para avisar antes. Es una ayuda y no una barrera: no ve lo que hacen
//! los scripts.

use crate::{
    commands::find,
    plan::{Words, plan},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Danger {
    /// Borra todas las claves de la base de datos, o de todas.
    DeletesAll,
    /// Apaga el servidor.
    Stops,
}

fn names(text: &str) -> Vec<(String, Words)> {
    let orders = plan(text).unwrap_or_default();
    let commands = orders.into_iter().flat_map(|order| order.commands);
    let named = commands.map(|words| {
        let first = || String::from_utf8_lossy(&words[0]).to_ascii_uppercase();
        let name = find(&words).map_or_else(first, |command| command.name.to_owned());
        (name, words)
    });
    named.collect()
}

pub fn danger(text: &str) -> Option<Danger> {
    names(text)
        .iter()
        .find_map(|(name, _)| match name.as_str() {
            "FLUSHALL" | "FLUSHDB" => Some(Danger::DeletesAll),
            "SHUTDOWN" => Some(Danger::Stops),
            _ => None,
        })
}

/// Crea, borra o cambia de nombre claves enteras. No cuenta las que también cambian su
/// contenido: volver a leer las claves después de cada una sería demasiado.
pub fn restructures(text: &str) -> bool {
    names(text).iter().any(|(name, _)| {
        matches!(
            name.as_str(),
            "DEL"
                | "UNLINK"
                | "RENAME"
                | "RENAMENX"
                | "COPY"
                | "MOVE"
                | "RESTORE"
                | "SWAPDB"
                | "FLUSHALL"
                | "FLUSHDB"
        )
    })
}

/// Lleva una contraseña que no debe guardarse. Ante la duda dice que sí.
pub fn defines_secret(text: &str) -> bool {
    let has = |words: &Words, wanted: &[&str]| {
        words.iter().any(|word| {
            let word = String::from_utf8_lossy(word).to_ascii_lowercase();
            wanted.iter().any(|wanted| word.contains(wanted))
        })
    };
    let all = names(text);
    if all.is_empty() {
        // No se entiende, pero se guardaría igual.
        let text = text.to_ascii_lowercase();
        return ["auth", "setuser", "pass"]
            .iter()
            .any(|word| text.contains(word));
    }
    all.iter().any(|(name, words)| match name.as_str() {
        "AUTH" | "ACL SETUSER" => true,
        "HELLO" | "MIGRATE" => has(words, &["auth"]),
        "CONFIG SET" => has(words, &["pass", "auth", "user"]),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dangerous_orders_are_recognized() {
        assert_eq!(danger("flushdb async"), Some(Danger::DeletesAll));
        assert_eq!(danger("SHUTDOWN"), Some(Danger::Stops));
        assert_eq!(danger("DEL a"), None);
        assert!(restructures("IF GET a = 1 THEN UNLINK a") && !restructures("SET a 1"));
    }

    #[test]
    fn passwords_are_recognized() {
        for text in [
            "auth x",
            "ACL SETUSER ana on >x",
            "config set requirepass x",
            "AUTH \"sin cerrar",
            "MIGRATE h 1 k 0 5 AUTH x",
        ] {
            assert!(defines_secret(text), "{text}");
        }
        assert!(!defines_secret("SET auth 1") && !defines_secret("CONFIG GET requirepass"));
    }
}
