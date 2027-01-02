use std::{
    mem,
    sync::{Arc, Mutex, PoisonError},
};

use dbv_core::{
    capabilities::{Cancellation, Capabilities, Level, Transactions},
    connector::{
        BoxFuture, Canceller, Cursor, DbResult, Field, Key, KeyKind, Listing, Object, ObjectKind,
        Program, ProgramKind, Request, ResultStream, Session, SessionState, Transaction,
    },
    edit::Table,
    error::{DbError, ErrorKind},
};
use dbv_transport::route::Route;
use mssql_tds::{connection::tds_client::TdsClient, error::Error};
use tokio::{sync::oneshot, task::JoinHandle};

use crate::{
    cancel::Control,
    ddl, edit,
    error::{is_fatal, translate},
    programs, stream,
    text::{quote, unicode},
    values,
};

const LIST_PAGE: usize = 500;

pub(crate) struct MsSession {
    link: Link,
    control: Control,
    state: State,
    capabilities: Capabilities,
    /// Base de datos del árbol. Un `use` cambia la de las consultas, pero no esta.
    database: String,
    /// Versión principal: 16 es SQL Server 2022.
    pub(crate) version: u8,
    /// El túnel se cierra al descartarla.
    _route: Route,
}

enum Link {
    Idle(Box<TdsClient>),
    /// Una tarea usa la conexión y la devolverá al terminar.
    Busy(JoinHandle<Box<TdsClient>>),
    Lost,
}

/// Estado compartido con la tarea que usa la conexión.
#[derive(Clone)]
pub(crate) struct State(Arc<Mutex<SessionState>>);

impl State {
    pub(crate) fn get(&self) -> SessionState {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, state: SessionState) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = state;
    }

    /// Cierra una operación: averigua en qué estado quedó la sesión y traduce el error.
    pub(crate) async fn settle<T>(
        &self,
        client: &mut TdsClient,
        result: Result<T, Error>,
        text: &str,
    ) -> DbResult<T> {
        let fatal = result.as_ref().is_err_and(is_fatal);
        if !fatal && client.has_open_batch() {
            // Solo queda algo por leer si se canceló o falló.
            let _ = client.close_query().await;
        }
        if fatal || client.is_connection_dead() {
            self.set(SessionState::Lost);
            return Err(match result {
                // El servidor explicó por qué cerraba.
                Err(error @ Error::SqlServerError { .. }) => {
                    let mut error = translate(&error, text, SessionState::Lost);
                    error.kind = ErrorKind::ConnectionLost;
                    error
                }
                _ => DbError::connection_lost(),
            });
        }
        self.set(match client.has_active_transaction() {
            true => SessionState::InTransaction,
            false => SessionState::Ready,
        });
        result.map_err(|error| translate(&error, text, self.get()))
    }
}

impl MsSession {
    pub(crate) fn new(client: TdsClient, route: Route) -> Self {
        Self {
            database: client.database().to_owned(),
            version: client.server_version().map_or(0, |version| version.major),
            link: Link::Idle(Box::new(client)),
            control: Control::default(),
            state: State(Arc::new(Mutex::new(SessionState::Ready))),
            capabilities: Capabilities {
                transactions: Some(Transactions {
                    savepoints: true,
                    error_aborts: false,
                }),
                cancellation: Cancellation::OnServer,
                // No hay un modo de solo lectura para una sesión.
                server_read_only: false,
                hierarchy: vec![Level::Schema],
                query_language: "sql",
            },
            _route: route,
        }
    }

    /// Toma la conexión cuando esté libre. Quien la tome debe devolverla con
    /// [`Link::Busy`] sin esperas por medio.
    async fn take(&mut self) -> DbResult<Box<TdsClient>> {
        if let Link::Busy(task) = &mut self.link {
            self.link = match task.await {
                Ok(client) => Link::Idle(client),
                Err(_) => Link::Lost,
            };
        }
        match mem::replace(&mut self.link, Link::Lost) {
            Link::Idle(client) if self.state.get() != SessionState::Lost => Ok(client),
            _ => {
                self.state.set(SessionState::Lost);
                Err(DbError::connection_lost())
            }
        }
    }

