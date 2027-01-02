use std::{future::poll_fn, sync::Arc};

use dbv_core::{
    capabilities::{Cancellation, Capabilities, Level, Transactions},
    connector::{
        BoxFuture, Canceller, Cursor, DbResult, Field, Key, KeyKind, Listing, Object, ObjectKind,
        Program, ProgramKind, Request, ResultStream, Session, SessionState, Transaction,
    },
    edit::Table,
    error::{DbError, ErrorKind},
    value::LogicalType,
};
use dbv_transport::BoxStream;
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_postgres::{
    AsyncMessage, Client, Connection, Row,
    tls::NoTlsStream,
    types::{ToSql, Type},
};

use crate::{
    cancel::{Control, PgCanceller},
    connect::Endpoint,
    ddl, edit,
    error::translate,
    programs,
    status::{Status, Tap},
    stream::PgStream,
};

const LIST_PAGE: usize = 500;
/// Avisos sin leer que se conservan. Los siguientes se pierden.
const NOTICES: usize = 1_000;

pub(crate) struct PgSession {
    pub(crate) client: Client,
    pub(crate) notices: mpsc::Receiver<String>,
    pub(crate) control: Arc<Control>,
    status: Status,
    /// Pudo quedar algo a medias: hay que ponerse al día con el servidor.
    pub(crate) behind: bool,
    /// Cancelación en segundo plano de un resultado descartado.
    pub(crate) abandoned: Option<JoinHandle<()>>,
    pub(crate) lost: bool,
    connection: JoinHandle<()>,
    capabilities: Capabilities,
}

impl PgSession {
    pub(crate) fn new(
        client: Client,
        mut connection: Connection<Tap<BoxStream>, NoTlsStream>,
        status: Status,
        endpoint: Endpoint,
    ) -> Self {
        let (sender, notices) = mpsc::channel(NOTICES);
        let control = Control::new(client.cancel_token(), endpoint);
        let connection = tokio::spawn(async move {
            while let Some(Ok(message)) = poll_fn(|cx| connection.poll_message(cx)).await {
                if let AsyncMessage::Notice(notice) = message {
                    let _ = sender.try_send(notice.message().to_owned());
                }
            }
        });
        Self {
            client,
            notices,
            control,
            status,
            behind: false,
            abandoned: None,
            lost: false,
            connection,
            capabilities: Capabilities {
                transactions: Some(Transactions {
                    savepoints: true,
                    error_aborts: true,
                }),
                cancellation: Cancellation::OnServer,
                server_read_only: true,
                hierarchy: vec![Level::Schema],
                query_language: "sql",
            },
        }
    }

    /// Prepara la sesión para una operación nueva: nada pendiente ni en camino.
    async fn settle(&mut self) -> DbResult<()> {
        if self.state() == SessionState::Lost {
            return Err(DbError::connection_lost());
        }
        if let Some(abandoned) = &mut self.abandoned {
            let _ = abandoned.await;
            self.abandoned = None;
        }
        self.control.quiet().await;
        if self.behind {
            self.sync().await?;
        }
        self.behind = true;
        Ok(())
    }

    /// Espera a que el servidor haya terminado todo lo enviado.
    async fn sync(&mut self) -> DbResult<()> {
        let synced = self.client.check_connection().await;
        synced.map_err(|error| self.fail(&error, ""))?;
        self.behind = false;
        Ok(())
    }

    /// Traduce un error con el estado de la sesión ya conocido.
    pub(crate) fn fail(&mut self, error: &tokio_postgres::Error, text: &str) -> DbError {
        let translated = translate(error, text, self.state());
        self.lost |= translated.session == SessionState::Lost;
        translated
    }

    /// Termina una operación: averigua el estado en que quedó la sesión.
    async fn finish<T>(
        &mut self,
        result: Result<T, tokio_postgres::Error>,
        text: &str,
    ) -> DbResult<T> {
        match result {
            Ok(value) => {
                self.behind = false;
                Ok(value)
            }
            Err(error) => {
                // El error llega antes que el estado de la transacción.
                if self.fail(&error, text).session != SessionState::Lost {
                    self.sync().await?;
                }
                Err(self.fail(&error, text))
            }
        }
    }

    pub(crate) async fn query(
        &mut self,
        text: &str,
        parameters: &[&(dyn ToSql + Sync)],
    ) -> DbResult<Vec<Row>> {
        self.settle().await?;
        let result = self.client.query(text, parameters).await;
        self.finish(result, text).await
    }

