//! Sugerencias para las órdenes de MongoDB.

use dbv_core::connector::ObjectKind;
use dbv_mql::{
    complete::{Context, Place, context},
    methods::{Method, Owner, methods},
    parse::CONSTRUCTORS,
    write,
};

use crate::complete::{Completer, Kind, Suggestion, Suggestions, best};

/// Con qué empieza una orden.
const STARTS: &[(&str, &str)] = &[
    ("db", ""),
    ("explain", "ver el plan de una orden"),
    ("show collections", "colecciones de la base de datos"),
    ("show dbs", "bases de datos"),
    ("use", "cambiar de base de datos"),
];

impl Completer {
    pub(crate) async fn find_mongo(&self, text: &str, cursor: usize) -> Suggestions {
        let Some(context) = context(text, cursor) else {
            return Suggestions::default();
        };
        let after = &text[context.end..];
        let found = match &context.place {
            Place::Start => STARTS
                .iter()
                .map(|(name, detail)| suggestion(name, detail, Kind::Word))
                .collect(),
            Place::Show => ["collections", "dbs"]
                .iter()
                .map(|name| suggestion(name, "", Kind::Word))
                .collect(),
            Place::Method(owner) => self.methods(*owner, &context, after).await,
            Place::Database => {
                let names = self.databases().await;
                names
                    .iter()
                    .map(|name| written(name, "base de datos", Kind::Table, &context))
                    .collect()
            }
            Place::Collection => {
                let names = self.collections(&context).await;
                names
                    .iter()
                    .map(|(name, detail)| quoted(name, detail, Kind::Table, &context))
                    .collect()
            }
            Place::Key { operators, fields } => {
                let mut found = Vec::new();
                if let Some(parent) = fields {
                    for (name, kind) in self.inside(&context, parent).await {
                        found.push(key(&name, &kind, Kind::Column, &context, after));
                    }
                }
                for name in operators.iter().copied().flatten() {
                    found.push(key(name, "operador", Kind::Word, &context, after));
                }
                found
            }
            Place::Field => {
                let fields = self.inside(&context, "").await;
                fields
                    .iter()
                    .map(|(name, kind)| quoted(name, kind, Kind::Column, &context))
                    .collect()
            }
            Place::Path => {
                let fields = self.inside(&context, "").await;
                fields
                    .iter()
                    .map(|(name, kind)| quoted(&format!("${name}"), kind, Kind::Column, &context))
                    .collect()
            }
            Place::Value => values(),
        };
        Suggestions {
            start: context.start,
            end: context.end,
            items: best(found, &context.prefix, &text[context.start..context.end]),
        }
    }

    async fn methods(&self, owner: Owner, context: &Context, after: &str) -> Vec<Suggestion> {
        let mut found = Vec::new();
        if owner != Owner::Cursor {
            // `db.ventas.` también puede ser el principio de `ventas.2026`.
            let prefix = match &context.collection {
                Some(name) => format!("{name}."),
                None => String::new(),
            };
            for (name, detail) in self.collections(context).await {
                let Some(rest) = name.strip_prefix(&prefix) else {
                    continue;
                };
                let text = match prefix.is_empty() {
                    true => write::collection(&name).trim_start_matches('.').to_owned(),
                    false => rest.to_owned(),
                };
                found.push(Suggestion {
                    text,
                    ..suggestion(rest, detail, Kind::Table)
                });
            }
        }
        let opened = after.starts_with('(');
        found.extend(methods(owner).iter().map(|method| call(method, opened)));
        found
    }

    async fn databases(&self) -> Vec<String> {
        let objects = self.catalog.objects(&[]).await.into_iter();
        objects
            .filter(|(_, kind)| *kind == ObjectKind::Catalog)
            .map(|(name, _)| name)
            .collect()
    }

    fn database(&self, context: &Context) -> Vec<String> {
        match &context.database {
            Some(name) => vec![name.clone()],
            None => self.namespace.clone(),
        }
    }

