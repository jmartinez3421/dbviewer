//! Qué haría una orden, para avisar antes. Es una ayuda y no una barrera.

use crate::{
    lex::tokens,
    plan::{Action, plan},
    roles::bare,
    value::{Document, Value, get},
};

/// Algo que puede destruir muchos datos de una vez.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Danger {
    UpdatesAll,
    DeletesAll,
    Drops,
    /// El resultado sustituye a una colección.
    Replaces,
}

/// La orden que recibiría el servidor, si solo es una.
fn command(text: &str) -> Option<Document> {
    match plan(text).ok()?.action {
        Action::Cursor(command) | Action::Command(command, _) => Some(command),
        Action::Use(_) | Action::Rename { .. } => None,
    }
}

fn stage<'a>(command: &'a Document, name: &str) -> Option<&'a Value> {
    let Value::List(stages) = &get(command, "pipeline")?.value else {
        return None;
    };
    let found = stages
        .iter()
        .find_map(|stage| get(stage.value.as_document()?, name));
    found.map(|node| &node.value)
}

pub fn danger(text: &str) -> Option<Danger> {
    if let Action::Rename { replace, .. } = plan(text).ok()?.action {
        return replace.then_some(Danger::Replaces);
    }
    let command = command(text)?;
    let (name, _) = command.first()?;
    // Alguno de los cambios afecta a todos los documentos.
    let all = |list: &str, several: fn(&Document) -> bool| {
        let Some(Value::List(changes)) = get(&command, list).map(|node| &node.value) else {
            return false;
        };
        let mut changes = changes.iter().filter_map(|node| node.value.as_document());
        changes.any(|change| {
            let filter = get(change, "q").and_then(|node| node.value.as_document());
            several(change) && filter.is_some_and(Vec::is_empty)
        })
    };
    let many = |change: &Document| {
        get(change, "multi").is_some_and(|node| node.value == Value::Bool(true))
    };
    let unlimited =
        |change: &Document| get(change, "limit").is_some_and(|node| node.value == Value::Int(0));
    match name.text.as_str() {
        "drop" | "dropDatabase" | "dropIndexes" => Some(Danger::Drops),
        "update" if all("updates", many) => Some(Danger::UpdatesAll),
        "delete" if all("deletes", unlimited) => Some(Danger::DeletesAll),
        "aggregate" if stage(&command, "$out").is_some() => Some(Danger::Replaces),
        _ => None,
    }
}

/// Crea, cambia o borra colecciones o índices.
pub fn restructures(text: &str) -> bool {
    if let Ok(plan) = plan(text)
        && let Action::Rename { .. } = plan.action
    {
        return true;
    }
    let Some(command) = command(text) else {
        return false;
    };
    let name = command.first().map_or("", |(key, _)| key.text.as_str());
    match name {
        "aggregate" => ["$out", "$merge"]
            .iter()
            .any(|name| stage(&command, name).is_some()),
        name => [
            "collMod",
            "create",
            "createIndexes",
            "drop",
            "dropDatabase",
            "dropIndexes",
            "renameCollection",
        ]
        .contains(&name),
    }
}

/// Define una contraseña. También lo reconoce en un texto a medio escribir.
pub fn defines_secret(text: &str) -> bool {
    let secret = [
        "changeUserPassword",
        "createUser",
        "pwd",
        "saslStart",
        "updateUser",
    ];
    let code = tokens(text);
    code.iter().any(|token| secret.contains(&bare(token)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_destroys_many_documents_is_recognized() {
        for (text, expected) in [
            (
                "db.a.updateMany({}, { $set: { x: 1 } })",
                Some(Danger::UpdatesAll),
            ),
            ("db.a.deleteMany({})", Some(Danger::DeletesAll)),
            ("// ya\ndb.a.drop()", Some(Danger::Drops)),
            ("db.dropDatabase()", Some(Danger::Drops)),
            ("db.a.aggregate([{ $out: 'b' }])", Some(Danger::Replaces)),
            ("db.a.renameCollection('b', true)", Some(Danger::Replaces)),
            ("db.runCommand({ drop: 'a' })", Some(Danger::Drops)),
            ("db.a.updateOne({}, { $set: { x: 1 } })", None),
            ("db.a.deleteMany({ x: 1 })", None),
            ("explain db.a.deleteMany({})", None),
            ("db.a.find({})", None),
            ("use a", None),
            ("", None),
        ] {
            assert_eq!(danger(text), expected, "{text}");
        }
    }

    #[test]
    fn changes_of_structure_are_recognized() {
        for text in [
            "db.createCollection('a')",
            "db.a.createIndex({ x: 1 })",
            "db.a.renameCollection('b')",
            "db.a.aggregate([{ $merge: { into: 'b' } }])",
        ] {
            assert!(restructures(text), "{text}");
        }
        assert!(!restructures("db.a.insertOne({})"));
    }

    #[test]
    fn passwords_are_recognized() {
        assert!(defines_secret(
            "db.runCommand({ createUser: 'ana', pwd: 'x' })"
        ));
        assert!(defines_secret("db.runCommand({ \"pwd\": 'a medi"));
        assert!(!defines_secret("db.a.find({ nota: 'el pwd' })"));
    }
}
