use std::{collections::HashMap, marker::PhantomData, pin::pin, sync::Arc};

use dbv_core::{
    connector::{
        BoxFuture, DbResult, Demand, ExecutionId, ResultStream, SessionState, StreamEvent,
    },
    error::{DbError, ErrorKind},
    page::Pager,
    value::{Column, ColumnOrigin, LogicalType, Value},
};
use dbv_mql::{
    plan::{Action, Plan, Show},
    value as mql,
};
use futures_util::TryStreamExt;
use mongodb::{
    bson::{Bson, Document, RawArray, RawBsonRef, RawDocument, RawDocumentBuf, doc},
    raw_batch_cursor::RawBatch,
};
use tokio::{sync::mpsc, task::JoinHandle, time::Instant};

use crate::{
    cancel::Control,
    edit::OTHERS,
    error::{server, translate},
    session::{Inner, State},
    values::{logical_type, read, send, type_name},
};

/// Documentos que se piden de una vez.
const BATCH: i32 = 500;

/// Más columnas no se pueden mirar. El resto de campos va en la última.
const MAX_COLUMNS: usize = 200;

/// Ejecuta la orden en una tarea que al terminar devuelve la sesión.
pub(crate) fn start<'a>(
    mut inner: Box<Inner>,
    execution: ExecutionId,
    plan: Plan,
    state: State,
    control: Arc<Control>,
) -> (MongoStream<'a>, JoinHandle<Box<Inner>>) {
    let (demands, requested) = mpsc::channel(1);
    let (sender, events) = mpsc::channel(1);
    let stream = MongoStream {
        demands,
        events,
        waiting: false,
        state: state.clone(),
        last: false,
        session: PhantomData,
    };
    control.begin(execution);
    let task = tokio::spawn(async move {
        let started = Instant::now();
        let abandoned = {
            let (sender, control) = (sender.clone(), control.clone());
            // Detenerla anularía la transacción: entonces se espera a que responda.
            let stops = state.get() != SessionState::InTransaction;
            async move {
                sender.closed().await;
                if stops {
                    let _ = control.cancel(execution).await;
                }
                std::future::pending().await
            }
        };
        let mut outlet = Outlet {
            requested,
            demand: None,
            sender,
        };
        let result = tokio::select! {
            // Si solo esperaba a que alguien pidiera algo, no hay nada que detener.
            biased;
            result = run(&mut inner, plan, &mut outlet, &control) => result,
            never = abandoned => never,
        };
        let cancelled = control.end().await;
        let duration = started.elapsed();
        let last = match result {
            Ok(affected) => Ok(StreamEvent::Done { affected, duration }),
            Err(Stop::Abandoned) => return inner,
            Err(Stop::Failed(mut error)) => {
                // Según el momento, el servidor lo cuenta de una forma u otra.
                if cancelled && error.session != SessionState::Lost {
                    error.kind = ErrorKind::Cancelled;
                }
                Err(state.fail(error))
            }
        };
        let _ = outlet.send(last).await;
        inner
    });
    (stream, task)
}

enum Stop {
    /// Ya nadie espera el resultado.
    Abandoned,
    Failed(DbError),
}

impl From<DbError> for Stop {
    fn from(error: DbError) -> Self {
        Self::Failed(error)
    }
}

impl From<mongodb::error::Error> for Stop {
    fn from(error: mongodb::error::Error) -> Self {
        Self::Failed(translate(&error))
    }
}

/// Entrega un evento por cada petición.
struct Outlet {
    requested: mpsc::Receiver<Demand>,
    demand: Option<Demand>,
    sender: mpsc::Sender<DbResult<StreamEvent>>,
}

impl Outlet {
    /// Espera a que alguien pida algo.
    async fn demand(&mut self) -> Result<Demand, Stop> {
        if self.demand.is_none() {
            self.demand = self.requested.recv().await;
        }
        self.demand.ok_or(Stop::Abandoned)
    }

    async fn send(&mut self, event: DbResult<StreamEvent>) -> Result<(), Stop> {
        self.demand().await?;
        self.demand = None;
        let sent = self.sender.send(event).await;
        sent.map_err(|_| Stop::Abandoned)
    }