    /// Ejecuta algo corto en su propia tarea, para que abandonarlo no estropee la conexión.
    /// Los nulos llegan como textos vacíos.
    pub(crate) async fn rows(&mut self, text: String) -> DbResult<Vec<Vec<String>>> {
        let mut client = self.take().await?;
        let (sender, receiver) = oneshot::channel();
        let state = self.state.clone();
        self.link = Link::Busy(tokio::spawn(async move {
            let result = stream::rows(&mut client, &text).await;
            let _ = sender.send(state.settle(&mut client, result, &text).await);
            client
        }));
        receiver
            .await
            .unwrap_or_else(|_| Err(DbError::connection_lost()))
    }

    /// Consulta el catálogo. `{db}` es su base de datos; `{0}`, `{1}`… son textos.
    pub(crate) async fn catalog<const N: usize>(
        &mut self,
        text: &str,
        names: &[&str],
    ) -> DbResult<Vec<[String; N]>> {
        let database = self.database.clone();
        self.catalog_of(&database, text, names).await
    }

    pub(crate) async fn catalog_of<const N: usize>(
        &mut self,
        database: &str,
        text: &str,
        names: &[&str],
    ) -> DbResult<Vec<[String; N]>> {
        let rows = self.rows(fill(database, text, names)).await?;
        let rows = rows.into_iter().filter_map(|row| row.try_into().ok());
        Ok(rows.collect())
    }

    pub(crate) fn database(&self) -> &str {
        &self.database
    }
}

/// Pone los nombres en una consulta. Lo que se pone no se vuelve a mirar.
fn fill(database: &str, text: &str, names: &[&str]) -> String {
    let mut filled = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        filled.push_str(before);
        let Some((name, after)) = after.split_once('}') else {
            break;
        };
        match name.parse::<usize>() {
            Ok(place) => filled.push_str(&unicode(names.get(place).copied().unwrap_or_default())),
            Err(_) => filled.push_str(&quote(database)),
        }
        rest = after;
    }
    filled + rest
}

/// SQL Server admite 32 caracteres en el nombre de un punto.
fn savepoint(name: &str) -> String {
    quote(&name.chars().take(32).collect::<String>())
}

impl Session for MsSession {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn state(&self) -> SessionState {
        self.state.get()
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(self.control.clone())
    }

