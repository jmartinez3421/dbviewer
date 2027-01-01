//! Lo que hay que pedir al servidor para cumplir una orden.

use crate::{
    Problem,
    methods::{Owner, method, methods},
    parse::{Call, Order, Statement, parse},
    value::{Document, Key, Node, Value, field, get},
};

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// `None` es la que esté en uso.
    pub database: Option<String>,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Cambia la base de datos en uso. No pide nada al servidor.
    Use(String),
    /// Devuelve documentos poco a poco.
    Cursor(Document),
    /// Devuelve una sola respuesta.
    Command(Document, Show),
    /// El servidor quiere los dos nombres con su base de datos.
    Rename {
        from: String,
        to: String,
        replace: bool,
    },
}

/// Qué interesa de una respuesta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    Whole,
    /// Un solo valor.
    Field(&'static str),
    /// Una lista de documentos o de valores, uno por fila.
    List(&'static str),
    /// El recuento que hizo `$count`, o cero si no hubo nada que contar.
    Count,
    /// Cuántos documentos cambiaron.
    Affected,
    /// Nada: basta con que haya ido bien.
    Nothing,
    /// La respuesta entera, como texto para leer.
    Plan,
}

type Result<T> = std::result::Result<T, Problem>;

/// Lee una orden y decide qué pedir.
pub fn plan(text: &str) -> Result<Plan> {
    let Statement { explain, order } = parse(text)?;
    let (database, action) = match order {
        Order::Use(name) => (None, Action::Use(name.text)),
        Order::Show(what) => show(&what)?,
        Order::Calls {
            database,
            collection,
            calls,
        } => {
            let (first, rest) = calls.split_first().expect("siempre hay una llamada");
            let name = collection.map(|key| key.text);
            let (own, action) = match &name {
                Some(name) => (None, on_collection(name, first, rest)?),
                None => on_database(first, rest)?,
            };
            (own.or(database.map(|key| key.text)), action)
        }
    };
    let action = match explain {
        true => explained(action, "queryPlanner", Show::Plan)
            .ok_or_else(|| Problem::new(0..text.len(), "Esta orden no tiene un plan que ver."))?,
        false => action,
    };
    Ok(Plan { database, action })
}

fn show(what: &Key) -> Result<(Option<String>, Action)> {
    Ok(match what.text.as_str() {
        "dbs" | "databases" => {
            let command = vec![field("listDatabases", Value::Int(1))];
            let action = Action::Command(command, Show::List("databases"));
            (Some("admin".into()), action)
        }
        "collections" | "tables" => (None, Action::Cursor(list_collections(None, true))),
        _ => {
            let message = "Solo se puede mostrar «dbs» o «collections».";
            return Err(Problem::new(what.range.clone(), message));
        }
    })
}

fn list_collections(filter: Option<Node>, names: bool) -> Document {
    let mut command = vec![field("listCollections", Value::Int(1))];
    command.extend(filter.map(|filter| field("filter", filter)));
    if names {
        command.push(field("nameOnly", Value::Bool(true)));
        // Sin permiso sobre todas, devuelve las que se pueden ver.
        command.push(field("authorizedCollections", Value::Bool(true)));
    }
    command
}

/// El plan de una orden que lee o cambia documentos.
fn explained(action: Action, verbosity: &str, show: Show) -> Option<Action> {
    let mut command = match action {
        Action::Cursor(command) | Action::Command(command, _) => command,
        Action::Use(_) | Action::Rename { .. } => return None,
    };
    let (name, _) = command.first()?;
    let explains = [
        "aggregate",
        "count",
        "delete",
        "distinct",
        "find",
        "findAndModify",
        "update",
    ];
    if !explains.contains(&name.text.as_str()) {
        return None;
    }
    command.retain(|(key, _)| key.text != "writeConcern");
    let command = vec![
        field("explain", Value::Document(command)),
        field("verbosity", Value::text(verbosity)),
    ];
    Some(Action::Command(command, show))
}

/// Comprueba que la función existe y recibe lo que debe.
fn check(owner: Owner, call: &Call) -> Result<()> {
    let name = &call.name;
    let Some(known) = method(owner, &name.text) else {
        let message = match name.text.as_str() {
            "forEach" | "map" | "next" | "hasNext" | "watch" | "bulkWrite" | "mapReduce" => {
                format!("«{}()» no se admite aquí.", name.text)
            }
            other => {
                let same =
                    |method: &&crate::methods::Method| method.name.eq_ignore_ascii_case(other);
                match methods(owner).iter().find(same) {
                    Some(method) => format!("Se escribe «{}()».", method.name),
                    None => format!("No se conoce «{other}()»."),
                }
            }
        };
        return Err(Problem::new(name.range.clone(), message));
    };
    if let Some(extra) = call.arguments.get(known.at_most()) {
        let message = format!(
            "«{}({})» no recibe tantos datos.",
            known.name, known.arguments
        );
        return Err(Problem::new(extra.range.clone(), message));
    }
    if call.arguments.len() < known.at_least() {
        let message = format!("Faltan datos: «{}({})».", known.name, known.arguments);
        return Err(Problem::new(call.range.clone(), message));
    }
    Ok(())
}

fn no_more(rest: &[Call]) -> Result<()> {
    match rest.first() {
        None => Ok(()),
        Some(call) => {
            let message = format!("«{}()» no se puede usar aquí.", call.name.text);
            Err(Problem::new(call.range.clone(), message))
        }
    }
}

/// Argumentos de una llamada, con la forma que deben tener.
struct Arguments<'a>(&'a Call);

