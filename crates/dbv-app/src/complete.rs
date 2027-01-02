//! Sugerencias al escribir, con los objetos que se conocen de la conexión.

use std::{collections::HashSet, time::Duration};

use dbv_core::{
    capabilities::{Language, Syntax},
    connector::{BoxFuture, KeyKind, ObjectKind},
};
use dbv_sql::{
    complete::{
        Context, ForeignKey, Place, Table, context, foreign_key, identifier, is_reserved, keywords,
        quoted,
    },
    functions::{functions, types},
};
use tokio::{runtime::Handle, sync::watch, time::timeout};

use crate::{connections::finished, explorer::Catalog, redis::type_name};

/// Las que caben en una lista que se pueda mirar. Escribir más la reduce.
const MAX_SUGGESTIONS: usize = 50;

/// Para saber qué tablas apuntan a otra hay que mirarlas todas.
const MAX_REFERRING: usize = 60;

/// Espera a esas tablas. Lo que llegue después sirve para la próxima vez.
const REFERRING_TIME: Duration = Duration::from_millis(700);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Word,
    Function,
    Type,
    Column,
    /// Una tabla, un esquema o un alias.
    Table,
    /// Varias palabras, como una tabla con su condición.
    Clause,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// Lo que se muestra.
    pub label: String,
    /// Lo que se escribe en su lugar.
    pub text: String,
    /// Dónde queda el cursor dentro de `text`. Si no se dice, al final.
    pub cursor: Option<usize>,
    /// Tipo de la columna, o qué clase de cosa es.
    pub detail: String,
    pub kind: Kind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Suggestions {
    /// Lo que sustituyen: la palabra del cursor, con sus comillas.
    pub start: usize,
    pub end: usize,
    /// Las mejores primero.
    pub items: Vec<Suggestion>,
}

#[derive(Clone)]
pub struct Completer {
    pub(crate) runtime: Handle,
    pub(crate) catalog: Catalog,
    pub(crate) syntax: Syntax,
    /// Donde están los objetos que se escriben sin decir de qué esquema son.
    pub(crate) namespace: Vec<String>,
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

    pub fn syntax(&self) -> &Syntax {
        &self.syntax
    }