    fn execute<'a>(
        &'a mut self,
        request: Request,
    ) -> BoxFuture<'a, DbResult<Box<dyn ResultStream + 'a>>> {
        Box::pin(async move {
            let client = self.take().await?;
            let (state, control) = (self.state.clone(), self.control.clone());
            let (stream, task) = stream::start(client, request, state, control);
            self.link = Link::Busy(task);
            let stream: Box<dyn ResultStream + 'a> = Box::new(stream);
            Ok(stream)
        })
    }

    fn transaction(&mut self, command: Transaction) -> BoxFuture<'_, DbResult<SessionState>> {
        Box::pin(async move {
            // Hay que saber cómo acabó la operación anterior.
            let client = self.take().await?;
            self.link = Link::Idle(client);
            let text = match &command {
                Transaction::Begin => "begin transaction".to_owned(),
                Transaction::Commit => "commit".to_owned(),
                Transaction::Rollback => "rollback".to_owned(),
                Transaction::Savepoint(name) => format!("save transaction {}", savepoint(name)),
                Transaction::RollbackTo(name) => {
                    // Al volver a un punto se gasta: sin ponerlo otra vez, la próxima
                    // se iría a uno anterior con el mismo nombre.
                    let name = savepoint(name);
                    format!("rollback transaction {name}; save transaction {name}")
                }
                // Aquí los puntos no se olvidan, y no estorban.
                Transaction::Release(_) => return Ok(self.state()),
            };
            if command == Transaction::Begin && self.state() == SessionState::InTransaction {
                return Err(DbError::new(
                    ErrorKind::Server,
                    "Ya hay una transacción abierta. Otra dentro no se podría revertir sola.",
                    SessionState::InTransaction,
                ));
            }
            match self.rows(text).await {
                Ok(_) => Ok(self.state()),
                Err(mut error) => {
                    if command == Transaction::Commit && error.kind == ErrorKind::ConnectionLost {
                        error.kind = ErrorKind::OutcomeUnknown;
                        error.message = "Se perdió la conexión al confirmar: no se sabe si los \
                                         cambios se guardaron."
                            .into();
                    }
                    Err(error)
                }
            }
        })
    }

    fn ping(&mut self) -> BoxFuture<'_, DbResult<()>> {
        Box::pin(async { self.rows("select 1".into()).await.map(|_| ()) })
    }

    fn databases(&mut self) -> BoxFuture<'_, DbResult<Vec<String>>> {
        Box::pin(async {
            let rows = self.rows(DATABASES.into()).await?;
            Ok(rows.into_iter().flatten().collect())
        })
    }

    fn list<'a>(
        &'a mut self,
        parent: &'a [String],
        cursor: Option<Cursor>,
    ) -> BoxFuture<'a, DbResult<Listing>> {
        Box::pin(async move {
            let after = cursor.map_or(String::new(), |cursor| cursor.0);
            let rows: Vec<[String; 2]> = match parent {
                [] => self.catalog(SCHEMAS, &[&after]).await?,
                [schema] => self.catalog(TABLES, &[&after, schema]).await?,
                _ => Vec::new(),
            };
            let more = rows.len() > LIST_PAGE;
            let objects: Vec<_> = rows
                .into_iter()
                .take(LIST_PAGE)
                .map(|[name, kind]| Object {
                    name,
                    kind: match kind.trim_end() {
                        "schema" => ObjectKind::Schema,
                        "V" => ObjectKind::View,
                        _ => ObjectKind::Table,
                    },
                })
                .collect();
            let last = objects.last().filter(|_| more);
            let next = last.map(|object| Cursor(object.name.clone()));
            Ok(Listing {
                objects,
                next,
                note: None,
            })
        })
    }

    fn fields<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Field>>> {
        Box::pin(async move {
            let [schema, table] = object else {
                return Ok(Vec::new());
            };
            let text = FIELDS.replace("{type}", TYPE);
            let rows = self.catalog(&text, &[schema, table]).await?;
            let fields = rows.into_iter().map(|[name, native_type, base]| Field {
                name,
                native_type,
                logical_type: values::logical_type(&base),
                inferred: false,
            });
            Ok(fields.collect())
        })
    }

    fn keys<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Key>>> {
        Box::pin(async move {
            let [schema, table] = object else {
                return Ok(Vec::new());
            };
            let rows = self.catalog(KEYS, &[schema, table]).await?;
            let keys = rows.into_iter().map(|[name, kind, definition]| Key {
                name,
                kind: match kind.as_str() {
                    "primary" => KeyKind::Primary,
                    "unique" => KeyKind::Unique,
                    "foreign" => KeyKind::Foreign,
                    _ => KeyKind::Index,
                },
                definition,
            });
            let mut keys: Vec<_> = keys.collect();
            keys.sort_by_key(|key| key.kind);
            Ok(keys)
        })
    }

    fn table<'a>(&'a mut self, origin: &'a [String]) -> BoxFuture<'a, DbResult<Table>> {
        Box::pin(edit::table(self, origin))
    }

    fn definition<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<String>> {
        Box::pin(ddl::definition(self, object))
    }

    fn routines<'a>(&'a mut self, parent: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Program>>> {
        Box::pin(programs::routines(self, parent))
    }

    fn triggers<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Program>>> {
        Box::pin(programs::triggers(self, object))
    }

    fn source<'a>(
        &'a mut self,
        kind: ProgramKind,
        path: &'a [String],
    ) -> BoxFuture<'a, DbResult<String>> {
        Box::pin(programs::source(self, kind, path))
    }

    fn close(mut self: Box<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            if let Ok(mut client) = self.take().await {
                let _ = client.close_connection().await;
            }
        })
    }
}

/// Las del sistema, detrás.
const DATABASES: &str = "\
select name from sys.databases
where state = 0 and has_dbaccess(name) = 1
order by case when database_id <= 4 then 1 else 0 end, name";

// Los nombres se comparan byte a byte: así dos que solo difieren en mayúsculas no se
// confunden al pasar de página.
const SCHEMAS: &str = "\
select top 501 name, 'schema'
from {db}.sys.schemas
where name collate Latin1_General_BIN2 > {0} and schema_id < 16384
  and name not in ('sys', 'INFORMATION_SCHEMA', 'guest')
order by name collate Latin1_General_BIN2";

const TABLES: &str = "\
select top 501 o.name, o.type
from {db}.sys.objects o
join {db}.sys.schemas s on s.schema_id = o.schema_id
where s.name = {1} and o.name collate Latin1_General_BIN2 > {0}
  and o.type in ('U', 'V') and o.is_ms_shipped = 0
order by o.name collate Latin1_General_BIN2";