impl Arguments<'_> {
    fn get(&self, index: usize) -> Option<Node> {
        let node = self.0.arguments.get(index)?;
        // `find(null)` es como no poner nada.
        (node.value != Value::Null).then(|| node.clone())
    }

    fn wrong<T>(&self, index: usize, expected: &str) -> Result<T> {
        let node = self.0.arguments.get(index);
        let range = node.map_or(&self.0.range, |node| &node.range).clone();
        let message = match node {
            Some(node) => format!("Aquí va {expected}, no {}.", node.value.describe()),
            None => format!("Falta {expected}."),
        };
        Err(Problem::new(range, message))
    }

    fn document(&self, index: usize) -> Result<Option<Node>> {
        match self.get(index) {
            None => Ok(None),
            Some(node) if node.value.as_document().is_some() => Ok(Some(node)),
            Some(_) => self.wrong(index, "un documento"),
        }
    }

    /// Un documento que no se puede dejar en blanco: borrar o cambiar todo debe pedirse.
    fn needed(&self, index: usize) -> Result<Node> {
        match self.document(index)? {
            Some(node) => Ok(node),
            None => self.wrong(index, "un documento, aunque sea «{}»"),
        }
    }

    fn filter(&self, index: usize) -> Result<Node> {
        let filter = self.document(index)?;
        Ok(filter.unwrap_or_else(|| Value::Document(Vec::new()).into()))
    }

    fn list(&self, index: usize) -> Result<Node> {
        match self.get(index) {
            Some(node) if matches!(node.value, Value::List(_)) => Ok(node),
            _ => self.wrong(index, "una lista"),
        }
    }

    /// Las etapas de una agregación. Una sola se puede escribir sin la lista.
    fn stages(&self, index: usize) -> Result<Node> {
        let stages = match self.get(index) {
            Some(node) if node.value.as_document().is_some() => Node {
                range: node.range.clone(),
                value: Value::List(vec![node]),
            },
            _ => self.list(index)?,
        };
        let Value::List(items) = &stages.value else {
            unreachable!("es una lista");
        };
        for item in items {
            let stage = item.value.as_document().filter(|fields| {
                let name = |key: &Key| key.text.starts_with('$');
                fields.len() == 1 && fields.iter().all(|(key, _)| name(key))
            });
            if stage.is_none() {
                let message =
                    "Cada etapa es un documento con un solo campo, como «{ $match: {…} }».";
                return Err(Problem::new(item.range.clone(), message));
            }
        }
        Ok(stages)
    }

    fn text(&self, index: usize) -> Result<String> {
        match self.get(index).map(|node| node.value) {
            Some(Value::Text(text)) if !text.is_empty() => Ok(text),
            _ => self.wrong(index, "un nombre entre comillas"),
        }
    }

    /// Los cambios de un documento: operadores o las etapas de una agregación.
    fn changes(&self, index: usize) -> Result<Node> {
        let node = match self.get(index) {
            Some(node) if matches!(node.value, Value::List(_)) => return self.stages(index),
            Some(node) => node,
            None => return self.wrong(index, "un documento con los cambios"),
        };
        let Some(fields) = node.value.as_document() else {
            return self.wrong(index, "un documento con los cambios");
        };
        match fields.iter().find(|(key, _)| !key.text.starts_with('$')) {
            Some((key, _)) => {
                let message = "Los cambios van dentro de un operador, como «{ $set: {…} }». \
                               Para sustituir el documento entero usa replaceOne().";
                Err(Problem::new(key.range.clone(), message))
            }
            None if fields.is_empty() => {
                let message = "Falta qué cambiar, como «{ $set: {…} }».";
                Err(Problem::new(node.range.clone(), message))
            }
            None => Ok(node),
        }
    }

    fn replacement(&self, index: usize) -> Result<Node> {
        let node = self.needed(index)?;
        let fields = node.value.as_document().into_iter().flatten();
        match fields
            .into_iter()
            .find(|(key, _)| key.text.starts_with('$'))
        {
            Some((key, _)) => {
                let message = "Aquí va el documento entero. Para cambiar solo algunos campos usa \
                               updateOne().";
                Err(Problem::new(key.range.clone(), message))
            }
            None => Ok(node),
        }
    }

    /// Opciones del final. Las que no están en `known` son un error.
    fn options(&self, index: usize, known: &[&str]) -> Result<Document> {
        let Some(node) = self.document(index)? else {
            return Ok(Vec::new());
        };
        let Value::Document(fields) = node.value else {
            unreachable!("es un documento");
        };
        match fields
            .iter()
            .find(|(key, _)| !known.contains(&key.text.as_str()))
        {
            Some((key, _)) => {
                let message = format!("No se conoce la opción «{}».", key.text);
                Err(Problem::new(key.range.clone(), message))
            }
            None => Ok(fields),
        }
    }
}

