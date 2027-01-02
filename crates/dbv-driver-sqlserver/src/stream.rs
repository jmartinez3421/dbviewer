use std::{future::poll_fn, marker::PhantomData, pin::pin, sync::Arc, task::Poll};

use dbv_core::{
    connector::{BoxFuture, DbResult, Demand, Request, ResultStream, StreamEvent},
    error::DbError,
    page::Pager,
    value::{Column, ColumnOrigin, LogicalType, Value},
};
use mssql_tds::{
    connection::tds_client::{
        BatchErrorMode, ExecuteOptions, ResultSet, StatementResult, TdsClient,
    },
    core::CancelHandle,
    error::Error,
};
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{Instant, timeout_at},
};

use crate::{cancel::Control, session::State, text::unicode, values};

/// Mensajes del servidor que se muestran por ejecución.
const NOTICES: usize = 1000;

/// Ejecuta el lote en una tarea que al terminar devuelve la conexión.
pub(crate) fn start<'a>(
    mut client: Box<TdsClient>,
    request: Request,
    state: State,
    control: Control,
) -> (MsStream<'a>, JoinHandle<Box<TdsClient>>) {
    let (demands, requested) = mpsc::channel(1);
    let (sender, events) = mpsc::channel(1);
    let stream = MsStream {
        demands,
        events,
        waiting: false,
        state: state.clone(),
        last: false,
        session: PhantomData,
    };
    let Request { execution, text } = request;
    let cancel = Arc::new(CancelHandle::new());
    control.begin(execution, &cancel);
    let task = tokio::spawn(async move {
        let started = Instant::now();
        let abandoned = {
            let (sender, cancel) = (sender.clone(), cancel.clone());
            async move {
                sender.closed().await;
                cancel.cancel();
                std::future::pending().await
            }
        };
        let mut outlet = Outlet {
            requested,
            demand: None,
            sender,
            notices: 0,
        };
        let result = tokio::select! {
            result = run(&mut client, &text, &cancel, &mut outlet) => result,
            never = abandoned => never,
        };
        control.end();
        let result = state.settle(&mut client, result, &text).await;
        let duration = started.elapsed();
        let last = result.map(|affected| StreamEvent::Done { affected, duration });
        outlet.send(last).await;
        client
    });
    (stream, task)
}

/// Entrega un evento por cada petición. Las páginas se forman aquí, en la tarea que
/// lee, para que las filas no cambien de hilo una a una.
struct Outlet {
    requested: mpsc::Receiver<Demand>,
    demand: Option<Demand>,
    sender: mpsc::Sender<DbResult<StreamEvent>>,
    notices: usize,
}

impl Outlet {
    /// Espera a que alguien pida algo. `None` si ya nadie escucha.
    async fn demand(&mut self) -> Option<Demand> {
        if self.demand.is_none() {
            self.demand = self.requested.recv().await;
        }
        self.demand
    }

    async fn send(&mut self, event: DbResult<StreamEvent>) {
        if self.demand().await.is_some() {
            self.demand = None;
            let _ = self.sender.send(event).await;
        }
    }

    async fn emit(&mut self, event: StreamEvent) {
        self.send(Ok(event)).await;
    }

    async fn notice(&mut self, message: String) {
        self.notices += 1;
        let message = match self.notices {
            ..NOTICES => message,
            NOTICES => "Hay más mensajes, que no se muestran.".into(),
            _ => return,
        };
        self.emit(StreamEvent::Notice(message)).await;
    }

    async fn messages(&mut self, client: &mut TdsClient) {
        /// «Se terminó la instrucción», detrás de un error que ya lo dice.
        const TERMINATED: u32 = 3621;
        for info in client.take_info_messages() {
            if info.number != TERMINATED {
                self.notice(info.message).await;
            }
        }
    }
}

async fn run(
    client: &mut TdsClient,
    text: &str,
    cancel: &CancelHandle,
    outlet: &mut Outlet,
) -> Result<Option<u64>, Error> {
    match strip_explain(text) {
        Some(text) => explain(client, text, cancel, outlet).await,
        None => read(client, text, cancel, outlet).await,
    }
}

