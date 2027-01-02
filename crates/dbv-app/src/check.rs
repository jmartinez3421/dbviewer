//! Errores del texto que se pueden señalar antes de ejecutarlo.

use std::collections::HashSet;

use dbv_core::{capabilities::Language, connector::BoxFuture};
use dbv_mql::write;
use dbv_sql::{
    check::{Problem, Severity, problem, similar},
    complete::identifier,
    roles::{Name, Statement, TableUse, read, segments},
};
use tokio::task::yield_now;

use crate::{complete::Completer, connections::finished};

/// Columnas que PostgreSQL da a todas las tablas.
const SYSTEM: &[&str] = &["cmax", "cmin", "ctid", "oid", "tableoid", "xmax", "xmin"];

/// Filas que existen dentro de un disparador o de un `on conflict`.
const ROWS: &[&str] = &["excluded", "new", "old"];

/// Más errores a la vez no ayudan.
const MAX_PROBLEMS: usize = 200;

/// Una tabla de la sentencia, buscada en la base de datos.
pub(crate) enum Source {
    /// Su nombre real y sus columnas.
    Known(String, Vec<String>),
    /// No se sabe cuáles tiene.
    Unknown,
}

enum Match {
    Exact(String),
    /// Existe, pero así escrito el motor no lo encuentra.
    Case(String),
    /// Nada se llama así. Puede que algo se parezca.
    None(Option<String>),
}

fn has_column(sources: &[(&TableUse, Source)], name: &str) -> bool {
    sources.iter().any(|(_, source)| match source {
        Source::Known(_, columns) => columns.iter().any(|column| column.to_lowercase() == name),
        Source::Unknown => false,
    })
}