    async fn emit(&mut self, event: StreamEvent) -> Result<(), Stop> {
        self.send(Ok(event)).await
    }
}

/// Devuelve cuántos documentos cambió, si cambia alguno.
async fn run(
    inner: &mut Inner,
    plan: Plan,
    outlet: &mut Outlet,
    control: &Control,
) -> Result<Option<u64>, Stop> {
    let database = plan.database.unwrap_or_else(|| inner.database.clone());
    let (command, show, starts) = match plan.action {
        Action::Use(name) => {
            let notice = format!("Ahora se usa la base de datos «{name}».");
            inner.database = name;
            outlet.emit(StreamEvent::Notice(notice)).await?;
            return Ok(None);
        }
        Action::Cursor(command) => {
            read_cursor(inner, &database, send(command), outlet, control).await?;
            return Ok(None);
        }
        Action::Command(command, show) => {
            let starts = documents_at(&command);
            (send(command), show, starts)
        }
        Action::Rename { from, to, replace } => {
            let command = doc! {
                "renameCollection": format!("{database}.{from}"),
                "to": format!("{database}.{to}"),
                "dropTarget": replace,
            };
            let admin = inner.client.database("admin");
            admin
                .run_command(command)
                .session(&mut inner.session)
                .await?;
            return Ok(None);
        }
    };
    let database = inner.client.database(&database);
    let request = database.run_command(command).session(&mut inner.session);
    let reply = request.as_raw().await?;
    check_writes(&reply, &starts)?;
    match show {
        Show::Nothing => return Ok(None),
        Show::Affected => return Ok(Some(number(reply.get("n").ok().flatten()))),
        Show::Whole => {
            let reply = without_noise(&reply, &[])?;
            one_document(&reply, outlet).await?;
        }
        Show::Plan => {
            let noise = [
                "command",
                "explainVersion",
                "serverInfo",
                "serverParameters",
            ];
            let plan = Bson::Document(without_noise(&reply, &noise)?.try_into().map_err(wrong)?);
            let column = single("plan", "string", LogicalType::Text);
            let row = vec![Value::Text(pretty(&plan, 0))];
            rows(Arc::new([column]), vec![row], outlet).await?;
        }
        Show::Count => {
            let count = reply
                .get_document("cursor")
                .and_then(|cursor| cursor.get_array("firstBatch"))
                .ok()
                .and_then(|batch| batch.get_document(0).ok()?.get("n").ok()?);
            let count = Value::Int(number(count).try_into().unwrap_or(i64::MAX));
            let column = single("n", "long", LogicalType::Integer);
            rows(Arc::new([column]), vec![vec![count]], outlet).await?;
        }
        Show::Field(name) => match reply.get(name).map_err(wrong)? {
            Some(RawBsonRef::Document(found)) => one_document(found, outlet).await?,
            // No había ninguno.
            None | Some(RawBsonRef::Null) => documents(&[], outlet).await?,
            Some(value) => {
                let kind = type_name(&value);
                let column = single(name, kind, logical_type(&[kind]));
                rows(Arc::new([column]), vec![vec![read(value)]], outlet).await?;
            }
        },
        Show::List(name) => {
            let items = reply.get_array(name).map_err(wrong)?;
            let all: Vec<_> = items.into_iter().map_while(Result::ok).collect();
            let found: Vec<_> = all.iter().filter_map(|item| item.as_document()).collect();
            if found.len() == all.len() {
                documents(&found, outlet).await?;
            } else {
                let types = all
                    .iter()
                    .map(type_name)
                    .fold(Vec::new(), |mut types, kind| {
                        if !types.contains(&kind) {
                            types.push(kind);
                        }
                        types
                    });
                let column = single("valor", &types.join(" | "), logical_type(&types));
                let values = all.into_iter().map(|value| vec![read(value)]).collect();
                rows(Arc::new([column]), values, outlet).await?;
            }
        }
    }
    Ok(None)
}

fn wrong(error: impl std::fmt::Display) -> Stop {
    let message = format!("No se entiende la respuesta del servidor: {error}");
    DbError::new(ErrorKind::Internal, message, SessionState::Ready).into()
}