const FIND: &[&str] = &[
    "allowDiskUse",
    "allowPartialResults",
    "batchSize",
    "collation",
    "comment",
    "hint",
    "let",
    "limit",
    "max",
    "maxTimeMS",
    "min",
    "projection",
    "readConcern",
    "returnKey",
    "showRecordId",
    "skip",
    "sort",
];

const AGGREGATE: &[&str] = &[
    "allowDiskUse",
    "batchSize",
    "bypassDocumentValidation",
    "collation",
    "comment",
    "hint",
    "let",
    "maxTimeMS",
    "readConcern",
    "writeConcern",
];

const COUNT: &[&str] = &["collation", "comment", "hint", "limit", "maxTimeMS", "skip"];

/// Sustituye un campo o lo añade al final.
fn set(command: &mut Document, name: &str, value: impl Into<Node>) {
    command.retain(|(key, _)| key.text != name);
    command.push(field(name, value));
}

/// Campos de `options` que van en la propia orden y no en lo que hace.
fn take(options: &mut Document, names: &[&str]) -> Document {
    let (taken, rest) = std::mem::take(options)
        .into_iter()
        .partition(|(key, _)| names.contains(&key.text.as_str()));
    *options = rest;
    taken
}

/// Una agregación. El tamaño de cada tanda va aparte.
fn aggregate(source: Value, stages: Node, mut options: Document) -> Document {
    let batch = take(&mut options, &["batchSize"]);
    let mut command = vec![
        field("aggregate", source),
        field("pipeline", stages),
        field("cursor", Value::Document(batch)),
    ];
    command.append(&mut options);
    command
}

fn count(name: &str, filter: Node, mut options: Document) -> Action {
    let mut stages = vec![Value::Document(vec![field("$match", filter)]).into()];
    // El orden importa: primero se salta y después se limita.
    for (option, stage) in [("skip", "$skip"), ("limit", "$limit")] {
        for (_, value) in take(&mut options, &[option]) {
            stages.push(Value::Document(vec![field(stage, value)]).into());
        }
    }
    let total = vec![field("$count", Value::text("n"))];
    stages.push(Value::Document(total).into());
    let command = aggregate(Value::text(name), Value::List(stages).into(), options);
    Action::Command(command, Show::Count)
}