    /// Cambia cuando se conoce algo más de la base de datos.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.catalog.changes()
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
        match self.syntax.language {
            Language::Sql => {}
            Language::MongoDb => return self.find_mongo(text, cursor).await,
            Language::Redis => return self.find_redis(text, cursor).await,
        }
        let Some(context) = context(text, cursor, &self.syntax) else {
            return Suggestions::default();
        };
        let mut found = match &context.place {
            Place::Start => self.words(&context, text),
            Place::Table => self.tables(&context).await,
            Place::Join => {
                let mut found = self.joins(&context).await;
                found.extend(self.tables(&context).await);
                found
            }
            Place::Member(path) => self.members(path, &context).await,
            Place::On => {
                let mut found = self.conditions(&context).await;
                found.extend(self.expressions(&context, text).await);
                found
            }
            Place::Type => {
                let suggest = |name: &&str| word(name, &context.prefix, "tipo", Kind::Type);
                types(&self.syntax).iter().map(suggest).collect()
            }
            Place::Expression => self.expressions(&context, text).await,
        };
        if context.quoted {
            found.retain(|found| matches!(found.kind, Kind::Column | Kind::Table));
            for suggestion in &mut found {
                suggestion.text = quoted(&suggestion.label, &self.syntax);
            }
        }
        Suggestions {
            start: context.start,
            end: context.end,
            items: best(found, &context.prefix, &text[context.start..context.end]),
        }
    }

    async fn tables(&self, context: &Context) -> Vec<Suggestion> {
        let named = context.named.iter();
        let mut found: Vec<_> = named
            .map(|name| self.name(name, "consulta", Kind::Table))
            .collect();
        found.extend(self.objects(&self.namespace).await);
        if !self.namespace.is_empty() {
            found.extend(self.objects(&[]).await);
        }
        found
    }

    /// Tablas relacionadas con las de la sentencia, con la condición ya escrita.
    async fn joins(&self, context: &Context) -> Vec<Suggestion> {
        let mut found = Vec::new();
        let short = context.tables.iter().any(|table| table.alias.is_some());
        for from in &context.tables {
            let Some((path, _)) = self.find(&from.path).await else {
                continue;
            };
            let mut related = Vec::new();
            for key in self.foreign_keys(&path).await {
                if let Some((table, _)) = self.find(&key.table).await {
                    related.push((table, key.referenced, key.columns));
                }
            }
            let _ = timeout(REFERRING_TIME, async {
                let parent = &path[..path.len() - 1];
                let others = self.catalog.objects(parent).await;
                if others.len() > MAX_REFERRING {
                    return;
                }
                for (name, _) in others {
                    let other = [parent, &[name]].concat();
                    for key in self.foreign_keys(&other).await {
                        let target = self.find(&key.table).await;
                        // La que apunta a sí misma ya está.
                        if other != path && target.is_some_and(|(target, _)| target == path) {
                            related.push((other.clone(), key.columns, key.referenced));
                        }
                    }
                }
            })
            .await;
            for (table, columns, others) in related {
                let Some(name) = table.last() else { continue };
                let written = match table.strip_prefix(self.namespace.as_slice()) {
                    Some(rest) => self.path(rest),
                    None => self.path(&table),
                };
                let taken = |name: &str| {
                    let mut names = context.tables.iter().map(Table::name);
                    names.any(|taken| taken.eq_ignore_ascii_case(name))
                };
                let (table, called) = if short || taken(name) {
                    let alias = alias(name, &self.syntax, taken);
                    (format!("{written} {alias}"), alias)
                } else {
                    (written, self.identifier(name))
                };
                let on = self.equal(&called, &columns, &self.identifier(from.name()), &others);
                found.push(clause(format!("{table} on {on}")));
            }
        }
        found
    }

    /// Cómo se relaciona la última tabla con las anteriores.
    async fn conditions(&self, context: &Context) -> Vec<Suggestion> {
        let mut found = Vec::new();
        let Some((last, before)) = context.tables.split_last() else {
            return found;
        };
        let Some((mine, _)) = self.find(&last.path).await else {
            return found;
        };
        let keys = self.foreign_keys(&mine).await;
        for other in before {
            let Some((theirs, _)) = self.find(&other.path).await else {
                continue;
            };
            let names = [last, other].map(|table| self.identifier(table.name()));
            for key in &keys {
                let target = self.find(&key.table).await;
                if target.is_some_and(|(target, _)| target == theirs) {
                    let on = self.equal(&names[0], &key.columns, &names[1], &key.referenced);
                    found.push(clause(on));
                }
            }
            for key in self.foreign_keys(&theirs).await {
                let target = self.find(&key.table).await;
                if target.is_some_and(|(target, _)| target == mine) {
                    let on = self.equal(&names[0], &key.referenced, &names[1], &key.columns);
                    found.push(clause(on));
                }
            }
        }
        found
    }

    fn equal(&self, a: &str, ours: &[String], b: &str, theirs: &[String]) -> String {
        let pairs = ours.iter().zip(theirs).map(|(x, y)| {
            let (x, y) = (self.identifier(x), self.identifier(y));
            format!("{a}.{x} = {b}.{y}")
        });
        pairs.collect::<Vec<_>>().join(" and ")
    }

    async fn foreign_keys(&self, path: &[String]) -> Vec<ForeignKey> {
        let keys = self.catalog.keys(path).await.into_iter();
        keys.filter(|(kind, _)| *kind == KeyKind::Foreign)
            .filter_map(|(_, definition)| foreign_key(&definition, &self.syntax))
            .collect()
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

    async fn expressions(&self, context: &Context, text: &str) -> Vec<Suggestion> {
        let mut tables = Vec::new();
        for table in &context.tables {
            tables.push((table, self.columns(table).await));
        }
        let mut found = Vec::new();
        for (index, (table, columns)) in tables.iter().enumerate() {
            for column in columns {
                let has = |(_, columns): &(&Table, Vec<Suggestion>)| {
                    columns.iter().any(|other| other.label == column.label)
                };
                let others = tables.iter().enumerate();
                let repeated = others
                    .into_iter()
                    .any(|(i, table)| i != index && has(table));
                let mut column = column.clone();
                if repeated && !context.quoted {
                    // Sola sería ambigua.
                    let owner = self.identifier(table.name());
                    column.label = format!("{}.{}", table.name(), column.label);
                    column.text = format!("{owner}.{}", column.text);
                }
                found.push(column);
            }
        }
        let names = context.tables.iter().map(Table::name);
        found.extend(names.map(|name| self.name(name, "tabla", Kind::Table)));
        found.extend(self.words(context, text));
        found
    }

    async fn columns(&self, table: &Table) -> Vec<Suggestion> {
        match self.find(&table.path).await {
            Some((path, kind)) if !kind.is_container() => self.fields(&path).await,
            _ => Vec::new(),
        }
    }

    /// Localiza un objeto escrito entero o sin su esquema, sin distinguir mayúsculas.
    pub(crate) async fn find(&self, written: &[String]) -> Option<(Vec<String>, ObjectKind)> {
        if self.syntax.language == Language::Redis {
            return self.find_key(&written.concat()).await;
        }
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
                ObjectKind::Key(kind) => type_name(*kind),
            };
            self.name(name, detail, Kind::Table)
        };
        objects.iter().map(suggest).collect()
    }

    async fn fields(&self, path: &[String]) -> Vec<Suggestion> {
        let fields = self.catalog.fields(path).await;
        fields
            .iter()
            .map(|(name, kind)| self.name(name, kind, Kind::Column))
            .collect()
    }

    fn name(&self, name: &str, detail: &str, kind: Kind) -> Suggestion {
        Suggestion {
            label: name.to_owned(),
            text: self.identifier(name),
            cursor: None,
            detail: detail.to_owned(),
            kind,
        }
    }

    pub(crate) fn identifier(&self, name: &str) -> String {
        identifier(name, &self.syntax)
    }

    fn path(&self, path: &[String]) -> String {
        let names: Vec<_> = path.iter().map(|name| self.identifier(name)).collect();
        names.join(".")
    }

    /// Palabras clave y funciones, en mayúsculas si se está escribiendo así.
    fn words(&self, context: &Context, text: &str) -> Vec<Suggestion> {
        let prefix = &context.prefix;
        let mut found: Vec<_> = keywords(&self.syntax)
            .map(|name| word(name, prefix, "", Kind::Word))
            .collect();
        if context.place == Place::Start {
            return found;
        }
        let opened = text[context.end..].starts_with('(');
        found.extend(functions(&self.syntax).map(|function| {
            let detail = match function.arguments {
                Some(arguments) => format!("({arguments})"),
                None => "función".into(),
            };
            let mut found = word(function.name, prefix, &detail, Kind::Function);
            if let Some(arguments) = function.arguments.filter(|_| !opened) {
                found.text.push_str("()");
                // Sin argumentos no hay nada que escribir entre los paréntesis.
                found.cursor = (!arguments.is_empty()).then(|| found.text.len() - 1);
            }
            found
        }));
        found
    }
}

