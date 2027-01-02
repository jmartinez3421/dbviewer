//! Qué es lo que hay en un punto del texto, y qué columnas hay detrás de un `*`.

use std::{collections::HashSet, ops::Range};

use dbv_core::{capabilities::Language, connector::BoxFuture};
use dbv_sql::{
    functions::function,
    roles::{Name, Role, Statement, TableUse, read, segments},
};

use crate::{
    check::{Source, called},
    complete::Completer,
    connections::finished,
};

/// Las columnas que caben en un cuadro de ayuda.
const MAX_COLUMNS: usize = 30;

/// Lo que se sabe de un nombre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Description {
    pub range: Range<usize>,
    /// Cómo se llama y qué es.
    pub title: String,
    /// Columnas con su tipo, si es una tabla.
    pub columns: Vec<(String, String)>,
    /// Cuántas columnas más tiene.
    pub more: usize,
}

/// Cambio de una parte del texto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub range: Range<usize>,
    pub text: String,
}

impl Completer {
    /// Qué es lo que hay en `at`. Puede tardar, como las sugerencias.
    pub fn describe(&self, text: String, at: usize) -> BoxFuture<'static, Option<Description>> {
        let this = self.clone();
        let task = self
            .runtime
            .spawn(async move { this.description(&text, at).await });
        Box::pin(finished(task))
    }

    /// Las columnas por las que se puede cambiar el `*` que hay en `at`.
    pub fn expand(&self, text: String, at: usize) -> BoxFuture<'static, Option<Change>> {
        let this = self.clone();
        let task = self
            .runtime
            .spawn(async move { this.expansion(&text, at).await });
        Box::pin(finished(task))
    }

    fn statement(&self, text: &str, at: usize) -> Option<Statement> {
        let segments = segments(text, &self.syntax);
        let range = segments.into_iter().find(|range| at <= range.end)?;
        Some(read(text, range, &self.syntax))
    }

    async fn description(&self, text: &str, at: usize) -> Option<Description> {
        let statement = self.statement(text, at)?;
        let covers = |range: &Range<usize>| range.contains(&at);
        let (range, role) = statement.roles.iter().find(|(range, _)| covers(range))?;
        if *role == Role::Function {
            let found = function(&text[range.clone()], &self.syntax)?;
            let title = match found.arguments {
                Some(arguments) if self.syntax.language == Language::Redis => {
                    format!("{} {arguments}", found.name)
                }
                Some(arguments) => format!("{}({arguments})", found.name),
                None => found.name.to_owned(),
            };
            return Some(Description {
                range: range.clone(),
                title,
                columns: Vec::new(),
                more: 0,
            });
        }
        let names = |table: &TableUse| {
            let last = table.path.last().into_iter().chain(&table.alias);
            last.cloned().collect::<Vec<_>>()
        };
        let here = |name: &Name| covers(&name.range);
        let mut tables = statement.tables.iter();
        if let Some(table) = tables.find(|table| names(table).iter().any(here)) {
            return self.table(table, range.clone()).await;
        }
        let path = statement
            .columns
            .iter()
            .find(|path| path.iter().any(here))?;
        let (column, owner) = match path.as_slice() {
            [column] => (column, None),
            [.., owner, column] => (column, Some(owner)),
            [] => return None,
        };
        let same = |table: &&TableUse| {
            owner.is_none_or(|owner| called(table).eq_ignore_ascii_case(&owner.text))
        };
        for table in statement.tables.iter().filter(same) {
            if !here(column) {
                return self.table(table, range.clone()).await;
            }
            let Some((path, _)) = self.find(&written(table)).await else {
                continue;
            };
            let fields = self.catalog.fields(&path).await;
            let mut fields = fields.into_iter();
            if let Some((name, kind)) =
                fields.find(|(name, _)| name.eq_ignore_ascii_case(&column.text))
            {
                return Some(Description {
                    range: column.range.clone(),
                    title: format!("{}.{name}: {kind}", path.last()?),
                    columns: Vec::new(),
                    more: 0,
                });
            }
        }
        None
    }

    async fn table(&self, table: &TableUse, range: Range<usize>) -> Option<Description> {
        let (path, _) = self.find(&written(table)).await?;
        let mut columns = self.catalog.fields(&path).await;
        let more = columns.len().saturating_sub(MAX_COLUMNS);
        columns.truncate(MAX_COLUMNS);
        Some(Description {
            range,
            title: match self.syntax.language {
                Language::Redis => path.concat(),
                _ => path.join("."),
            },
            columns,
            more,
        })
    }

    async fn expansion(&self, text: &str, at: usize) -> Option<Change> {
        let statement = self.statement(text, at)?;
        if statement.opaque || !statement.data {
            return None;
        }
        let mut roles = statement.roles.iter();
        let roles: Vec<_> = roles
            .by_ref()
            .filter(|(_, role)| *role != Role::Comment)
            .map(|(range, _)| range.clone())
            .collect();
        let word = |index: usize| roles.get(index).map_or("", |range| &text[range.clone()]);
        let star = roles.iter().position(|range| {
            range.start <= at && at <= range.end && &text[range.clone()] == "*"
        })?;
        let is = |index: usize, words: &[&str]| {
            words.iter().any(|w| w.eq_ignore_ascii_case(word(index)))
        };
        // Detrás de cualquier otra cosa es una multiplicación, o un `count(*)`.
        let owned = star > 1 && word(star - 1) == ".";
        let first = if owned { star - 2 } else { star };
        let listed = first > 0 && is(first - 1, &["select", "distinct", "all", ","]);
        if !listed || !is(star + 1, &[",", "from"]) {
            return None;
        }
        let owner = owned.then(|| word(first).trim_matches(['"', '`', '[', ']']));
        let several = statement.tables.len() > 1;
        let mut names = Vec::new();
        for table in &statement.tables {
            let name = called(table);
            if owner.is_some_and(|owner| !owner.eq_ignore_ascii_case(name)) {
                continue;
            }
            let (source, _) = self.source(table, &statement, &HashSet::new()).await;
            let Source::Known(_, columns) = source else {
                return None;
            };
            names.extend(columns.iter().map(|column| {
                let column = self.identifier(column);
                match several || owned {
                    true => format!("{}.{column}", self.identifier(name)),
                    false => column,
                }
            }));
        }
        (!names.is_empty()).then(|| Change {
            range: roles[first].start..roles[star].end,
            text: names.join(", "),
        })
    }
}

fn written(table: &TableUse) -> Vec<String> {
    table.path.iter().map(|name| name.text.clone()).collect()
}