/// Lee todos los resultados. Si nadie los recibe, los descarta hasta el final: es la
/// forma de dejar la conexión lista para otro lote.
async fn read(
    client: &mut TdsClient,
    text: &str,
    cancel: &CancelHandle,
    outlet: &mut Outlet,
) -> Result<Option<u64>, Error> {
    let mut origins = origins(client, text, cancel).await;
    let options = ExecuteOptions::new()
        .cancel(cancel)
        .on_error(BatchErrorMode::Continue);
    let mut step = client.execute(text.to_owned(), options).await;
    let (mut has_sets, mut affected, mut failure) = (false, None, None);
    loop {
        if matches!(step, Ok(StatementResult::Rows)) {
            has_sets = true;
            outlet.messages(client).await;
            let origins = std::mem::take(&mut origins);
            if let Err(error) = read_set(client, origins, outlet).await {
                step = Err(error);
            }
        }
        match step {
            Ok(StatementResult::Rows) => {}
            // Los cambios de los disparadores se cuentan antes que los de la sentencia.
            Ok(StatementResult::NoRows { rows_affected }) => affected = rows_affected.or(affected),
            Ok(StatementResult::End) => break,
            // Los siguientes no se pierden, pero lo que se cuenta es el primero.
            Err(Error::SqlServerError { diagnostics }) => match failure {
                None => failure = Some(Error::SqlServerError { diagnostics }),
                Some(_) => {
                    for error in diagnostics.errors {
                        outlet.notice(error.message).await;
                    }
                }
            },
            Err(error) => return Err(error),
        }
        outlet.messages(client).await;
        step = client.advance().await;
    }
    outlet.messages(client).await;
    match failure {
        Some(error) => Err(error),
        None => Ok(affected.filter(|_| !has_sets)),
    }
}

async fn read_set(
    client: &mut TdsClient,
    origins: Vec<Origin>,
    outlet: &mut Outlet,
) -> Result<(), Error> {
    let mut columns: Vec<_> = client.get_metadata().iter().map(values::column).collect();
    let same = columns.len() == origins.len()
        && columns.iter().zip(&origins).all(|(a, b)| a.name == b.name);
    if same {
        for (column, origin) in columns.iter_mut().zip(origins) {
            column.origin = origin.source;
            if column.native_type == "udt" {
                column.native_type = origin.native_type;
            }
        }
    }
    let width = columns.len();
    outlet
        .emit(StreamEvent::SetStart {
            columns: columns.into(),
        })
        .await;
    let mut pager = Pager::new(width);
    loop {
        let demand = outlet.demand().await;
        // No se puede abandonar una lectura empezada: si la fila se retrasa, se
        // entregan las anteriores y se sigue esperando la misma.
        let row = {
            let mut next = pin!(client.next_row());
            let ready = poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx))).await;
            match (ready, pager.due()) {
                (Poll::Ready(row), _) => row,
                (Poll::Pending, None) => next.await,
                (Poll::Pending, Some(due)) => {
                    match timeout_at(Instant::from_std(due), next.as_mut()).await {
                        Ok(row) => row,
                        Err(_) => {
                            if let Some(page) = pager.flush() {
                                outlet.emit(StreamEvent::Page(page)).await;
                            }
                            next.await
                        }
                    }
                }
            }
        };
        // Las filas anteriores al final, o a un error, también se entregan.
        let Ok(Some(row)) = row else {
            if let Some(page) = pager.flush() {
                outlet.emit(StreamEvent::Page(page)).await;
            }
            row?;
            break;
        };
        if let Some(demand) = demand {
            let row = row.into_iter().map(values::value).collect();
            for page in pager.push(row, demand) {
                outlet.emit(StreamEvent::Page(page)).await;
            }
        }
    }
    let rows = pager.rows();
    outlet.emit(StreamEvent::SetEnd { rows }).await;
    Ok(())
}

/// Ejecuta una consulta interna. Los nulos llegan como textos vacíos.
pub(crate) async fn rows(client: &mut TdsClient, text: &str) -> Result<Vec<Vec<String>>, Error> {
    query(client, text, &CancelHandle::new()).await
}

async fn query(
    client: &mut TdsClient,
    text: &str,
    cancel: &CancelHandle,
) -> Result<Vec<Vec<String>>, Error> {
    let cell = |value| match values::value(value) {
        Value::Text(text) | Value::Decimal(text) => text,
        Value::Int(number) => number.to_string(),
        Value::Float(number) => number.to_string(),
        Value::Bool(value) => u8::from(value).to_string(),
        _ => String::new(),
    };
    let options = ExecuteOptions::new().cancel(cancel);
    let mut rows = Vec::new();
    let mut step = client.execute(text.to_owned(), options).await?;
    while step != StatementResult::End {
        if step == StatementResult::Rows {
            while let Some(row) = client.next_row().await? {
                rows.push(row.into_iter().map(cell).collect());
            }
        }
        step = client.advance().await?;
    }
    client.take_info_messages();
    Ok(rows)
}

#[derive(Default)]
struct Origin {
    name: String,
    native_type: String,
    source: Option<ColumnOrigin>,
}