/// Lo que se encadena a `find` y a `aggregate`.
fn on_cursor(mut command: Document, calls: &[Call]) -> Result<Action> {
    let finds = command[0].0.text == "find";
    for (index, call) in calls.iter().enumerate() {
        check(Owner::Cursor, call)?;
        let arguments = Arguments(call);
        let rest = &calls[index + 1..];
        let name = call.name.text.as_str();
        match name {
            "pretty" | "toArray" => {}
            "explain" => {
                no_more(rest)?;
                let detail = match arguments.get(0) {
                    Some(_) => arguments.text(0)?,
                    None => "queryPlanner".into(),
                };
                let explained = explained(Action::Cursor(command), &detail, Show::Whole);
                return Ok(explained.expect("find y aggregate tienen plan"));
            }
            "count" if finds => {
                no_more(rest)?;
                let filter = get(&command, "filter").cloned();
                let filter = filter.unwrap_or_else(|| Value::Document(Vec::new()).into());
                let Value::Text(collection) = &command[0].1.value else {
                    unreachable!("es el nombre de la colección");
                };
                let collection = collection.clone();
                // En la consola, contar no tiene en cuenta ni `skip` ni `limit`.
                let options = take(&mut command, &["collation", "comment", "hint", "maxTimeMS"]);
                return Ok(count(&collection, filter, options));
            }
            "batchSize" if !finds => {
                let size = vec![field("batchSize", number(&arguments)?)];
                let cursor = command.iter_mut().find(|(key, _)| key.text == "cursor");
                cursor.expect("toda agregación lo lleva").1 = Value::Document(size).into();
            }
            "limit" | "skip" | "batchSize" | "maxTimeMS" if finds || name == "maxTimeMS" => {
                let number = number(&arguments)?;
                set(&mut command, name, number);
            }
            "allowDiskUse" => {
                let allow = arguments.get(0);
                set(
                    &mut command,
                    name,
                    allow.unwrap_or(Value::Bool(true).into()),
                );
            }
            "hint" | "comment" => {
                if let Some(value) = arguments.get(0) {
                    set(&mut command, name, value);
                }
            }
            "collation" => {
                let rules = arguments.needed(0)?;
                set(&mut command, name, rules);
            }
            "sort" | "projection" | "min" | "max" if finds => {
                let fields = arguments.needed(0)?;
                set(&mut command, name, fields);
            }
            _ => {
                let message = format!("Aquí, «{name}» es una etapa de la agregación.");
                return Err(Problem::new(call.name.range.clone(), message));
            }
        }
    }
    Ok(Action::Cursor(command))
}

fn number(arguments: &Arguments<'_>) -> Result<Node> {
    match arguments.get(0) {
        Some(node) if matches!(node.value, Value::Int(0..) | Value::Long(0..)) => Ok(node),
        _ => arguments.wrong(0, "un entero positivo"),
    }
}