fn word(name: &str, prefix: &str, detail: &str, kind: Kind) -> Suggestion {
    let upper = prefix.contains(char::is_uppercase) && !prefix.contains(char::is_lowercase);
    let name = match upper {
        true => name.to_uppercase(),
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

fn clause(text: String) -> Suggestion {
    Suggestion {
        label: text.clone(),
        text,
        cursor: None,
        detail: "clave ajena".into(),
        kind: Kind::Clause,
    }
}

/// Iniciales de una tabla que no use ya otra.
fn alias(table: &str, syntax: &Syntax, taken: impl Fn(&str) -> bool) -> String {
    let mut last = '_';
    let mut initials = String::new();
    for c in table.chars() {
        let starts = !last.is_alphanumeric() || (c.is_uppercase() && last.is_lowercase());
        if starts && c.is_ascii_alphabetic() {
            initials.push(c.to_ascii_lowercase());
        }
        last = c;
    }
    if initials.is_empty() {
        initials.push('t');
    }
    let free = |alias: &String| !taken(alias) && !is_reserved(alias, syntax);
    let numbered = (2..).map(|n| format!("{initials}{n}"));
    let mut names = std::iter::once(initials.clone()).chain(numbered);
    names.find(free).unwrap_or(initials)
}

/// Ordena por lo bien que encaja lo escrito. Si la palabra ya está completa no se sugiere
/// nada: Intro debe servir para cambiar de línea.
pub(crate) fn best(found: Vec<Suggestion>, prefix: &str, written: &str) -> Vec<Suggestion> {
    let prefix = prefix.to_lowercase();
    let mut ranked: Vec<(u8, Suggestion)> = Vec::new();
    let mut seen = HashSet::new();
    for suggestion in found {
        let whole = match suggestion.kind {
            Kind::Function => suggestion.label.eq_ignore_ascii_case(written),
            _ => suggestion.text.eq_ignore_ascii_case(written),
        };
        if whole {
            return Vec::new();
        }
        let Some(rank) = rank(&suggestion, &prefix) else {
            continue;
        };
        if seen.insert(suggestion.text.clone()) {
            ranked.push((rank, suggestion));
        }
    }
    ranked.sort_by_key(|(rank, _)| *rank);
    if ranked.first().is_some_and(|(rank, _)| *rank < LOOSE) {
        ranked.retain(|(rank, _)| *rank < LOOSE);
    }
    ranked.truncate(MAX_SUGGESTIONS);
    ranked.into_iter().map(|(_, found)| found).collect()
}

/// Solo coinciden letras sueltas. Sirve si no hay nada mejor.
const LOOSE: u8 = 3;

/// Cuanto menor, mejor encaja. `None` si no encaja.
fn rank(suggestion: &Suggestion, prefix: &str) -> Option<u8> {
    let label = suggestion.label.to_lowercase();
    // `c.nombre` se busca como `nombre`.
    let name = match suggestion.kind {
        Kind::Column => label.rsplit('.').next().unwrap_or(&label),
        Kind::Clause => label.trim_start_matches(['"', '`', '[']),
        _ => &label,
    };
    if name.starts_with(prefix) || label.starts_with(prefix) {
        return Some(0);
    }
    let at = name.find(prefix);
    if at.is_some_and(|at| !name[..at].ends_with(char::is_alphanumeric)) {
        return Some(1);
    }
    if at.is_some() {
        return Some(2);
    }
    // Las letras en orden, como `cid` en `cliente_id`. Entre las palabras clave estorba.
    let named = matches!(suggestion.kind, Kind::Column | Kind::Table);
    let mut rest = name.chars();
    let mut letters = prefix.chars();
    let same = letters.next() == rest.next();
    (named && same && letters.all(|letter| rest.any(|c| c == letter))).then_some(LOOSE)
}
