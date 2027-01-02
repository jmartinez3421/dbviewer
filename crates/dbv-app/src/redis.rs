//! Sugerencias para las órdenes de Redis, con las claves que se conocen.

use dbv_core::connector::{ObjectKind, ValueKind};
use dbv_rql::{
    commands::{self, Command, Family},
    complete::{Context, Place, call, context},
    write,
};

use crate::complete::{Completer, Kind, Suggestion, Suggestions, best};

/// Cómo se llama en la aplicación lo que guarda una clave.
pub fn type_name(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Text => "string",
        ValueKind::Hash => "hash",
        ValueKind::List => "lista",
        ValueKind::Set => "conjunto",
        ValueKind::SortedSet => "conjunto ordenado",
        ValueKind::Stream => "stream",
        ValueKind::Json => "JSON",
        ValueKind::Other => "otro tipo",
    }
}

fn fits(kind: ValueKind, family: Family) -> bool {
    let needed = match family {
        Family::String => ValueKind::Text,
        Family::Hash => ValueKind::Hash,
        Family::List => ValueKind::List,
        Family::Set => ValueKind::Set,
        Family::SortedSet => ValueKind::SortedSet,
        Family::Stream => ValueKind::Stream,
        Family::Json => ValueKind::Json,
        Family::Other => return true,
    };
    kind == needed
}

impl Completer {
    pub(crate) async fn find_redis(&self, text: &str, cursor: usize) -> Suggestions {
        let Some(context) = context(text, cursor) else {
            return Suggestions::default();
        };
        let prefix = &context.prefix;
        let found = match &context.place {
            Place::Name => {
                let orders = commands::all().iter();
                let mut found: Vec<_> = orders
                    .map(|order| word(order.name, order.usage(), Kind::Function, prefix))
                    .collect();
                found.push(word("IF", "orden = valor THEN orden", Kind::Word, prefix));
                found
            }
            Place::Second(first) => {
                let usage = |part: &str| {
                    let order = commands::find(&[first.as_str(), part]);
                    order.map_or("", |order: &Command| order.usage())
                };
                commands::parts(first)
                    .map(|part| word(part, usage(part), Kind::Function, prefix))
                    .collect()
            }
            Place::Key(family) => {
                let pattern = call(text, cursor).is_some_and(|(order, _)| order.name == "KEYS");
                self.keys_like(&context, *family, pattern).await
            }
            Place::Field(key) => match self.find_key(&write::name(key)).await {
                Some((path, _)) => {
                    let fields = self.catalog.fields(&path).await;
                    let fields = fields.iter();
                    fields
                        .map(|(name, value)| Suggestion {
                            label: name.clone(),
                            text: written(&write::key(name), &context),
                            cursor: None,
                            detail: value.clone(),
                            kind: Kind::Column,
                        })
                        .collect()
                }
                None => Vec::new(),
            },
            Place::Options(options) => options
                .iter()
                .map(|name| word(name, "", Kind::Word, prefix))
                .collect(),
        };
        Suggestions {
            start: context.start,
            end: context.end,
            items: best(found, prefix, &text[context.start..context.end]),
        }
    }

    /// Lo que hay en la carpeta que se está escribiendo.
    async fn keys_like(&self, context: &Context, family: Family, pattern: bool) -> Vec<Suggestion> {
        let (folder, objects) = self.folder(&context.prefix).await;
        let inside = folder.concat();
        let found = objects.into_iter().filter_map(|(name, kind)| {
            let label = format!("{inside}{name}");
            let (text, detail) = match kind {
                ObjectKind::Key(kind) if fits(kind, family) => {
                    (write::key(&label), type_name(kind))
                }
                ObjectKind::Key(_) => return None,
                _ if pattern => (write::starting_with(&label), "carpeta"),
                _ => (label.clone().into_bytes(), "carpeta"),
            };
            Some(Suggestion {
                text: written(&text, context),
                label,
                cursor: None,
                detail: detail.to_owned(),
                kind: Kind::Table,
            })
        });
        found.collect()
    }

    /// La carpeta más profunda por la que empieza un nombre, y lo que contiene.
    async fn folder(&self, name: &str) -> (Vec<String>, Vec<(String, ObjectKind)>) {
        let (mut path, mut rest) = (Vec::new(), name);
        loop {
            let objects = self.catalog.objects(&path).await;
            let mut folders = objects.iter().filter(|(_, kind)| kind.is_container());
            let next = folders.find_map(|(name, _)| Some((name.clone(), rest.strip_prefix(name)?)));
            let Some((name, left)) = next else {
                return (path, objects);
            };
            path.push(name);
            rest = left;
        }
    }

    /// Dónde está una clave en el árbol.
    pub(crate) async fn find_key(&self, name: &str) -> Option<(Vec<String>, ObjectKind)> {
        let (mut path, objects) = self.folder(name).await;
        let inside = path.concat();
        let rest = &name[inside.len()..];
        let mut keys = objects.into_iter();
        let (name, kind) = keys.find(|(name, kind)| !kind.is_container() && name == rest)?;
        path.push(name);
        Some((path, kind))
    }
}

fn written(value: &[u8], context: &Context) -> String {
    match context.quoted {
        true => write::quoted(value),
        false => write::word(value),
    }
}

/// En minúsculas si se está escribiendo así.
fn word(name: &str, detail: &str, kind: Kind, prefix: &str) -> Suggestion {
    let lower = prefix.contains(char::is_lowercase) && !prefix.contains(char::is_uppercase);
    let name = match lower {
        true => name.to_lowercase(),
        false => name.to_owned(),
    };
    Suggestion {
        label: name.clone(),
        text: name,
        cursor: None,
        detail: detail.to_owned(),
        kind,
    }
}