fn on_database(call: &Call, rest: &[Call]) -> Result<(Option<String>, Action)> {
    check(Owner::Database, call)?;
    let arguments = Arguments(call);
    let name = call.name.text.as_str();
    if name == "aggregate" {
        let options = arguments.options(1, AGGREGATE)?;
        let command = aggregate(Value::Int(1), arguments.stages(0)?, options);
        return Ok((None, on_cursor(command, rest)?));
    }
    no_more(rest)?;
    let simple = |name: &str| vec![field(name, Value::Int(1))];
    let action = match name {
        "runCommand" | "adminCommand" => {
            let command = match arguments.get(0).map(|node| node.value) {
                Some(Value::Text(name)) => simple(&name),
                Some(Value::Document(fields)) if !fields.is_empty() => fields,
                _ => return arguments.wrong(0, "un documento con la orden"),
            };
            let database = (name == "adminCommand").then(|| "admin".to_owned());
            let cursor = ["aggregate", "find", "listCollections", "listIndexes"];
            let action = match cursor.contains(&command[0].0.text.as_str()) {
                true => Action::Cursor(command),
                false => Action::Command(command, Show::Whole),
            };
            return Ok((database, action));
        }
        "createCollection" => {
            let mut command = vec![field("create", Value::Text(arguments.text(0)?))];
            command.extend(match arguments.document(1)?.map(|node| node.value) {
                Some(Value::Document(options)) => options,
                _ => Vec::new(),
            });
            Action::Command(command, Show::Nothing)
        }
        "createView" => {
            let mut command = vec![
                field("create", Value::Text(arguments.text(0)?)),
                field("viewOn", Value::Text(arguments.text(1)?)),
                field("pipeline", arguments.stages(2)?),
            ];
            command.extend(arguments.options(3, &["collation"])?);
            Action::Command(command, Show::Nothing)
        }
        "dropDatabase" => Action::Command(simple("dropDatabase"), Show::Nothing),
        "getCollectionInfos" => Action::Cursor(list_collections(arguments.document(0)?, false)),
        "getCollectionNames" => Action::Cursor(list_collections(None, true)),
        "stats" => Action::Command(simple("dbStats"), Show::Whole),
        "version" => Action::Command(simple("buildInfo"), Show::Field("version")),
        "hello" | "serverStatus" => Action::Command(simple(name), Show::Whole),
        _ => {
            // `getSiblingDB` y `getCollection` no llegan aquí si se escriben donde deben.
            let message = format!("«{name}()» no se puede usar aquí.");
            return Err(Problem::new(call.range.clone(), message));
        }
    };
    Ok((None, action))
}