    async fn start(&mut self, request: Request) -> DbResult<Box<dyn ResultStream + '_>> {
        self.settle().await?;
        while self.notices.try_recv().is_ok() {}
        if copies_to_client(&request.text) {
            self.behind = false;
            return Err(DbError::new(
                ErrorKind::Unsupported,
                "COPY desde o hacia el cliente no se admite como consulta.",
                self.state(),
            ));
        }
        let running = self.control.begin(request.execution);
        let prepared = self.client.prepare(&request.text).await;
        let statement = self.finish(prepared, &request.text).await?;
        if running.is_cancelled() {
            return Err(DbError::new(
                ErrorKind::Cancelled,
                "Consulta cancelada.",
                self.state(),
            ));
        }
        self.behind = true;
        let started = self.client.simple_query_raw(&request.text).await;
        let rows = match started {
            Ok(rows) => rows,
            Err(error) => return Err(self.fail(&error, &request.text)),
        };
        let stream = PgStream::new(self, running, rows, statement.columns(), request.text);
        Ok(Box::new(stream))
    }
}

/// Reconoce `COPY … FROM STDIN` y `COPY … TO STDOUT` sin comentarios delante. El
/// resto de casos se detecta tarde y cuesta la sesión.
fn copies_to_client(text: &str) -> bool {
    let mut words = text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty());
    words
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("copy"))
        && words
            .any(|word| word.eq_ignore_ascii_case("stdin") || word.eq_ignore_ascii_case("stdout"))
}

pub(crate) fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

impl Session for PgSession {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn state(&self) -> SessionState {
        if self.lost || self.client.is_closed() {
            SessionState::Lost
        } else {
            self.status.get()
        }
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(PgCanceller(self.control.clone()))
    }

