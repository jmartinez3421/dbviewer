//! Lo que se deduce de una colección: sus campos, sus índices y cómo crearla.

use dbv_core::{
    connector::{Field, Key, KeyKind},
    value::LogicalType,
};
use dbv_mql::{format::format, write};
use mongodb::bson::{Bson, Document, RawBsonRef, RawDocument};

use crate::values::{logical_type, shell, shell_document, type_name};

/// Campos que se muestran de una colección.
const MAX_FIELDS: usize = 300;

/// Niveles de documentos dentro de otros.
const MAX_DEPTH: usize = 8;

/// Lo que se ha visto de un grupo de documentos.
#[derive(Default)]
pub(crate) struct Sample {
    documents: usize,
    fields: Vec<(String, Seen)>,
}

#[derive(Default)]
struct Seen {
    times: usize,
    types: Vec<&'static str>,
    /// Tipos de lo que hay dentro, si es una lista.
    items: Vec<&'static str>,
    inside: Sample,
}

fn note(types: &mut Vec<&'static str>, name: &'static str) {
    if !types.contains(&name) {
        types.push(name);
    }
}

impl Sample {
    pub(crate) fn add(&mut self, document: &RawDocument) {
        self.look(document, 0);
    }

    fn look(&mut self, document: &RawDocument, depth: usize) {
        self.documents += 1;
        for (name, value) in document.into_iter().map_while(Result::ok) {
            let name = name.as_str();
            let at = match self.fields.iter().position(|(seen, _)| seen == name) {
                Some(at) => at,
                // Un documento que usa datos como nombres puede tener miles.
                None if self.fields.len() >= MAX_FIELDS => continue,
                None => {
                    self.fields.push((name.to_owned(), Seen::default()));
                    self.fields.len() - 1
                }
            };
            let seen = &mut self.fields[at].1;
            seen.times += 1;
            note(&mut seen.types, type_name(&value));
            if depth >= MAX_DEPTH {
                continue;
            }
            match value {
                RawBsonRef::Document(inside) => seen.inside.look(inside, depth + 1),
                RawBsonRef::Array(items) => {
                    for item in items.into_iter().map_while(Result::ok).take(100) {
                        note(&mut seen.items, type_name(&item));
                        if let RawBsonRef::Document(inside) = item {
                            seen.inside.look(inside, depth + 1);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Los campos de fuera, con sus tipos.
    pub(crate) fn columns(self) -> Vec<(String, String, LogicalType)> {
        let fields = self.fields.into_iter();
        let fields = fields.map(|(name, seen)| {
            let logical_type = logical_type(&seen.types);
            (name, seen.types.join(" | "), logical_type)
        });
        fields.collect()
    }

    pub(crate) fn fields(&self) -> Vec<Field> {
        let mut found = Vec::new();
        self.list("", &mut found);
        found
    }

    fn list(&self, parent: &str, found: &mut Vec<Field>) {
        for (name, seen) in &self.fields {
            if found.len() >= MAX_FIELDS {
                return;
            }
            let name = format!("{parent}{name}");
            let types = seen
                .types
                .iter()
                .map(|kind| match (*kind, seen.items.as_slice()) {
                    ("array", [item]) => format!("array<{item}>"),
                    (kind, _) => kind.to_owned(),
                });
            let mut native_type = types.collect::<Vec<_>>().join(" | ");
            if seen.times < self.documents {
                // Nunca «0 %» de algo que se ha visto.
                let share = (seen.times * 100 / self.documents).max(1);
                native_type.push_str(&format!(" ({share} %)"));
            }
            found.push(Field {
                name: name.clone(),
                native_type,
                logical_type: logical_type(&seen.types),
                inferred: true,
            });
            seen.inside.list(&format!("{name}."), found);
        }
    }
}

/// Un índice, como lo describe el servidor.
pub(crate) fn key(index: &Document) -> Option<Key> {
    let name = index.get_str("name").ok()?;
    let fields = index.get_document("key").ok()?;
    let unique = index.get_bool("unique").unwrap_or(false);
    let mut definition = shell_document(fields);
    for (option, text) in [
        ("unique", "unique"),
        ("sparse", "sparse"),
        ("hidden", "hidden"),
    ] {
        if index.get_bool(option).unwrap_or(false) {
            definition.push_str(&format!(" {text}"));
        }
    }
    for option in ["expireAfterSeconds", "partialFilterExpression"] {
        if let Some(value) = index.get(option) {
            definition.push_str(&format!(" {option}: {}", shell(value)));
        }
    }
    Some(Key {
        name: name.to_owned(),
        kind: match (name, unique) {
            ("_id_", _) => KeyKind::Primary,
            (_, true) => KeyKind::Unique,
            _ => KeyKind::Index,
        },
        definition,
    })
}

/// Órdenes que crean una colección o una vista, y sus índices.
pub(crate) fn definition(database: &str, info: &Document, indexes: &[Document]) -> String {
    let name = info.get_str("name").unwrap_or_default();
    let mut options = info.get_document("options").cloned().unwrap_or_default();
    let quoted = write::text(name);
    let mut orders = vec![match options.remove("viewOn") {
        Some(origin) => {
            let stages = options
                .remove("pipeline")
                .unwrap_or(Bson::Array(Vec::new()));
            let rest = match options.is_empty() {
                true => String::new(),
                false => format!(", {}", shell_document(&options)),
            };
            format!(
                "db.createView({quoted}, {}, {}{rest})",
                shell(&origin),
                shell(&stages)
            )
        }
        None if options.is_empty() => format!("db.createCollection({quoted})"),
        None => format!(
            "db.createCollection({quoted}, {})",
            shell_document(&options)
        ),
    }];
    for index in indexes {
        let Ok(fields) = index.get_document("key") else {
            continue;
        };
        if index.get_str("name").is_ok_and(|name| name == "_id_") {
            continue;
        }
        let mut options = index.clone();
        for known in ["v", "key", "ns"] {
            options.remove(known);
        }
        let collection = write::collection(name);
        let fields = shell_document(fields);
        let options = shell_document(&options);
        orders.push(format!("db{collection}.createIndex({fields}, {options})"));
    }
    let orders = orders
        .into_iter()
        .map(|order| format(&order).unwrap_or(order));
    let orders: String = orders.map(|order| format!("{order};\n")).collect();
    format!("use {database}\n\n{orders}")
}

#[cfg(test)]
mod tests {
    use mongodb::bson::{RawDocumentBuf, doc};

    use super::*;

    #[test]
    fn fields_are_inferred_from_a_sample() {
        let mut sample = Sample::default();
        for document in [
            doc! { "_id": 1, "d": { "c": "x" }, "l": [{ "p": 1 }, { "p": 2.5, "q": null }] },
            doc! { "_id": "a", "d": { "c": "y", "z": 1_i64 }, "t": ["a"] },
        ] {
            sample.add(&RawDocumentBuf::try_from(&document).unwrap());
        }
        let fields = sample.fields();
        let found: Vec<_> = fields
            .iter()
            .map(|field| (field.name.as_str(), field.native_type.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("_id", "int | string"),
                ("d", "object"),
                ("d.c", "string"),
                ("d.z", "long (50 %)"),
                ("l", "array<object> (50 %)"),
                ("l.p", "int | double"),
                ("l.q", "null (50 %)"),
                ("t", "array<string> (50 %)"),
            ]
        );
    }

    #[test]
    fn a_collection_is_created_again_with_its_definition() {
        let info = doc! { "name": "a b", "options": { "capped": true, "size": 4096 } };
        let indexes = [
            doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
            doc! { "v": 2, "key": { "x.y": -1 }, "name": "n", "unique": true },
        ];
        assert_eq!(
            definition("t", &info, &indexes),
            "use t\n\n\
             db.createCollection(\"a b\", { capped: true, size: 4096 });\n\
             db.getCollection(\"a b\").createIndex({ \"x.y\": -1 }, { name: \"n\", unique: true });\n"
        );
        let info = doc! { "name": "v", "options": { "viewOn": "a", "pipeline": [] } };
        assert!(definition("t", &info, &[]).ends_with("db.createView(\"v\", \"a\", []);\n"));
        assert_eq!(
            key(&indexes[1]).unwrap().definition,
            "{ \"x.y\": -1 } unique"
        );
    }
}