/// Tipo de una columna `c` o un parámetro, como se escribe. `t` es su tipo y `b`, el del
/// sistema en el que se basa.
pub(crate) const TYPE: &str = "\
case when t.is_user_defined = 1 then t.name else
  case t.name when 'timestamp' then 'rowversion' else t.name end
  + case
    when t.name in ('varchar', 'char', 'varbinary', 'binary') then
      '(' + case c.max_length when -1 then 'max' else cast(c.max_length as varchar(9)) end + ')'
    when t.name in ('nvarchar', 'nchar') then
      '(' + case c.max_length when -1 then 'max' else cast(c.max_length / 2 as varchar(9)) end + ')'
    when t.name in ('decimal', 'numeric') then
      '(' + cast(c.precision as varchar(9)) + ', ' + cast(c.scale as varchar(9)) + ')'
    when t.name in ('datetime2', 'time', 'datetimeoffset') then
      '(' + cast(c.scale as varchar(9)) + ')'
    when t.name = 'vector' then '(' + cast((c.max_length - 8) / 4 as varchar(9)) + ')'
    else '' end
end";

const FIELDS: &str = "\
select c.name, {type}, coalesce(b.name, t.name)
from {db}.sys.columns c
join {db}.sys.objects o on o.object_id = c.object_id
join {db}.sys.schemas s on s.schema_id = o.schema_id
join {db}.sys.types t on t.user_type_id = c.user_type_id
left join {db}.sys.types b on b.user_type_id = c.system_type_id
where s.name = {0} and o.name = {1}
order by c.column_id";

const KEYS: &str = "\
select i.name,
  case when i.is_primary_key = 1 then 'primary' when i.is_unique = 1 then 'unique'
    else 'index' end,
  lower(i.type_desc) collate database_default
  + coalesce(' (' + stuff((
      select ', ' + c.name + case k.is_descending_key when 1 then ' desc' else '' end
      from {db}.sys.index_columns k
      join {db}.sys.columns c on c.object_id = k.object_id and c.column_id = k.column_id
      where k.object_id = i.object_id and k.index_id = i.index_id and k.is_included_column = 0
      order by k.key_ordinal, k.index_column_id
      for xml path(''), type).value('.', 'nvarchar(max)'), 1, 2, '') + ')', '')
  + coalesce(' include (' + stuff((
      select ', ' + c.name
      from {db}.sys.index_columns k
      join {db}.sys.columns c on c.object_id = k.object_id and c.column_id = k.column_id
      where k.object_id = i.object_id and k.index_id = i.index_id and k.is_included_column = 1
        and i.type in (1, 2)
      order by k.index_column_id
      for xml path(''), type).value('.', 'nvarchar(max)'), 1, 2, '') + ')', '')
  + coalesce(' where ' + i.filter_definition, '')
  + case i.is_disabled when 1 then ' disabled' else '' end
from {db}.sys.indexes i
join {db}.sys.objects o on o.object_id = i.object_id
join {db}.sys.schemas s on s.schema_id = o.schema_id
where s.name = {0} and o.name = {1} and i.index_id > 0 and i.is_hypothetical = 0
union all
select f.name, 'foreign',
  '(' + stuff((
      select ', ' + c.name
      from {db}.sys.foreign_key_columns k
      join {db}.sys.columns c
        on c.object_id = k.parent_object_id and c.column_id = k.parent_column_id
      where k.constraint_object_id = f.object_id
      order by k.constraint_column_id
      for xml path(''), type).value('.', 'nvarchar(max)'), 1, 2, '')
  + ') references ' + case when rs.name = s.name then '' else rs.name + '.' end + r.name
  + ' (' + stuff((
      select ', ' + c.name
      from {db}.sys.foreign_key_columns k
      join {db}.sys.columns c
        on c.object_id = k.referenced_object_id and c.column_id = k.referenced_column_id
      where k.constraint_object_id = f.object_id
      order by k.constraint_column_id
      for xml path(''), type).value('.', 'nvarchar(max)'), 1, 2, '') + ')'
from {db}.sys.foreign_keys f
join {db}.sys.objects o on o.object_id = f.parent_object_id
join {db}.sys.schemas s on s.schema_id = o.schema_id
join {db}.sys.objects r on r.object_id = f.referenced_object_id
join {db}.sys.schemas rs on rs.schema_id = r.schema_id
where s.name = {0} and o.name = {1}
order by 1";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_change_a_catalogue_query() {
        let text = fill(
            "a]b",
            "from {db}.x where n = {0} and m = {1}",
            &["{1}'", "ñ"],
        );
        assert_eq!(text, "from [a]]b].x where n = N'{1}''' and m = N'ñ'");
    }
}