fn on_collection(collection: &str, call: &Call, rest: &[Call]) -> Result<Action> {
    check(Owner::Collection, call)?;
    let arguments = Arguments(call);
    let target = || Value::text(collection);
    let name = call.name.text.as_str();
    match name {
        "find" => {
            let mut command = vec![
                field("find", target()),
                field("filter", arguments.filter(0)?),
            ];
            command.extend(projection(&arguments, FIND)?);
            return on_cursor(command, rest);
        }
        "aggregate" => {
            let options = arguments.options(1, AGGREGATE)?;
            return on_cursor(aggregate(target(), arguments.stages(0)?, options), rest);
        }
        _ => no_more(rest)?,
    }
    let affected = |command| Action::Command(command, Show::Affected);
    Ok(match name {
        "findOne" => {
            let mut command = vec![
                field("find", target()),
                field("filter", arguments.filter(0)?),
            ];
            command.extend(projection(&arguments, FIND)?);
            set(&mut command, "limit", Value::Int(1));
            set(&mut command, "singleBatch", Value::Bool(true));
            Action::Cursor(command)
        }
        "countDocuments" | "count" => {
            let options = match name {
                "count" => Vec::new(),
                _ => arguments.options(1, COUNT)?,
            };
            count(collection, arguments.filter(0)?, options)
        }
        "estimatedDocumentCount" => {
            Action::Command(vec![field("count", target())], Show::Field("n"))
        }
        "distinct" => {
            let command = vec![
                field("distinct", target()),
                field("key", Value::Text(arguments.text(0)?)),
                field("query", arguments.filter(1)?),
            ];
            Action::Command(command, Show::List("values"))
        }
        "insertOne" | "insertMany" => {
            let documents = match name {
                "insertOne" => Value::List(vec![arguments.needed(0)?]),
                _ => {
                    let list = arguments.list(0)?;
                    let Value::List(items) = &list.value else {
                        unreachable!("es una lista");
                    };
                    if items.is_empty() {
                        return arguments.wrong(0, "una lista con algún documento");
                    }
                    let mut items = items.iter();
                    if let Some(other) = items.find(|item| item.value.as_document().is_none()) {
                        let message = "Solo se pueden insertar documentos.";
                        return Err(Problem::new(other.range.clone(), message));
                    }
                    list.value
                }
            };
            let mut command = vec![field("insert", target()), field("documents", documents)];
            command.extend(arguments.options(1, &["comment", "ordered", "writeConcern"])?);
            affected(command)
        }
        "updateOne" | "updateMany" | "replaceOne" => {
            let changes = match name {
                "replaceOne" => arguments.replacement(1)?,
                _ => arguments.changes(1)?,
            };
            let known = [
                "arrayFilters",
                "collation",
                "comment",
                "hint",
                "sort",
                "upsert",
                "writeConcern",
            ];
            let mut options = arguments.options(2, &known)?;
            let general = take(&mut options, &["comment", "writeConcern"]);
            let mut update = vec![field("q", arguments.needed(0)?), field("u", changes)];
            update.append(&mut options);
            update.push(field("multi", Value::Bool(name == "updateMany")));
            let updates = Value::List(vec![Value::Document(update).into()]);
            let mut command = vec![field("update", target()), field("updates", updates)];
            command.extend(general);
            affected(command)
        }
        "deleteOne" | "deleteMany" => {
            let known = ["collation", "comment", "hint", "writeConcern"];
            let mut options = arguments.options(1, &known)?;
            let general = take(&mut options, &["comment", "writeConcern"]);
            let limit = i32::from(name == "deleteOne");
            let mut delete = vec![
                field("q", arguments.needed(0)?),
                field("limit", Value::Int(limit)),
            ];
            delete.append(&mut options);
            let deletes = Value::List(vec![Value::Document(delete).into()]);
            let mut command = vec![field("delete", target()), field("deletes", deletes)];
            command.extend(general);
            affected(command)
        }
        "findOneAndDelete" | "findOneAndReplace" | "findOneAndUpdate" => {
            find_and_modify(target(), name, &arguments)?
        }
        "createIndex" => {
            let options = match arguments.document(1)?.map(|node| node.value) {
                Some(Value::Document(options)) => options,
                _ => Vec::new(),
            };
            create_indexes(target(), vec![arguments.needed(0)?], &options)
        }
        "createIndexes" => {
            let Value::List(keys) = arguments.list(0)?.value else {
                unreachable!("es una lista");
            };
            if let Some(other) = keys.iter().find(|key| key.value.as_document().is_none()) {
                let message = "Cada índice es un documento, como «{ campo: 1 }».";
                return Err(Problem::new(other.range.clone(), message));
            }
            let options = match arguments.document(1)?.map(|node| node.value) {
                Some(Value::Document(options)) => options,
                _ => Vec::new(),
            };
            create_indexes(target(), keys, &options)
        }
        "dropIndex" | "dropIndexes" => {
            let index = arguments.get(0).unwrap_or(Value::text("*").into());
            if name == "dropIndex" && index.value == Value::text("*") {
                return arguments.wrong(0, "el nombre de un índice");
            }
            let command = vec![field("dropIndexes", target()), field("index", index)];
            Action::Command(command, Show::Nothing)
        }
        "drop" => Action::Command(vec![field("drop", target())], Show::Nothing),
        "getIndexes" => Action::Cursor(vec![field("listIndexes", target())]),
        "stats" => Action::Command(vec![field("collStats", target())], Show::Whole),
        "renameCollection" => Action::Rename {
            from: collection.to_owned(),
            to: arguments.text(0)?,
            replace: arguments.get(1).map(|node| node.value) == Some(Value::Bool(true)),
        },
        _ => {
            let message = format!("«{name}()» no se puede usar aquí.");
            return Err(Problem::new(call.range.clone(), message));
        }
    })
}

/// Lo que va detrás del filtro en `find`.
fn projection(arguments: &Arguments<'_>, known: &[&str]) -> Result<Document> {
    let mut options = arguments.options(2, known)?;
    if let Some(fields) = arguments.document(1)? {
        set(&mut options, "projection", fields);
    }
    Ok(options)
}

