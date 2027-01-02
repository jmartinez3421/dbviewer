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
use mysql_async::{Conn, Error, Row, consts::StatusFlags, prelude::Queryable};
use tokio::{sync::oneshot, task::JoinHandle};

use crate::{
    cancel::{Control, MyCanceller},
    connect::Access,
    edit,
    error::translate,
    stream, values,
};

const LIST_PAGE: usize = 500;

pub(crate) struct MySession {
    link: Link,
    control: Arc<Control>,
    state: State,
    capabilities: Capabilities,
}

enum Link {
    Idle(Conn),
    /// Una tarea usa la conexión y la devolverá al terminar.
    Busy(JoinHandle<Conn>),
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
        conn: &mut Conn,
        result: Result<T, Error>,
        text: &str,
        cancelled: bool,
    ) -> DbResult<T> {
        let broken = matches!(&result, Err(Error::Io(_)));
        // Un error no dice si la transacción sigue abierta. Y aunque MySQL 8 olvida las
        // cancelaciones que llegan tarde, no todos los servidores compatibles lo hacen.
        let unclear = result.is_err() || cancelled;
        if broken || (unclear && !sync(conn).await) {
            self.set(SessionState::Lost);
            return Err(DbError::connection_lost());
        }
        let flags = conn.last_ok_packet().map(|ok| ok.status_flags());
        let in_transaction =
            flags.is_some_and(|flags| flags.contains(StatusFlags::SERVER_STATUS_IN_TRANS));
        self.set(if in_transaction {
            SessionState::InTransaction
        } else {
            SessionState::Ready
        });
        result.map_err(|error| translate(&error, text, self.get()))
    }
}

/// Ejecuta algo inocuo para conocer el estado. El primer intento puede llevarse una
/// cancelación tardía.
async fn sync(conn: &mut Conn) -> bool {
    for _ in 0..3 {
        match conn.query_drop("DO 0").await {
            Ok(()) => return true,
            Err(Error::Server(_)) => {}
            Err(_) => return false,
        }
    }
    false
}

impl MySession {
    pub(crate) fn new(conn: Conn, access: Access) -> Self {
        Self {
            control: Control::new(conn.id(), access),
            link: Link::Idle(conn),
            state: State(Arc::new(Mutex::new(SessionState::Ready))),
            capabilities: Capabilities {
                transactions: Some(Transactions {
                    savepoints: true,
                    error_aborts: false,
                }),
                cancellation: Cancellation::OnServer,
                server_read_only: true,
                hierarchy: vec![Level::Catalog],
                query_language: "sql",
            },
        }
    }

    /// Toma la conexión cuando esté libre. Quien la tome debe devolverla con
    /// [`Link::Busy`] sin esperas por medio.
    async fn take(&mut self) -> DbResult<Conn> {
        if let Link::Busy(task) = &mut self.link {
            self.link = match task.await {
                Ok(conn) => Link::Idle(conn),
                Err(_) => Link::Lost,
            };
        }
        match mem::replace(&mut self.link, Link::Lost) {
            Link::Idle(conn) if self.state.get() != SessionState::Lost => Ok(conn),
            _ => {
                self.state.set(SessionState::Lost);
                Err(DbError::connection_lost())
            }
        }
    }

    /// Ejecuta una operación corta en su propia tarea.
    async fn call<T: Send + 'static>(
        &mut self,
        text: String,
        work: impl for<'c> FnOnce(&'c mut Conn, &'c str) -> BoxFuture<'c, Result<T, Error>>
        + Send
        + 'static,
    ) -> DbResult<T> {
        let mut conn = self.take().await?;
        let (sender, receiver) = oneshot::channel();
        let state = self.state.clone();
        self.link = Link::Busy(tokio::spawn(async move {
            let result = work(&mut conn, &text).await;
            let result = state.settle(&mut conn, result, &text, false).await;
            let _ = sender.send(result);
            conn
        }));
        receiver
            .await
            .unwrap_or_else(|_| Err(DbError::connection_lost()))
    }

    pub(crate) async fn rows(
        &mut self,
        text: &str,
        parameters: Vec<String>,
    ) -> DbResult<Vec<[String; 3]>> {
        self.call(text.to_owned(), |conn, text| {
            Box::pin(async move {
                let rows: Vec<(String, String, String)> = conn.exec(text, parameters).await?;
                Ok(rows.into_iter().map(|(a, b, c)| [a, b, c]).collect())
            })
        })
        .await
    }
}

pub(crate) fn quote(identifier: &str) -> String {
    format!("`{}`", identifier.replace('`', "``"))
}