fn number(value: Option<RawBsonRef<'_>>) -> u64 {
    let number = match value {
        Some(RawBsonRef::Int32(x)) => x.into(),
        Some(RawBsonRef::Int64(x)) => x,
        Some(RawBsonRef::Double(x)) => x as i64,
        _ => 0,
    };
    number.try_into().unwrap_or(0)
}

/// Dónde está escrito cada documento que se va a añadir.
fn documents_at(command: &mql::Document) -> Vec<usize> {
    match mql::get(command, "documents").map(|node| &node.value) {
        Some(mql::Value::List(items)) => items.iter().map(|item| item.range.start).collect(),
        _ => Vec::new(),
    }
}

/// Un cambio puede fallar aunque la orden vaya bien. `starts` es dónde está escrito cada
/// documento nuevo.
fn check_writes(reply: &RawDocument, starts: &[usize]) -> Result<(), DbError> {
    let failed = |error: &RawDocument, note: &str| {
        let code = number(error.get("code").ok().flatten());
        let message = error
            .get_str("errmsg")
            .unwrap_or("El servidor no dio el motivo.");
        server(code.try_into().unwrap_or(0), &format!("{message}{note}"))
    };
    let errors = reply.get_array("writeErrors").ok();
    if let Some(first) = errors.and_then(|errors| errors.get_document(0).ok()) {
        let note = match number(reply.get("n").ok().flatten()) {
            0 => String::new(),
            n => format!(" Antes del error se guardaron {n}."),
        };
        let index = first.get("index").ok().flatten().map(|at| number(Some(at)));
        let position = index.and_then(|index| starts.get(index as usize).copied());
        return Err(DbError {
            position,
            ..failed(first, &note)
        });
    }
    match reply.get_document("writeConcernError") {
        Ok(error) => Err(failed(error, " El cambio puede haberse guardado.")),
        Err(_) => Ok(()),
    }
}

/// Lo que dice una respuesta, sin lo que acompaña a todas.
fn without_noise(reply: &RawDocument, noise: &[&str]) -> Result<RawDocumentBuf, Stop> {
    let mut clean = Document::try_from(reply).map_err(wrong)?;
    for name in ["ok", "$clusterTime", "operationTime"].iter().chain(noise) {
        clean.remove(name);
    }
    RawDocumentBuf::try_from(&clean).map_err(wrong)
}

/// Con sangría, para leerlo.
fn pretty(value: &Bson, indent: usize) -> String {
    let inner = " ".repeat(indent + 2);
    let (open, lines, close) = match value {
        Bson::Document(fields) if !fields.is_empty() => {
            let lines: Vec<_> = fields
                .iter()
                .map(|(name, value)| {
                    let name = dbv_mql::write::key(name);
                    format!("{inner}{name}: {}", pretty(value, indent + 2))
                })
                .collect();
            ('{', lines, '}')
        }
        Bson::Array(items) if !items.is_empty() => {
            let lines: Vec<_> = items
                .iter()
                .map(|item| format!("{inner}{}", pretty(item, indent + 2)))
                .collect();
            ('[', lines, ']')
        }
        other => return crate::values::shell(other),
    };
    format!(
        "{open}\n{}\n{}{close}",
        lines.join(",\n"),
        " ".repeat(indent)
    )
}

fn single(name: &str, native_type: &str, logical_type: LogicalType) -> Column {
    Column {
        name: name.to_owned(),
        native_type: native_type.to_owned(),
        logical_type,
        nullable: None,
        origin: None,
    }
}

async fn rows(
    columns: Arc<[Column]>,
    rows: Vec<Vec<Value>>,
    outlet: &mut Outlet,
) -> Result<(), Stop> {
    let mut pager = Pager::new(columns.len());
    outlet.emit(StreamEvent::SetStart { columns }).await?;
    for row in rows {
        let demand = outlet.demand().await?;
        for page in pager.push(row, demand) {
            outlet.emit(StreamEvent::Page(page)).await?;
        }
    }
    finish(pager, outlet).await
}