    fn execute<'a>(
        &'a mut self,
        request: Request,
    ) -> BoxFuture<'a, DbResult<Box<dyn ResultStream + 'a>>> {
        Box::pin(self.start(request))
    }

    fn transaction(&mut self, command: Transaction) -> BoxFuture<'_, DbResult<SessionState>> {
        Box::pin(async move {
            let text = match &command {
                Transaction::Begin => "BEGIN".to_owned(),
                Transaction::Commit => "COMMIT".to_owned(),
                Transaction::Rollback => "ROLLBACK".to_owned(),
                Transaction::Savepoint(name) => format!("SAVEPOINT {}", quote(name)),
                Transaction::RollbackTo(name) => format!("ROLLBACK TO SAVEPOINT {}", quote(name)),
                Transaction::Release(name) => format!("RELEASE SAVEPOINT {}", quote(name)),
            };
            self.settle().await?;
            // PostgreSQL la revertiría y diría que fue bien.
            if command == Transaction::Commit && self.state() == SessionState::FailedTransaction {
                return Err(DbError::new(
                    ErrorKind::Server,
                    "La transacción falló, así que no se puede confirmar. Solo queda revertirla.",
                    SessionState::FailedTransaction,
                ));
            }
            let result = self.client.batch_execute(&text).await;
            let result = self.finish(result, &text).await;
            match result {
                Ok(()) => Ok(self.state()),
                Err(mut error) => {
                    if command == Transaction::Commit && error.kind == ErrorKind::ConnectionLost {
                        error.kind = ErrorKind::OutcomeUnknown;
                        error.message =
                            "Se perdió la conexión al confirmar: no se sabe si los cambios se guardaron."
                                .into();
                    }
                    Err(error)
                }
            }
        })
    }

    fn ping(&mut self) -> BoxFuture<'_, DbResult<()>> {
        Box::pin(async {
            self.settle().await?;
            self.sync().await
        })
    }

    fn databases(&mut self) -> BoxFuture<'_, DbResult<Vec<String>>> {
        Box::pin(async {
            let rows = self.query(DATABASES, &[]).await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
    }

    fn list<'a>(
        &'a mut self,
        parent: &'a [String],
        cursor: Option<Cursor>,
    ) -> BoxFuture<'a, DbResult<Listing>> {
        Box::pin(async move {
            let after = cursor.map_or(String::new(), |cursor| cursor.0);
            let limit = LIST_PAGE as i64 + 1;
            let rows = match parent {
                [] => self.query(SCHEMAS, &[&after, &limit]).await?,
                [schema] => self.query(TABLES, &[&after, &limit, schema]).await?,
                _ => Vec::new(),
            };
            let more = rows.len() > LIST_PAGE;
            let objects: Vec<_> = rows
                .iter()
                .take(LIST_PAGE)
                .map(|row| Object {
                    name: row.get(0),
                    kind: match row.get(1) {
                        "schema" => ObjectKind::Schema,
                        "view" => ObjectKind::View,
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
            let rows = self.query(FIELDS, &[schema, table]).await?;
            Ok(rows.iter().map(field).collect())
        })
    }

    fn keys<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Key>>> {
        Box::pin(async move {
            let [schema, table] = object else {
                return Ok(Vec::new());
            };
            let rows = self.query(KEYS, &[schema, table]).await?;
            let mut keys: Vec<_> = rows.iter().map(key).collect();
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

    fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
        let Self {
            client, connection, ..
        } = *self;
        Box::pin(async move {
            drop(client);
            let _ = connection.await;
        })
    }
}

/// Familia de un tipo del catálogo.
pub(crate) fn logical_type(oid: u32, name: &str) -> LogicalType {
    match name {
        "enum" | "citext" => LogicalType::Text,
        _ => {
            Type::from_oid(oid).map_or(LogicalType::Unknown, |ty| crate::values::logical_type(&ty))
        }
    }
}

fn field(row: &Row) -> Field {
    Field {
        name: row.get(0),
        native_type: row.get(1),
        logical_type: logical_type(row.get(2), row.get(3)),
        inferred: false,
    }
}

fn key(row: &Row) -> Key {
    Key {
        name: row.get(0),
        kind: match row.get(1) {
            "primary" => KeyKind::Primary,
            "unique" => KeyKind::Unique,
            "foreign" => KeyKind::Foreign,
            _ => KeyKind::Index,
        },
        definition: row.get(2),
    }
}

/// Las plantillas solo sirven para crear otras.
const DATABASES: &str = "\
select datname::text
from pg_catalog.pg_database
where datname = current_database()
  or (datallowconn and not datistemplate and has_database_privilege(oid, 'connect'))
order by datname";

const SCHEMAS: &str = "\
select nspname::text, 'schema'
from pg_catalog.pg_namespace
where nspname > $1::text::name and nspname !~ '^pg_(toast|temp)'
order by nspname
limit $2";

const TABLES: &str = "\
select c.relname::text, case when c.relkind in ('v', 'm') then 'view' else 'table' end
from pg_catalog.pg_class c
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where c.relname > $1::text::name and n.nspname = $3::text::name
  and c.relkind in ('r', 'p', 'f', 'v', 'm')
order by c.relname
limit $2";

const FIELDS: &str = "\
select a.attname::text, pg_catalog.format_type(a.atttypid, a.atttypmod), t.oid,
  case when t.typtype = 'e' then 'enum' else t.typname::text end
from pg_catalog.pg_attribute a
join pg_catalog.pg_class c on c.oid = a.attrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
join pg_catalog.pg_type t
  on t.oid = (select coalesce(nullif(d.typbasetype, 0), d.oid)
              from pg_catalog.pg_type d where d.oid = a.atttypid)
where n.nspname = $1::text::name and c.relname = $2::text::name
  and a.attnum > 0 and not a.attisdropped
order by a.attnum";

const KEYS: &str = "\
with object as (
  select c.oid from pg_catalog.pg_class c
  join pg_catalog.pg_namespace n on n.oid = c.relnamespace
  where n.nspname = $1::text::name and c.relname = $2::text::name
)
select k.conname::text,
  case k.contype when 'p' then 'primary' when 'u' then 'unique' else 'foreign' end,
  regexp_replace(pg_catalog.pg_get_constraintdef(k.oid),
    '^(PRIMARY KEY|UNIQUE|FOREIGN KEY) ', '')
from pg_catalog.pg_constraint k, object
where k.conrelid = object.oid and k.contype in ('p', 'u', 'f')
union all
select c.relname::text, case when i.indisunique then 'unique' else 'index' end,
  regexp_replace(pg_catalog.pg_get_indexdef(i.indexrelid), '^.*? USING ', '')
from pg_catalog.pg_index i
join object on object.oid = i.indrelid
join pg_catalog.pg_class c on c.oid = i.indexrelid
where not exists (select from pg_catalog.pg_constraint k
  where k.conindid = i.indexrelid and k.conrelid = i.indrelid and k.contype in ('p', 'u'))
order by 1";