impl Session for MySession {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn state(&self) -> SessionState {
        self.state.get()
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(MyCanceller(self.control.clone()))
    }

    fn execute<'a>(
        &'a mut self,
        request: Request,
    ) -> BoxFuture<'a, DbResult<Box<dyn ResultStream + 'a>>> {
        Box::pin(async move {
            let conn = self.take().await?;
            let (state, control) = (self.state.clone(), self.control.clone());
            let (stream, task) = stream::start(conn, request, state, control);
            self.link = Link::Busy(task);
            let stream: Box<dyn ResultStream + 'a> = Box::new(stream);
            Ok(stream)
        })
    }

    fn transaction(&mut self, command: Transaction) -> BoxFuture<'_, DbResult<SessionState>> {
        Box::pin(async move {
            let text = match &command {
                Transaction::Begin => "START TRANSACTION".to_owned(),
                Transaction::Commit => "COMMIT".to_owned(),
                Transaction::Rollback => "ROLLBACK".to_owned(),
                Transaction::Savepoint(name) => format!("SAVEPOINT {}", quote(name)),
                Transaction::RollbackTo(name) => format!("ROLLBACK TO SAVEPOINT {}", quote(name)),
                Transaction::Release(name) => format!("RELEASE SAVEPOINT {}", quote(name)),
            };
            if command == Transaction::Begin {
                // Hay que saber cómo acabó la operación anterior.
                let conn = self.take().await?;
                self.link = Link::Idle(conn);
                if self.state() == SessionState::InTransaction {
                    return Err(DbError::new(
                        ErrorKind::Server,
                        "Ya hay una transacción abierta. MySQL la confirmaría al empezar otra.",
                        SessionState::InTransaction,
                    ));
                }
            }
            let was_lost = self.state() == SessionState::Lost;
            let result = self
                .call(text, |conn, text| Box::pin(conn.query_drop(text)))
                .await;
            match result {
                Ok(()) => Ok(self.state()),
                Err(mut error) => {
                    let lost = error.kind == ErrorKind::ConnectionLost && !was_lost;
                    if command == Transaction::Commit && lost {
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
        Box::pin(self.call("DO 0".into(), |conn, text| Box::pin(conn.query_drop(text))))
    }

    fn list<'a>(
        &'a mut self,
        parent: &'a [String],
        cursor: Option<Cursor>,
    ) -> BoxFuture<'a, DbResult<Listing>> {
        Box::pin(async move {
            let after = cursor.map_or(String::new(), |cursor| cursor.0);
            let rows = match parent {
                [] => self.rows(SCHEMAS, vec![after]).await?,
                [schema] => self.rows(TABLES, vec![schema.clone(), after]).await?,
                _ => Vec::new(),
            };
            let more = rows.len() > LIST_PAGE;
            let objects: Vec<_> = rows
                .into_iter()
                .take(LIST_PAGE)
                .map(|[name, kind, _]| Object {
                    name,
                    kind: match kind.as_str() {
                        "SCHEMA" => ObjectKind::Catalog,
                        "VIEW" | "SYSTEM VIEW" => ObjectKind::View,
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
            if object.len() != 2 {
                return Ok(Vec::new());
            }
            let rows = self.rows(FIELDS, object.to_vec()).await?;
            let fields = rows
                .into_iter()
                .map(|[name, native_type, data_type]| Field {
                    name,
                    native_type,
                    logical_type: values::logical_type(&data_type),
                    inferred: false,
                });
            Ok(fields.collect())
        })
    }

    fn keys<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Key>>> {
        Box::pin(async move {
            if object.len() != 2 {
                return Ok(Vec::new());
            }
            let rows = self.rows(KEYS, [object, object].concat()).await?;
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
        Box::pin(async move {
            let path: Vec<_> = object.iter().map(|name| quote(name)).collect();
            // También sirve para las vistas: el texto está en la misma columna.
            let text = format!("show create table {}", path.join("."));
            let row: Option<Row> = self
                .call(text, |conn, text| Box::pin(conn.query_first(text)))
                .await?;
            let definition = row.and_then(|row| row.get::<String, _>(1));
            definition.map(|text| text + ";\n").ok_or_else(|| {
                let message = "MySQL no devolvió el DDL.";
                DbError::new(ErrorKind::Internal, message, self.state())
            })
        })
    }

    fn routines<'a>(&'a mut self, parent: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Program>>> {
        Box::pin(async move {
            if parent.len() != 1 {
                return Ok(Vec::new());
            }
            let rows = self.rows(ROUTINES, parent.to_vec()).await?;
            let routines = rows.into_iter().map(|[name, kind, detail]| Program {
                name,
                kind: match kind.as_str() {
                    "PROCEDURE" => ProgramKind::Procedure,
                    _ => ProgramKind::Function,
                },
                detail,
                enabled: true,
            });
            Ok(routines.collect())
        })
    }

    fn triggers<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Program>>> {
        Box::pin(async move {
            if object.len() != 2 {
                return Ok(Vec::new());
            }
            let rows = self.rows(TRIGGERS, object.to_vec()).await?;
            let triggers = rows.into_iter().map(|[name, detail, _]| Program {
                name,
                kind: ProgramKind::Trigger,
                detail,
                enabled: true,
            });
            Ok(triggers.collect())
        })
    }

    fn source<'a>(
        &'a mut self,
        kind: ProgramKind,
        path: &'a [String],
    ) -> BoxFuture<'a, DbResult<String>> {
        Box::pin(async move {
            let kind = match kind {
                ProgramKind::Function => "function",
                ProgramKind::Procedure => "procedure",
                ProgramKind::Trigger => "trigger",
            };
            // Un disparador es de su base de datos: la tabla no forma parte de su nombre.
            let (Some(schema), Some(name)) = (path.first(), path.last()) else {
                let message = "Falta el nombre.";
                return Err(DbError::new(ErrorKind::Internal, message, self.state()));
            };
            let text = format!("show create {kind} {}.{}", quote(schema), quote(name));
            let row: Option<Row> = self
                .call(text, |conn, text| Box::pin(conn.query_first(text)))
                .await?;
            let source = row.and_then(|row| row.get::<Option<String>, _>(2).flatten());
            source.map(|text| text + ";\n").ok_or_else(|| {
                let message = "MySQL no deja ver este código con el usuario de la conexión.";
                DbError::new(ErrorKind::Server, message, self.state())
            })
        })
    }

    fn close(mut self: Box<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            if let Ok(conn) = self.take().await {
                let _ = conn.disconnect().await;
            }
        })
    }
}

// Los nombres se comparan byte a byte: así dos que solo difieren en mayúsculas no se
// confunden al pasar de página.
const SCHEMAS: &str = "\
select schema_name, 'SCHEMA', ''
from information_schema.schemata
where cast(schema_name as binary) > cast(? as binary)
order by cast(schema_name as binary)
limit 501";

const TABLES: &str = "\
select table_name, table_type, ''
from information_schema.tables
where table_schema = ? and cast(table_name as binary) > cast(? as binary)
order by cast(table_name as binary)
limit 501";

const FIELDS: &str = "\
select column_name, cast(column_type as char), cast(data_type as char)
from information_schema.columns
where table_schema = ? and table_name = ?
order by ordinal_position";

const KEYS: &str = "\
select cast(index_name as char),
  case when index_name = 'PRIMARY' then 'primary' when non_unique = 0 then 'unique' else 'index' end,
  concat(lower(index_type), ' (',
    group_concat(coalesce(column_name, 'expresión') order by seq_in_index separator ', '), ')')
from information_schema.statistics
where table_schema = ? and table_name = ?
group by index_name, non_unique, index_type
union all
select cast(constraint_name as char), 'foreign',
  concat('(', group_concat(column_name order by ordinal_position separator ', '), ') REFERENCES ',
    referenced_table_name, '(',
    group_concat(referenced_column_name order by ordinal_position separator ', '), ')')
from information_schema.key_column_usage
where table_schema = ? and table_name = ? and referenced_table_name is not null
group by constraint_name, referenced_table_name
order by 1";

const ROUTINES: &str = "\
select cast(r.routine_name as char), cast(r.routine_type as char),
  concat('(', coalesce((
    select group_concat(
      if(r.routine_type = 'PROCEDURE' and p.parameter_mode <> 'IN',
        concat(lower(p.parameter_mode), ' '), ''),
      p.parameter_name, ' ', cast(p.dtd_identifier as char)
      order by p.ordinal_position separator ', ')
    from information_schema.parameters p
    where p.specific_schema = r.routine_schema and p.specific_name = r.specific_name
      and p.routine_type = r.routine_type and p.ordinal_position > 0), ''), ')',
    if(r.routine_type = 'FUNCTION', concat(' returns ', cast(r.dtd_identifier as char)), ''))
from information_schema.routines r
where r.routine_schema = ?
order by r.routine_name";

const TRIGGERS: &str = "\
select cast(trigger_name as char),
  lower(concat(action_timing, ' ', event_manipulation)), ''
from information_schema.triggers
where event_object_schema = ? and event_object_table = ?
order by trigger_name";