async fn finish(mut pager: Pager, outlet: &mut Outlet) -> Result<(), Stop> {
    if let Some(page) = pager.flush() {
        outlet.emit(StreamEvent::Page(page)).await?;
    }
    let rows = pager.rows();
    outlet.emit(StreamEvent::SetEnd { rows }).await
}

async fn one_document(found: &RawDocument, outlet: &mut Outlet) -> Result<(), Stop> {
    documents(&[found], outlet).await
}

/// Unos documentos que ya han llegado todos.
async fn documents(found: &[&RawDocument], outlet: &mut Outlet) -> Result<(), Stop> {
    let shape = Shape::new(found, false, None);
    let all = found.iter().map(|document| shape.row(document)).collect();
    rows(shape.columns.clone(), all, outlet).await
}

/// De dónde salen los documentos de un `find()`, si se ven tal como están guardados.
struct Source {
    path: Vec<String>,
    /// Se piden todos los campos.
    whole: bool,
}

impl Source {
    fn of(database: &str, command: &Document) -> Option<Self> {
        let collection = command.get_str("find").ok()?;
        if ["returnKey", "showRecordId"]
            .iter()
            .any(|option| command.contains_key(option))
        {
            return None;
        }
        let projection = command.get_document("projection");
        let mut fields = projection.iter().flat_map(|fields| fields.iter());
        // Un campo calculado, o del que solo se pide una parte, no es el que está guardado.
        let plain = fields.all(|(name, value)| {
            let chosen = matches!(
                value,
                Bson::Boolean(_) | Bson::Int32(_) | Bson::Int64(_) | Bson::Double(_)
            );
            chosen && !name.contains(['.', '$'])
        });
        plain.then(|| Self {
            path: vec![database.to_owned(), collection.to_owned()],
            whole: projection.map_or(true, Document::is_empty),
        })
    }

    fn column(&self, name: &str) -> Option<ColumnOrigin> {
        // Un cambio en `a.b` iría al campo `b` de `a`.
        let clear = !name.is_empty() && !name.contains('.') && !name.starts_with('$');
        let found = match name {
            OTHERS => self.whole,
            _ => clear,
        };
        found.then(|| ColumnOrigin {
            table: self.path.clone(),
            column: name.to_owned(),
        })
    }
}

/// Qué columna le toca a cada campo.
struct Shape {
    columns: Arc<[Column]>,
    places: HashMap<String, usize>,
    /// Hay una última columna para los demás campos.
    others: bool,
}