impl Completer {
    /// Errores del texto, en orden. Lee de la base de datos lo que falte por conocer, así
    /// que puede tardar. Lo que aún se está escribiendo en `cursor` no se señala.
    pub fn check(&self, text: String, cursor: Option<usize>) -> BoxFuture<'static, Vec<Problem>> {
        let this = self.clone();
        let task = self
            .runtime
            .spawn(async move { this.problems(&text, cursor).await });
        Box::pin(finished(task))
    }

    async fn problems(&self, text: &str, cursor: Option<usize>) -> Vec<Problem> {
        let sql = self.syntax.language == Language::Sql;
        let syntax = &self.syntax;
        if sql && !(syntax.dollar_quotes || syntax.backticks || syntax.brackets) {
            return Vec::new();
        }
        let segments = segments(text, &self.syntax);
        let mut statements = Vec::new();
        let mut found = Vec::new();
        for range in segments {
            // Lo que lleva `/*! … */` o `delimiter` se sale de lo normal.
            let statement = read(text, range.clone(), &self.syntax);
            let end = statement
                .roles
                .last()
                .map_or(range.end, |(range, _)| range.end);
            let wrong = problem(text, range, &self.syntax).filter(|problem| {
                // Al final de la sentencia casi siempre falta algo por escribir.
                let writing = |cursor: usize| {
                    cursor == problem.range.end || (cursor >= end && problem.range.end == end)
                };
                !cursor.is_some_and(|cursor| {
                    writing(cursor)
                        && text[end..]
                            .get(..cursor.saturating_sub(end))
                            .is_none_or(blank)
                })
            });
            match wrong {
                Some(problem) => found.push(problem),
                None => statements.push(statement),
            }
            yield_now().await;
        }
        // En Redis, una clave que no existe es lo normal: se crea al usarla.
        if self.syntax.language == Language::Redis {
            return found;
        }
        // Lo que crea el propio script quizá aún no exista.
        let created: HashSet<String> = statements
            .iter()
            .filter(|statement| !statement.data)
            .flat_map(|statement| &statement.tables)
            .filter_map(|table| Some(table.path.last()?.text.to_lowercase()))
            .collect();
        // Cambia dónde se buscan los nombres.
        let moves = |line: &str| {
            let line = line.trim_start().to_ascii_lowercase();
            line.starts_with("use ") || line.contains("search_path")
        };
        if text.lines().any(moves) {
            return found;
        }
        for statement in statements.iter().filter(|statement| statement.data) {
            let touched = |problem: &Problem| cursor == Some(problem.range.end);
            let names = self.names(statement, &created).await;
            // Puede que aún falten letras, pero las comillas ya se sabe que faltan.
            found.extend(names.into_iter().filter(|p| p.certain || !touched(p)));
            if found.len() > MAX_PROBLEMS {
                break;
            }
        }
        found.sort_by_key(|problem| (problem.range.start, problem.range.end));
        found.truncate(MAX_PROBLEMS);
        found
    }

    /// Tablas y columnas de una consulta que no existen o a las que les faltan comillas.
    async fn names(&self, statement: &Statement, created: &HashSet<String>) -> Vec<Problem> {
        let mut found = Vec::new();
        let mut sources = Vec::new();
        for table in &statement.tables {
            let (source, problem) = self.source(table, statement, created).await;
            found.extend(problem);
            sources.push((table, source));
        }
        let known = |source: &&(&TableUse, Source)| matches!(source.1, Source::Known(..));
        let whole = !statement.opaque && !sources.is_empty() && sources.iter().all(|s| known(&s));
        for path in &statement.columns {
            let (column, owner) = match path.as_slice() {
                [column] => (column, None),
                // Con el esquema delante no suele haber errores.
                [owner, column] => (column, Some(owner)),
                _ => continue,
            };
            let name = column.text.to_lowercase();
            let mut columns = Vec::new();
            if let Some(owner) = owner {
                let mine: Vec<_> = sources
                    .iter()
                    .filter(|(table, _)| called(table).eq_ignore_ascii_case(&owner.text))
                    .collect();
                if mine.is_empty() {
                    let lower = owner.text.to_lowercase();
                    // En SQL Server puede ser `columna.Propiedad`.
                    let defined = statement.defined.contains(&lower)
                        || (self.syntax.brackets && has_column(&sources, &lower));
                    if whole && !defined && !ROWS.contains(&lower.as_str()) {
                        let what =
                            format!("«{}» no es ninguna tabla de esta sentencia.", owner.text);
                        let problem = Problem::new(owner.range.clone(), Severity::Warning, what);
                        let others = sources.iter().map(|(table, _)| called(table));
                        found.push(match similar(&owner.text, others) {
                            Some(other) => {
                                let text = identifier(other, &self.syntax);
                                problem.or_else(other, text)
                            }
                            None => problem,
                        });
                    }
                    continue;
                }
                for (table, source) in &mine {
                    if let Source::Known(real, fields) = source {
                        columns.extend(fields.iter().cloned());
                        if table.alias.is_none()
                            && let Match::Case(_) = self.same(owner, &[real.as_str()])
                        {
                            found.push(self.needs_quotes(owner, real));
                        }
                    }
                }
                if !mine.iter().all(&known) {
                    continue;
                }
            } else if whole && !statement.defined.contains(&name) {
                for (_, source) in &sources {
                    if let Source::Known(_, fields) = source {
                        columns.extend(fields.iter().cloned());
                    }
                }
            } else {
                continue;
            }
            let system = self.syntax.dollar_quotes && SYSTEM.contains(&name.as_str());
            if column.text == "*" || system {
                continue;
            }
            let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
            match self.same(column, &columns) {
                Match::Exact(_) => {}
                Match::Case(real) => found.push(self.needs_quotes(column, &real)),
                Match::None(other) => {
                    let what = match owner {
                        Some(owner) => {
                            format!("«{}» no tiene la columna «{}».", owner.text, column.text)
                        }
                        None => format!("No se encuentra la columna «{}».", column.text),
                    };
                    let problem = Problem::new(column.range.clone(), Severity::Warning, what);
                    found.push(self.maybe(problem, other));
                }
            }
        }
        found
    }

    pub(crate) async fn source(
        &self,
        table: &TableUse,
        statement: &Statement,
        created: &HashSet<String>,
    ) -> (Source, Option<Problem>) {
        let unknown = (Source::Unknown, None);
        let (name, schema) = match table.path.as_slice() {
            [name] => (name, None),
            [schema, name] => (name, Some(schema)),
            _ => return unknown,
        };
        let lower = name.text.to_lowercase();
        let own = schema.is_none()
            && (statement.defined.contains(&lower)
                || lower == "dual"
                || (self.syntax.dollar_quotes && lower.starts_with("pg_"))
                || (self.syntax.brackets && lower.starts_with("sys")));
        if own || created.contains(&lower) {
            return unknown;
        }
        let parent = match schema {
            None if self.namespace.is_empty() => return unknown,
            None => self.namespace.clone(),
            Some(schema) => {
                let containers = self.catalog.objects(&[]).await;
                let names: Vec<&str> = containers.iter().map(|(name, _)| name.as_str()).collect();
                match self.same(schema, &names) {
                    Match::Exact(name) => vec![name],
                    Match::Case(real) => {
                        return (Source::Unknown, Some(self.needs_quotes(schema, &real)));
                    }
                    // Los del sistema no salen en el árbol.
                    Match::None(_) => return unknown,
                }
            }
        };
        // Lo de fuera dice qué es lo de dentro.
        self.catalog.objects(&[]).await;
        let objects = self.catalog.objects(&parent).await;
        if !self.catalog.is_complete(&parent) {
            return unknown;
        }
        let names: Vec<&str> = objects.iter().map(|(name, _)| name.as_str()).collect();
        let (real, problem) = match self.same(name, &names) {
            Match::Exact(real) => (real, None),
            Match::Case(real) => {
                let problem = self.needs_quotes(name, &real);
                (real, Some(problem))
            }
            Match::None(other) => {
                let place = parent.join(".");
                let what = match self.syntax.language {
                    Language::Sql => "la tabla",
                    Language::MongoDb => "la colección",
                    Language::Redis => "la clave",
                };
                let what = format!("No se encuentra {what} «{}» en «{place}».", name.text);
                let problem = Problem::new(name.range.clone(), Severity::Warning, what);
                return (Source::Unknown, Some(self.maybe(problem, other)));
            }
        };
        let path = [parent, vec![real.clone()]].concat();
        let fields = self.catalog.fields(&path).await;
        if !self.catalog.is_complete(&path) || fields.is_empty() {
            return (Source::Unknown, problem);
        }
        let fields = fields.into_iter().map(|(name, _)| name).collect();
        (Source::Known(real, fields), problem)
    }

    /// Busca un nombre como lo haría el motor.
    fn same(&self, name: &Name, others: &[&str]) -> Match {
        // PostgreSQL pasa a minúsculas lo que no va entre comillas. MySQL no distingue
        // las columnas y, según el sistema, tampoco las tablas. En SQL Server casi nunca
        // se distinguen.
        let ignores = self.syntax.backticks || self.syntax.brackets;
        let folds = !ignores && !name.quoted;
        let wanted = match folds {
            true => name.text.to_lowercase(),
            false => name.text.clone(),
        };
        if let Some(exact) = others.iter().find(|other| **other == wanted) {
            return Match::Exact((*exact).to_owned());
        }
        let wanted = wanted.to_lowercase();
        let mut similar_case: Vec<_> = others
            .iter()
            .filter(|other| other.to_lowercase() == wanted)
            .collect();
        similar_case.sort_unstable();
        similar_case.dedup();
        match similar_case.as_slice() {
            [] => Match::None(similar(&name.text, others.iter().copied()).map(str::to_owned)),
            [real, ..] if ignores => Match::Exact((**real).to_owned()),
            [real] => Match::Case((**real).to_owned()),
            // Habría que elegir.
            [..] => Match::None(None),
        }
    }

    fn needs_quotes(&self, name: &Name, real: &str) -> Problem {
        let fix = identifier(real, &self.syntax);
        let what = match name.quoted {
            true => format!("Se escribe {fix}, con esas mayúsculas."),
            false => format!("Hay que escribirlo entre comillas: {fix}."),
        };
        Problem {
            fix: Some(fix),
            certain: true,
            ..Problem::new(name.range.clone(), Severity::Error, what)
        }
    }

    fn maybe(&self, problem: Problem, other: Option<String>) -> Problem {
        match other {
            Some(other) => {
                let text = identifier(&other, &self.syntax);
                let mongo = self.syntax.language == Language::MongoDb;
                let awkward = mongo && write::collection(&other) != format!(".{other}");
                let mut problem = problem.or_else(&other, text);
                if awkward {
                    // Habría que escribirlo de otra forma.
                    problem.fix = None;
                }
                problem
            }
            None => problem,
        }
    }
}

fn blank(text: &str) -> bool {
    text.trim().is_empty()
}

/// Cómo se llama una tabla en el resto de la sentencia.
pub(crate) fn called(table: &TableUse) -> &str {
    let name = table.alias.as_ref().or(table.path.last());
    name.map_or("", |name| &name.text)
}