fn find_and_modify(target: Value, name: &str, arguments: &Arguments<'_>) -> Result<Action> {
    let (change, at) = match name {
        "findOneAndDelete" => (field("remove", Value::Bool(true)), 1),
        "findOneAndReplace" => (field("update", arguments.replacement(1)?), 2),
        _ => (field("update", arguments.changes(1)?), 2),
    };
    let known = [
        "arrayFilters",
        "collation",
        "comment",
        "hint",
        "maxTimeMS",
        "projection",
        "returnDocument",
        "returnNewDocument",
        "sort",
        "upsert",
        "writeConcern",
    ];
    let mut command = vec![
        field("findAndModify", target),
        field("query", arguments.needed(0)?),
        change,
    ];
    for (key, value) in arguments.options(at, &known)? {
        match (key.text.as_str(), &value.value) {
            ("projection", _) => command.push(field("fields", value)),
            ("returnNewDocument", _) => command.push(field("new", value)),
            ("returnDocument", Value::Text(which)) if which == "after" || which == "before" => {
                command.push(field("new", Value::Bool(which == "after")));
            }
            ("returnDocument", _) => {
                let message = "Puede ser \"before\" o \"after\".";
                return Err(Problem::new(value.range, message));
            }
            _ => command.push((key, value)),
        }
    }
    Ok(Action::Command(command, Show::Field("value")))
}

fn create_indexes(target: Value, keys: Vec<Node>, options: &Document) -> Action {
    let indexes = keys.into_iter().map(|key| {
        let name = index_name(&key);
        let mut index = vec![field("key", key)];
        if get(options, "name").is_none() {
            index.push(field("name", Value::Text(name)));
        }
        index.extend(options.iter().cloned());
        Value::Document(index).into()
    });
    let indexes = Value::List(indexes.collect());
    let command = vec![field("createIndexes", target), field("indexes", indexes)];
    Action::Command(command, Show::Nothing)
}