impl Shape {
    /// `more`: después de estos documentos puede haber otros.
    fn new(documents: &[&RawDocument], more: bool, source: Option<&Source>) -> Self {
        let mut places: HashMap<String, usize> = HashMap::new();
        let mut found: Vec<(String, Vec<&'static str>)> = Vec::new();
        let mut left_out = false;
        for document in documents {
            for (name, value) in document.into_iter().map_while(Result::ok) {
                let (name, kind) = (name.as_str(), type_name(&value));
                match places.get(name) {
                    Some(at) => {
                        let types = &mut found[*at].1;
                        if !types.contains(&kind) {
                            types.push(kind);
                        }
                    }
                    None if found.len() >= MAX_COLUMNS => left_out = true,
                    None => {
                        places.insert(name.to_owned(), found.len());
                        found.push((name.to_owned(), vec![kind]));
                    }
                }
            }
        }
        if documents.is_empty() {
            found.push(("_id".into(), vec!["objectId"]));
        }
        let mut columns: Vec<_> = found
            .iter()
            .map(|(name, types)| single(name, &types.join(" | "), logical_type(types)))
            .collect();
        let others = more || left_out || source.is_some_and(|source| source.whole);
        if others {
            columns.push(single(OTHERS, "object", LogicalType::Document));
        }
        for column in &mut columns {
            column.origin = source.and_then(|source| source.column(&column.name));
        }
        Self {
            columns: columns.into(),
            places,
            others,
        }
    }

    fn row(&self, document: &RawDocument) -> Vec<Value> {
        let mut row = vec![Value::Missing; self.columns.len()];
        let mut others = Vec::new();
        for (name, value) in document.into_iter().map_while(Result::ok) {
            match self.places.get(name.as_str()) {
                Some(at) => row[*at] = read(value),
                None => others.push((name.as_str().to_owned(), read(value))),
            }
        }
        if self.others && !others.is_empty() {
            *row.last_mut().expect("la última columna") = Value::Document(others);
        }
        row
    }
}

fn batch_documents(batch: &RawBatch) -> Result<Vec<&RawDocument>, Stop> {
    let batch: &RawArray = batch.doc_slices()?;
    let documents = batch.into_iter().map(|item| {
        let item = item.map_err(wrong)?;
        item.as_document()
            .ok_or_else(|| wrong("no es un documento"))
    });
    documents.collect()
}

async fn read_cursor(
    inner: &mut Inner,
    database: &str,
    mut command: Document,
    outlet: &mut Outlet,
    control: &Control,
) -> Result<(), Stop> {
    let source = Source::of(database, &command);
    // Si nadie dijo cuántos, los justos para llenar una página.
    if command.contains_key("find") {
        command
            .entry("batchSize".to_owned())
            .or_insert(BATCH.into());
    } else if let Ok(cursor) = command.get_document_mut("cursor") {
        cursor.entry("batchSize".to_owned()).or_insert(BATCH.into());
    }
    let database = inner.client.database(database);
    let request = database.run_cursor_command(command);
    let mut cursor = request.session(&mut inner.session).batch().await?;
    let mut batches = pin!(cursor.stream(&mut inner.session));
    let first = batches.try_next().await?;
    let found = match &first {
        Some(batch) => batch_documents(batch)?,
        None => Vec::new(),
    };
    let more = first.as_ref().is_some_and(|batch| {
        let cursor = batch.as_raw_document().get_document("cursor");
        cursor.is_ok_and(|cursor| cursor.get_i64("id").is_ok_and(|id| id != 0))
    });
    let shape = Shape::new(&found, more, source.as_ref());
    let mut pager = Pager::new(shape.columns.len());
    let columns = shape.columns.clone();
    outlet.emit(StreamEvent::SetStart { columns }).await?;
    let mut batch = first.as_ref().map(batch_documents).transpose()?;
    let mut held;
    while let Some(documents) = batch {
        for document in documents {
            let demand = outlet.demand().await?;
            for page in pager.push(shape.row(document), demand) {
                outlet.emit(StreamEvent::Page(page)).await?;
            }
        }
        // La tanda siguiente puede tardar.
        if let Some(page) = pager.flush() {
            outlet.emit(StreamEvent::Page(page)).await?;
        }
        outlet.demand().await?;
        if control.is_cancelled() {
            let message = "Consulta cancelada.";
            return Err(DbError::new(ErrorKind::Cancelled, message, SessionState::Ready).into());
        }
        held = batches.try_next().await?;
        batch = held.as_ref().map(batch_documents).transpose()?;
    }
    finish(pager, outlet).await
}

pub(crate) struct MongoStream<'a> {
    demands: mpsc::Sender<Demand>,
    events: mpsc::Receiver<DbResult<StreamEvent>>,
    /// Hay una petición sin respuesta: abandonar `next` no la anula.
    waiting: bool,
    state: State,
    /// Ya se entregó el último evento de la tarea.
    last: bool,
    /// Impide usar la sesión mientras exista el flujo.
    session: PhantomData<&'a mut ()>,
}

impl ResultStream for MongoStream<'_> {
    fn next(&mut self, demand: Demand) -> BoxFuture<'_, DbResult<StreamEvent>> {
        Box::pin(async move {
            if self.last {
                return Ok(StreamEvent::Finished(self.state.get()));
            }
            if !self.waiting {
                // Cabe siempre: la petición anterior ya tuvo respuesta.
                let _ = self.demands.try_send(demand);
                self.waiting = true;
            }
            let event = self.events.recv().await;
            self.waiting = false;
            let event = event.unwrap_or_else(|| Err(DbError::connection_lost()));
            self.last = matches!(event, Err(_) | Ok(StreamEvent::Done { .. }));
            event
        })
    }
}
