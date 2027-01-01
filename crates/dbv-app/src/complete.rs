//! Sugerencias al escribir, con los objetos que se conocen de la conexión.

use std::collections::HashSet;

use dbv_core::{
    capabilities::Syntax,
    connector::{BoxFuture, ObjectKind},
};
use dbv_sql::complete::{Context, FUNCTIONS, KEYWORDS, Place, Table, context, identifier};
use tokio::runtime::Handle;

use crate::{connections::finished, explorer::Catalog};

/// Las que caben en una lista que se pueda mirar. Escribir más la reduce.
const MAX_SUGGESTIONS: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// Lo que se muestra.
    pub label: String,
    /// Lo que se escribe en su lugar.
    pub text: String,
    /// Tipo de la columna, o qué clase de cosa es.
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Suggestions {
    /// Principio de la palabra que sustituyen. Acaba en el cursor.
    pub start: usize,
    /// Las mejores primero.
    pub items: Vec<Suggestion>,
}

#[derive(Clone)]
pub struct Completer {
    runtime: Handle,
    catalog: Catalog,
    syntax: Syntax,
    /// Donde están los objetos que se escriben sin decir de qué esquema son.
    namespace: Vec<String>,
}

impl Completer {
    pub(crate) fn new(
        runtime: Handle,
        catalog: Catalog,
        syntax: Syntax,
        namespace: Vec<String>,
    ) -> Self {
        Self {
            runtime,
            catalog,
            syntax,
            namespace,
        }
    }

    /// Lee de la base de datos lo que falte por conocer, así que puede tardar.
    /// Se puede atender desde cualquier ejecutor.
    pub fn suggest(&self, text: String, cursor: usize) -> BoxFuture<'static, Suggestions> {
        let this = self.clone();
        let task = self
            .runtime
            .spawn(async move { this.find_all(&text, cursor).await });
        Box::pin(finished(task))
    }

    async fn find_all(&self, text: &str, cursor: usize) -> Suggestions {
        let Some(context) = context(text, cursor, &self.syntax) else {
            return Suggestions::default();
        };
        let found = match &context.place {
            Place::Start => words(&context.prefix),
            Place::Table => self.tables(&context).await,
            Place::Member(path) => self.members(path, &context).await,
            Place::Expression => self.expressions(&context).await,
        };
        Suggestions {
            start: context.start,
            items: best(found, &context.prefix),
        }
    }

    async fn tables(&self, context: &Context) -> Vec<Suggestion> {
        let named = context.named.iter();
        let mut found: Vec<_> = named.map(|name| self.name(name, "consulta")).collect();
        found.extend(self.objects(&self.namespace).await);
        if !self.namespace.is_empty() {
            found.extend(self.objects(&[]).await);
        }
        found
    }

    async fn members(&self, path: &[String], context: &Context) -> Vec<Suggestion> {
        if let [name] = path {
            let same = |table: &&Table| table.name().eq_ignore_ascii_case(name);
            if let Some(table) = context.tables.iter().find(same) {
                return self.columns(table).await;
            }
        }
        let Some((path, kind)) = self.find(path).await else {
            return Vec::new();
        };
        match kind.is_container() {
            true => self.objects(&path).await,
            false => self.fields(&path).await,
        }
    }

    async fn expressions(&self, context: &Context) -> Vec<Suggestion> {
        let mut found = Vec::new();
        for table in &context.tables {
            found.extend(self.columns(table).await);
        }
        let names = context.tables.iter().map(Table::name);
        found.extend(names.map(|name| self.name(name, "tabla")));
        found.extend(words(&context.prefix));
        found
    }

    async fn columns(&self, table: &Table) -> Vec<Suggestion> {
        match self.find(&table.path).await {
            Some((path, kind)) if !kind.is_container() => self.fields(&path).await,
            _ => Vec::new(),
        }
    }

    /// Localiza un objeto escrito entero o sin su esquema, sin distinguir mayúsculas.
    async fn find(&self, written: &[String]) -> Option<(Vec<String>, ObjectKind)> {
        let inside = [self.namespace.as_slice(), written].concat();
        for path in [inside.as_slice(), written] {
            let mut found: Option<(Vec<String>, ObjectKind)> = None;
            for name in path {
                let parent = found.take().map_or_else(Vec::new, |(path, _)| path);
                let objects = self.catalog.objects(&parent).await;
                let exact = objects.iter().find(|(object, _)| object == name);
                let similar = || objects.iter().find(|(o, _)| o.eq_ignore_ascii_case(name));
                let Some((object, kind)) = exact.or_else(similar) else {
                    break;
                };
                found = Some(([parent, vec![object.clone()]].concat(), *kind));
            }
            if found
                .as_ref()
                .is_some_and(|(found, _)| found.len() == path.len())
            {
                return found;
            }
        }
        None
    }

    async fn objects(&self, path: &[String]) -> Vec<Suggestion> {
        let objects = self.catalog.objects(path).await;
        let suggest = |(name, kind): &(String, ObjectKind)| {
            let detail = match kind {
                ObjectKind::Catalog => "base de datos",
                ObjectKind::Schema => "esquema",
                ObjectKind::Table => "tabla",
                ObjectKind::View => "vista",
                ObjectKind::Collection => "colección",
            };
            self.name(name, detail)
        };
        objects.iter().map(suggest).collect()
    }

    async fn fields(&self, path: &[String]) -> Vec<Suggestion> {
        let fields = self.catalog.fields(path).await;
        fields
            .iter()
            .map(|(name, kind)| self.name(name, kind))
            .collect()
    }

    fn name(&self, name: &str, detail: &str) -> Suggestion {
        Suggestion {
            label: name.to_owned(),
            text: identifier(name, &self.syntax),
            detail: detail.to_owned(),
        }
    }
}

/// Palabras clave y funciones, en mayúsculas si se está escribiendo así.
fn words(prefix: &str) -> Vec<Suggestion> {
    let upper = prefix.contains(char::is_uppercase) && !prefix.contains(char::is_lowercase);
    let suggest = |word: &&str, detail: &str| {
        let word = match upper {
            true => word.to_uppercase(),
            false => (*word).to_owned(),
        };
        Suggestion {
            label: word.clone(),
            text: word,
            detail: detail.to_owned(),
        }
    };
    let keywords = KEYWORDS.iter().map(|word| suggest(word, ""));
    keywords
        .chain(FUNCTIONS.iter().map(|word| suggest(word, "función")))
        .collect()
}

/// Las que empiezan como lo escrito van antes que las que solo lo contienen. Si la
/// palabra ya está completa no se sugiere nada: Intro debe servir para cambiar de línea.
fn best(found: Vec<Suggestion>, prefix: &str) -> Vec<Suggestion> {
    let prefix = prefix.to_lowercase();
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    let mut seen = HashSet::new();
    for suggestion in found {
        let label = suggestion.label.to_lowercase();
        if label == prefix {
            return Vec::new();
        }
        let place = match label.starts_with(&prefix) {
            true => &mut first,
            false if label.contains(&prefix) => &mut rest,
            false => continue,
        };
        if seen.insert(suggestion.text.clone()) {
            place.push(suggestion);
        }
    }
    first.append(&mut rest);
    first.truncate(MAX_SUGGESTIONS);
    first
}