/// El nombre que les pone la consola: `nombre_1_edad_-1`.
fn index_name(key: &Node) -> String {
    let fields = key.value.as_document().into_iter().flatten();
    let parts = fields.map(|(key, node)| match &node.value {
        Value::Int(n) => format!("{}_{n}", key.text),
        Value::Long(n) => format!("{}_{n}", key.text),
        Value::Double(n) => format!("{}_{n}", key.text),
        Value::Text(text) => format!("{}_{text}", key.text),
        _ => format!("{}_", key.text),
    });
    parts.collect::<Vec<_>>().join("_")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Escribe un valor de forma compacta, para comparar.
    fn write(value: &Value) -> String {
        match value {
            Value::Document(fields) => {
                let fields = fields.iter();
                let fields: Vec<_> = fields
                    .map(|(key, node)| format!("{}:{}", key.text, write(&node.value)))
                    .collect();
                format!("{{{}}}", fields.join(","))
            }
            Value::List(items) => {
                let items: Vec<_> = items.iter().map(|node| write(&node.value)).collect();
                format!("[{}]", items.join(","))
            }
            Value::Text(text) => text.clone(),
            Value::Int(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            other => format!("{other:?}"),
        }
    }

    fn asked(text: &str) -> String {
        match plan(text)
            .unwrap_or_else(|problem| panic!("{text}: {problem:?}"))
            .action
        {
            Action::Cursor(command) => write(&Value::Document(command)),
            Action::Command(command, show) => {
                format!("{} {show:?}", write(&Value::Document(command)))
            }
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn reading_orders_become_commands() {
        for (text, expected) in [
            ("db.a.find()", "{find:a,filter:{}}"),
            (
                "db.a.find({ x: 1 }, { x: 1 }).sort({ x: -1 }).skip(2).limit(5).limit(6).pretty()",
                "{find:a,filter:{x:1},projection:{x:1},sort:{x:-1},skip:2,limit:6}",
            ),
            (
                "db.a.findOne({ x: 1 })",
                "{find:a,filter:{x:1},limit:1,singleBatch:true}",
            ),
            (
                "db.a.aggregate([{ $match: {} }], { allowDiskUse: true, batchSize: 5 })",
                "{aggregate:a,pipeline:[{$match:{}}],cursor:{batchSize:5},allowDiskUse:true}",
            ),
            (
                "db.aggregate({ $documents: [] })",
                "{aggregate:1,pipeline:[{$documents:[]}],cursor:{}}",
            ),
            (
                "db.a.countDocuments({ x: 1 }, { limit: 9, skip: 1 })",
                "{aggregate:a,pipeline:[{$match:{x:1}},{$skip:1},{$limit:9},{$count:n}],cursor:{}} Count",
            ),
            (
                "db.a.find({ x: 1 }).sort({ x: 1 }).count()",
                "{aggregate:a,pipeline:[{$match:{x:1}},{$count:n}],cursor:{}} Count",
            ),
            (
                "db.a.distinct('x')",
                "{distinct:a,key:x,query:{}} List(\"values\")",
            ),
            ("show dbs", "{listDatabases:1} List(\"databases\")"),
            ("db.a.getIndexes()", "{listIndexes:a}"),
            (
                "db.a.find({}).explain('executionStats')",
                "{explain:{find:a,filter:{}},verbosity:executionStats} Whole",
            ),
            (
                "explain db.a.deleteMany({})",
                "{explain:{delete:a,deletes:[{q:{},limit:0}]},verbosity:queryPlanner} Plan",
            ),
            ("db.runCommand('ping')", "{ping:1} Whole"),
        ] {
            assert_eq!(asked(text), expected, "{text}");
        }
    }

    #[test]
    fn writing_orders_become_commands() {
        for (text, expected) in [
            (
                "db.a.insertOne({ x: 1 })",
                "{insert:a,documents:[{x:1}]} Affected",
            ),
            (
                "db.a.updateMany({}, { $set: { x: 1 } }, { upsert: true, comment: 'c' })",
                "{update:a,updates:[{q:{},u:{$set:{x:1}},upsert:true,multi:true}],comment:c} Affected",
            ),
            (
                "db.a.updateOne({}, [{ $set: { x: 1 } }])",
                "{update:a,updates:[{q:{},u:[{$set:{x:1}}],multi:false}]} Affected",
            ),
            (
                "db.a.deleteOne({ x: 1 })",
                "{delete:a,deletes:[{q:{x:1},limit:1}]} Affected",
            ),
            (
                "db.a.findOneAndUpdate({}, { $inc: { x: 1 } }, { returnDocument: 'after' })",
                "{findAndModify:a,query:{},update:{$inc:{x:1}},new:true} Field(\"value\")",
            ),
            (
                "db.a.createIndex({ x: 1, y: -1 }, { unique: true })",
                "{createIndexes:a,indexes:[{key:{x:1,y:-1},name:x_1_y_-1,unique:true}]} Nothing",
            ),
            (
                "db.createView('v', 'a', [])",
                "{create:v,viewOn:a,pipeline:[]} Nothing",
            ),
        ] {
            assert_eq!(asked(text), expected, "{text}");
        }
    }

    #[test]
    fn the_database_can_be_another() {
        let database = |text: &str| plan(text).unwrap().database;
        assert_eq!(database("db.getSiblingDB('b').a.find()"), Some("b".into()));
        assert_eq!(
            database("db.adminCommand({ ping: 1 })"),
            Some("admin".into())
        );
        assert_eq!(database("db.a.find()"), None);
        assert_eq!(plan("use b").unwrap().action, Action::Use("b".into()));
    }

    #[test]
    fn mistakes_are_found_before_asking() {
        for (text, place) in [
            ("db.a.finde({})", "finde"),
            ("db.a.deleteMany()", "deleteMany()"),
            ("db.a.deleteMany(null)", "null"),
            ("db.a.find('x')", "'x'"),
            ("db.a.find({}, {}, {}, 1)", "1"),
            ("db.a.updateOne({}, { x: 1 })", "x"),
            ("db.a.updateOne({}, {})", "{}"),
            ("db.a.replaceOne({}, { $set: { x: 1 } })", "$set"),
            (
                "db.a.aggregate([{ $match: {}, $sort: {} }])",
                "{ $match: {}, $sort: {} }",
            ),
            ("db.a.aggregate([]).sort({ x: 1 })", "sort"),
            ("db.a.find().limit(-1)", "-1"),
            ("db.a.find({}, {}, { limt: 1 })", "limt"),
            ("db.a.drop().find()", "find()"),
            ("show users", "users"),
            ("db.a.find().forEach('x')", "forEach"),
        ] {
            let problem = plan(text).unwrap_err();
            assert_eq!(&text[problem.range], place, "{text}");
        }
        assert!(plan("explain db.a.drop()").is_err());
    }
}