/// De qué tabla sale cada columna. Los resultados no lo dicen, pero el servidor lo sabe
/// sin ejecutar la consulta. Si no puede, el resultado no se podrá editar y nada más.
async fn origins(client: &mut TdsClient, text: &str, cancel: &CancelHandle) -> Vec<Origin> {
    if !reads(text) {
        return Vec::new();
    }
    let text = format!(
        "select name, system_type_name, source_database, source_schema, source_table, \
         source_column from sys.dm_exec_describe_first_result_set({}, null, 1) \
         where is_hidden = 0 order by column_ordinal",
        unicode(text)
    );
    let Ok(rows) = query(client, &text, cancel).await else {
        client.take_info_messages();
        return Vec::new();
    };
    let origins = rows.into_iter().map(|row| {
        let Ok([name, native_type, source @ ..]) = <[String; 6]>::try_from(row) else {
            return Origin::default();
        };
        let complete = source.iter().all(|name| !name.is_empty());
        let [database, schema, table, column] = source;
        Origin {
            name,
            native_type,
            source: complete.then(|| ColumnOrigin {
                table: vec![database, schema, table],
                column,
            }),
        }
    });
    origins.collect()
}

/// Empieza por `select` o `with`.
fn reads(text: &str) -> bool {
    let word = first_word(text);
    word.eq_ignore_ascii_case("select") || word.eq_ignore_ascii_case("with")
}

fn first_word(text: &str) -> &str {
    let mut rest = text.trim_start();
    loop {
        rest = if let Some(comment) = rest.strip_prefix("--") {
            comment.split_once('\n').map_or("", |(_, rest)| rest)
        } else if let Some(comment) = rest.strip_prefix("/*") {
            comment.split_once("*/").map_or("", |(_, rest)| rest)
        } else {
            break;
        }
        .trim_start();
    }
    let end = rest.find(|c: char| !c.is_ascii_alphabetic());
    &rest[..end.unwrap_or(rest.len())]
}

/// Lo que hay que planificar, si es lo que se pide. `explain` no es de SQL Server.
fn strip_explain(text: &str) -> Option<&str> {
    let word = first_word(text);
    let end = word.as_ptr() as usize - text.as_ptr() as usize + word.len();
    word.eq_ignore_ascii_case("explain").then(|| &text[end..])
}

/// Pide el plan sin ejecutar nada. Es un modo de la sesión: si no se puede quitar, la
/// conexión deja de servir, porque todo lo que se ejecutara después no haría nada.
async fn explain(
    client: &mut TdsClient,
    text: &str,
    cancel: &CancelHandle,
    outlet: &mut Outlet,
) -> Result<Option<u64>, Error> {
    query(client, "set showplan_all on", cancel).await?;
    let plan = query(client, text, cancel).await;
    if let Err(error) = query(client, "set showplan_all off", &CancelHandle::new()).await {
        client.mark_connection_dead();
        return Err(error);
    }
    let plan = plan?;
    outlet
        .emit(StreamEvent::SetStart {
            columns: Arc::new([Column {
                name: "Plan".into(),
                native_type: "nvarchar".into(),
                logical_type: LogicalType::Text,
                nullable: Some(false),
                origin: None,
            }]),
        })
        .await;
    let mut pager = Pager::new(1);
    let lines = plan.iter().map(|row| {
        let cell = |place: usize| row.get(place).map_or("", |cell| cell.trim_end());
        let number = |place| cell(place).parse::<f64>().unwrap_or_default();
        // Sin operación es la propia sentencia, que puede ocupar varias líneas.
        match cell(PHYSICAL).is_empty() {
            true => cell(0).split_whitespace().collect::<Vec<_>>().join(" "),
            false => format!(
                "{}  (filas ≈ {:.0}, coste ≈ {:.4})",
                cell(0),
                number(ROWS),
                number(COST)
            ),
        }
    });
    let lines: Vec<_> = lines.collect();
    for line in &lines {
        if let Some(demand) = outlet.demand().await {
            for page in pager.push(vec![Value::Text(line.clone())], demand) {
                outlet.emit(StreamEvent::Page(page)).await;
            }
        }
    }
    if let Some(page) = pager.flush() {
        outlet.emit(StreamEvent::Page(page)).await;
    }
    let rows = pager.rows();
    outlet.emit(StreamEvent::SetEnd { rows }).await;
    Ok(None)
}

// Columnas de `showplan_all`.
const PHYSICAL: usize = 4;
const ROWS: usize = 8;
const COST: usize = 12;

pub(crate) struct MsStream<'a> {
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

impl ResultStream for MsStream<'_> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_word_is_found_behind_comments() {
        assert!(reads("-- uno\n /* dos */ SELECT 1"));
        assert!(reads("with a as (select 1) select * from a"));
        assert!(!reads("selected"));
        assert!(!reads("-- select"));
        assert_eq!(strip_explain("/* a */ explain select 1"), Some(" select 1"));
        assert_eq!(strip_explain("select 'explain'"), None);
    }
}