    async fn collections(&self, context: &Context) -> Vec<(String, &'static str)> {
        let database = self.database(context);
        let objects = self.catalog.objects(&database).await.into_iter();
        objects
            .map(|(name, kind)| match kind {
                ObjectKind::View => (name, "vista"),
                _ => (name, "colección"),
            })
            .collect()
    }

    /// Campos que hay dentro de otro, o todos si no se dice cuál.
    async fn inside(&self, context: &Context, parent: &str) -> Vec<(String, String)> {
        let Some(collection) = &context.collection else {
            return Vec::new();
        };
        let mut path = self.database(context);
        // Hay que saber antes qué es, y puede que aún no exista.
        let objects = self.catalog.objects(&path).await;
        if !objects.iter().any(|(name, _)| name == collection) {
            return Vec::new();
        }
        path.push(collection.clone());
        let prefix = match parent {
            "" => String::new(),
            parent => format!("{parent}."),
        };
        let fields = self.catalog.fields(&path).await.into_iter();
        fields
            .filter_map(|(name, kind)| Some((name.strip_prefix(&prefix)?.to_owned(), kind)))
            .collect()
    }
}

fn suggestion(name: &str, detail: &str, kind: Kind) -> Suggestion {
    Suggestion {
        label: name.to_owned(),
        text: name.to_owned(),
        cursor: None,
        detail: detail.to_owned(),
        kind,
    }
}

/// Entre las comillas que ya se hayan abierto.
fn quoted(name: &str, detail: &str, kind: Kind, context: &Context) -> Suggestion {
    let text = write::text(name);
    let text = match context.quote {
        Some(quote) if quote != '"' && !text.contains(quote) && !text.contains('\\') => {
            format!("{quote}{name}{quote}")
        }
        _ => text,
    };
    Suggestion {
        text,
        ..suggestion(name, detail, kind)
    }
}

fn written(name: &str, detail: &str, kind: Kind, context: &Context) -> Suggestion {
    match context.quote {
        Some(_) => quoted(name, detail, kind, context),
        None => suggestion(name, detail, kind),
    }
}

/// Un campo o un operador, con sus dos puntos.
fn key(name: &str, detail: &str, kind: Kind, context: &Context, after: &str) -> Suggestion {
    let mut found = written(name, detail, kind, context);
    if context.quote.is_none() {
        found.text = write::key(name);
    }
    if !after.trim_start().starts_with(':') {
        found.text.push_str(": ");
    }
    found
}

fn call(method: &Method, opened: bool) -> Suggestion {
    let first = method.arguments.split(", ").next().unwrap_or_default();
    // Lo que casi siempre se escribe a continuación.
    let inside = match first.trim_end_matches('?') {
        "filtro" | "documento" | "campos" => "{}",
        "etapas" | "documentos" if method.name != "batchSize" => "[]",
        _ => "",
    };
    let inside = match (method.name, inside) {
        ("limit" | "skip", _) => "",
        (_, inside) => inside,
    };
    let mut found = suggestion(
        method.name,
        &format!("({})", method.arguments),
        Kind::Function,
    );
    if !opened {
        found.text.push_str(&format!("({inside})"));
        let closing = 1 + inside.len() / 2;
        found.cursor = (!method.arguments.is_empty()).then(|| found.text.len() - closing);
    }
    found
}

fn values() -> Vec<Suggestion> {
    let words = ["false", "null", "true"];
    let words = words.iter().map(|name| suggestion(name, "", Kind::Word));
    let constructors = CONSTRUCTORS.iter().map(|(name, arguments)| Suggestion {
        text: format!("{name}()"),
        cursor: (!arguments.is_empty()).then_some(name.len() + 1),
        ..suggestion(name, &format!("({arguments})"), Kind::Function)
    });
    words.chain(constructors).collect()
}
