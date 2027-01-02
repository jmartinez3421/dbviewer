use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use dbv_core::{
    capabilities::{Cancellation, Capabilities, Level, Syntax, Transactions},
    connector::{
        BoxFuture, CancelOutcome, Canceller, Connector, Credentials, Cursor, DbResult, Demand,
        ExecutionId, Field, Key, KeyKind, Listing, Object, ObjectKind, Program, ProgramKind,
        Request, ResultStream, Session, SessionState, Stage, StreamEvent, Target, TestReport,
        Transaction,
    },
    edit::{ChangeSql, Table, TableColumn},
    error::{DbError, ErrorKind},
    page::PageBuilder,
    value::{Column, ColumnOrigin, LogicalType, Value},
};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

const LIST_PAGE: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Esquemas y tablas; un error invalida la transacción.
    Relational,
    /// Colecciones de documentos, sin transacciones, como un servidor suelto.
    Document,
}

/// Motor simulado. Entiende estas órdenes como texto de la petición:
///
/// | Orden | Efecto |
/// | --- | --- |
/// | `rows N` | Devuelve N filas, o N documentos de forma variable |
/// | `rows N C` | Igual, con C columnas más en el perfil relacional |
/// | `sleep MS` | Tarda MS milisegundos y termina sin filas |
/// | `stuck` | No responde nunca, ni siquiera al cancelar |
/// | `write` | Afecta a una fila |
/// | `select … N` | Como `rows N`, pero las filas salen de una tabla que se puede editar |
/// | `update …`, `insert …`, `delete …` | Sobre `principal.tabla`, afecta a una fila, o a ninguna si contiene `conflicto` |
/// | `begin` | Abre una transacción, si el perfil las admite |
/// | `die` | Corta la conexión |
///
/// Cualquier otra cosa es un error de sintaxis.
#[derive(Debug, Clone)]
pub struct MockConnector {
    profile: Profile,
    syntax: Syntax,
    latency: Duration,
    fail_at: Option<Stage>,
    tables: usize,
    listings: usize,
    own: Vec<OwnTable>,
    programs: Vec<Program>,
    databases: Vec<String>,
}

/// Una tabla con sus columnas y sus claves foráneas.
type OwnTable = (String, Vec<String>, Vec<String>);

impl MockConnector {
    pub fn new(profile: Profile) -> Self {
        Self {
            profile,
            syntax: Syntax::default(),
            latency: Duration::ZERO,
            fail_at: None,
            tables: 250,
            listings: usize::MAX,
            own: Vec::new(),
            programs: Vec::new(),
            databases: Vec::new(),
        }
    }

    /// Ata cada sesión a la base de datos de su destino. Cada una tiene además la tabla
    /// `solo_` seguida de su nombre.
    pub fn with_databases(mut self, names: &[&str]) -> Self {
        self.databases = names.iter().map(|name| (*name).to_owned()).collect();
        self
    }

    /// Lee los scripts como otro motor.
    pub fn with_syntax(mut self, syntax: Syntax) -> Self {
        self.syntax = syntax;
        self
    }

    /// Espera antes de cada página y de cada orden.
    pub fn with_latency(mut self, latency: Duration) -> Self {
        self.latency = latency;
        self
    }

    /// Tablas o colecciones que enseña; por defecto, 250.
    pub fn with_tables(mut self, tables: usize) -> Self {
        self.tables = tables;
        self
    }

    /// Enseña también esta tabla, antes que las demás.
    pub fn with_table(mut self, name: &str, columns: &[&str], foreign: &[&str]) -> Self {
        let own = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        self.own.push((name.to_owned(), own(columns), own(foreign)));
        self
    }

    /// Enseña también este programa. Un disparador sale en todas las tablas.
    pub fn with_program(mut self, kind: ProgramKind, name: &str, detail: &str) -> Self {
        self.programs.push(Program {
            name: name.to_owned(),
            kind,
            detail: detail.to_owned(),
            enabled: true,
        });
        self
    }

    /// Corta cada conexión cuando haya enseñado `listings` páginas de objetos.
    pub fn dropping_after(mut self, listings: usize) -> Self {
        self.listings = listings;
        self
    }

    /// Hace fallar la conexión en una etapa.
    pub fn failing_at(mut self, stage: Stage) -> Self {
        self.fail_at = Some(stage);
        self
    }

    async fn connect(&self) -> TestReport {
        let mut stages = Vec::new();
        for stage in [Stage::Network, Stage::Authentication, Stage::Database] {
            sleep(self.latency).await;
            if self.fail_at == Some(stage) {
                let error = DbError::new(
                    ErrorKind::Connect(stage),
                    "Fallo simulado al conectar.",
                    SessionState::Lost,
                );
                stages.push((stage, Err(error)));
                break;
            }
            stages.push((stage, Ok(())));
        }
        TestReport { stages }
    }
}

impl Connector for MockConnector {
    fn id(&self) -> &'static str {
        "mock"
    }

    fn syntax(&self) -> Syntax {
        self.syntax
    }

    fn preview(&self, _: &[String], _: ObjectKind) -> String {
        "rows 1000".into()
    }

    fn change_sql(&self) -> Option<&'static dyn ChangeSql> {
        (self.profile == Profile::Relational).then_some(&MockChanges)
    }

    fn namespace(&self, _: &Target) -> Vec<String> {
        vec!["principal".into()]
    }

    fn database(&self, target: &Target) -> Option<String> {
        (!self.databases.is_empty()).then(|| target.database.clone())
    }

    fn test<'a>(&'a self, _: &'a Target, _: &'a Credentials) -> BoxFuture<'a, TestReport> {
        Box::pin(self.connect())
    }

    fn open<'a>(
        &'a self,
        target: &'a Target,
        _: &'a Credentials,
    ) -> BoxFuture<'a, DbResult<Box<dyn Session>>> {
        Box::pin(async {
            for (_, result) in self.connect().await.stages {
                result?;
            }
            let mut own = self.own.clone();
            if let Some(database) = self.database(target) {
                own.push((format!("solo_{database}"), vec!["id".into()], Vec::new()));
            }
            let session: Box<dyn Session> = Box::new(MockSession {
                profile: self.profile,
                latency: self.latency,
                tables: self.tables,
                listings: self.listings,
                own,
                programs: self.programs.clone(),
                databases: self.databases.clone(),
                capabilities: capabilities(self.profile),
                state: SessionState::Ready,
                active: Arc::default(),
            });
            Ok(session)
        })
    }
}

fn capabilities(profile: Profile) -> Capabilities {
    let relational = profile == Profile::Relational;
    Capabilities {
        transactions: relational.then_some(Transactions {
            savepoints: true,
            error_aborts: true,
        }),
        cancellation: Cancellation::OnServer,
        server_read_only: relational,
        hierarchy: if relational {
            vec![Level::Schema]
        } else {
            vec![Level::Catalog]
        },
        query_language: "mock",
    }
}

/// Ejecución en curso, compartida con el cancelador.
#[derive(Default)]
struct Active(Mutex<Option<(ExecutionId, CancellationToken)>>);

impl Active {
    fn lock(&self) -> MutexGuard<'_, Option<(ExecutionId, CancellationToken)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Canceller for Active {
    fn cancel(&self, execution: ExecutionId) -> BoxFuture<'_, DbResult<CancelOutcome>> {
        let outcome = match &*self.lock() {
            Some((id, token)) if *id == execution => {
                token.cancel();
                CancelOutcome::Accepted
            }
            _ => CancelOutcome::AlreadyFinished,
        };
        Box::pin(async move { Ok(outcome) })
    }
}

struct MockSession {
    profile: Profile,
    latency: Duration,
    tables: usize,
    /// Páginas de objetos que enseñará antes de cortarse.
    listings: usize,
    own: Vec<OwnTable>,
    programs: Vec<Program>,
    databases: Vec<String>,
    capabilities: Capabilities,
    state: SessionState,
    active: Arc<Active>,
}

impl MockSession {
    fn check_alive(&self) -> DbResult<()> {
        match self.state {
            SessionState::Lost => Err(DbError::connection_lost()),
            _ => Ok(()),
        }
    }

    /// Error del motor: dentro de una transacción, la invalida.
    fn fail(&mut self, kind: ErrorKind, message: &str) -> DbError {
        if self.state == SessionState::InTransaction {
            self.state = SessionState::FailedTransaction;
        }
        DbError::new(kind, message, self.state)
    }

    fn unsupported(&self, message: &str) -> DbError {
        DbError::new(ErrorKind::Unsupported, message, self.state)
    }

    fn next_state(&self, command: &Transaction) -> DbResult<SessionState> {
        use SessionState::{FailedTransaction, InTransaction, Ready};
        if self.capabilities.transactions.is_none() {
            return Err(self.unsupported("Este servidor no admite transacciones."));
        }
        match (command, self.state) {
            (Transaction::Begin, Ready) => Ok(InTransaction),
            (Transaction::Commit, InTransaction)
            | (Transaction::Rollback, InTransaction | FailedTransaction) => Ok(Ready),
            (Transaction::Savepoint(_) | Transaction::Release(_), InTransaction) => {
                Ok(InTransaction)
            }
            (Transaction::RollbackTo(_), InTransaction | FailedTransaction) => Ok(InTransaction),
            _ => Err(DbError::new(
                ErrorKind::Server,
                "Orden de transacción fuera de lugar.",
                self.state,
            )),
        }
    }
}

impl Session for MockSession {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn state(&self) -> SessionState {
        self.state
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        self.active.clone()
    }

    fn execute<'a>(
        &'a mut self,
        request: Request,
    ) -> BoxFuture<'a, DbResult<Box<dyn ResultStream + 'a>>> {
        Box::pin(async move {
            self.check_alive()?;
            if self.state == SessionState::FailedTransaction {
                return Err(self.fail(ErrorKind::Server, "La transacción falló: reviértela."));
            }
            let Some(command) = Command::parse(&request.text) else {
                let mut error = self.fail(ErrorKind::Syntax, "Orden desconocida.");
                error.position = Some(0);
                return Err(error);
            };
            if matches!(command, Command::Begin) {
                self.state = self.next_state(&Transaction::Begin)?;
            }
            let cancelled = CancellationToken::new();
            *self.active.lock() = Some((request.execution, cancelled.clone()));
            let stream: Box<dyn ResultStream + 'a> = Box::new(MockStream {
                session: self,
                cancelled,
                step: match command {
                    Command::Rows { total, extra } => Step::Start {
                        total,
                        extra,
                        table: false,
                    },
                    Command::Select { total } => Step::Start {
                        total,
                        extra: 0,
                        table: true,
                    },
                    Command::Sleep(time) => Step::Sleep(tokio::time::Instant::now() + time),
                    Command::Stuck => Step::Stuck,
                    Command::Begin => Step::Done { affected: None },
                    Command::Write { rows } => Step::Done {
                        affected: Some(rows),
                    },
                    Command::Die => Step::Die,
                },
            });
            Ok(stream)
        })
    }

    fn transaction(&mut self, command: Transaction) -> BoxFuture<'_, DbResult<SessionState>> {
        Box::pin(async move {
            self.check_alive()?;
            let next = self.next_state(&command)?;
            // Si abandonan la espera no se sabrá si la orden llegó.
            self.state = SessionState::Lost;
            sleep(self.latency).await;
            self.state = next;
            Ok(next)
        })
    }

    fn ping(&mut self) -> BoxFuture<'_, DbResult<()>> {
        Box::pin(async {
            self.check_alive()?;
            sleep(self.latency).await;
            Ok(())
        })
    }

    fn databases(&mut self) -> BoxFuture<'_, DbResult<Vec<String>>> {
        Box::pin(async {
            self.check_alive()?;
            Ok(self.databases.clone())
        })
    }

    fn list<'a>(
        &'a mut self,
        parent: &'a [String],
        cursor: Option<Cursor>,
    ) -> BoxFuture<'a, DbResult<Listing>> {
        Box::pin(async move {
            if self.listings == 0 {
                self.state = SessionState::Lost;
            }
            self.check_alive()?;
            self.listings -= 1;
            sleep(self.latency).await;
            let (container, leaf, prefix) = match self.profile {
                Profile::Relational => (ObjectKind::Schema, ObjectKind::Table, "tabla"),
                Profile::Document => (ObjectKind::Catalog, ObjectKind::Collection, "coleccion"),
            };
            if parent.is_empty() {
                let objects = vec![Object {
                    name: "principal".into(),
                    kind: container,
                }];
                return Ok(Listing {
                    objects,
                    next: None,
                    note: None,
                });
            }
            if parent != ["principal"] {
                return Ok(Listing {
                    objects: vec![],
                    next: None,
                    note: None,
                });
            }
            let start = match cursor {
                Some(Cursor(at)) => at.parse().map_err(|_| {
                    DbError::new(ErrorKind::Internal, "Cursor no válido.", self.state)
                })?,
                None => 0,
            };
            let end = (start + LIST_PAGE).min(self.tables);
            let own = self.own.iter().filter(|_| start == 0);
            let own = own.map(|(name, ..)| name.clone());
            let objects = own
                .chain((start..end).map(|i| format!("{prefix}_{i:03}")))
                .map(|name| Object { name, kind: leaf })
                .collect();
            let next = (end < self.tables).then(|| Cursor(end.to_string()));
            Ok(Listing {
                objects,
                next,
                note: None,
            })
        })
    }

    fn fields<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Field>>> {
        Box::pin(async move {
            self.check_alive()?;
            sleep(self.latency).await;
            let own = self.own.iter().find(|own| Some(&own.0) == object.last());
            if let Some((_, columns, _)) = own {
                let fields = columns.iter().map(|name| Field {
                    name: name.clone(),
                    native_type: "text".into(),
                    logical_type: LogicalType::Text,
                    inferred: false,
                });
                return Ok(fields.collect());
            }
            let inferred = self.profile == Profile::Document;
            Ok(
                [("id", LogicalType::Integer), ("nombre", LogicalType::Text)]
                    .map(|(name, logical_type)| Field {
                        name: name.into(),
                        native_type: format!("{logical_type:?}").to_lowercase(),
                        logical_type,
                        inferred,
                    })
                    .into(),
            )
        })
    }

    fn keys<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Key>>> {
        Box::pin(async move {
            self.check_alive()?;
            sleep(self.latency).await;
            let table = object
                .last()
                .filter(|_| self.profile == Profile::Relational);
            let primary = table.map(|table| Key {
                name: format!("{table}_pkey"),
                kind: KeyKind::Primary,
                definition: "(id)".into(),
            });
            let own = self.own.iter().find(|own| Some(&own.0) == table);
            let foreign = own.into_iter().flat_map(|own| &own.2).map(|key| Key {
                name: "ajena".into(),
                kind: KeyKind::Foreign,
                definition: key.clone(),
            });
            Ok(primary.into_iter().chain(foreign).collect())
        })
    }

    fn table<'a>(&'a mut self, origin: &'a [String]) -> BoxFuture<'a, DbResult<Table>> {
        Box::pin(async move {
            self.check_alive()?;
            sleep(self.latency).await;
            if origin != TABLE {
                return Err(self.unsupported("No se encuentra la tabla."));
            }
            let columns = columns(self.profile, 0, true).into_iter();
            let columns = columns.map(|column| TableColumn {
                id: column.name.clone(),
                nullable: column.name != "id",
                name: column.name,
                native_type: column.native_type,
                logical_type: column.logical_type,
                writable: true,
                numbered: false,
            });
            Ok(Table {
                path: TABLE.map(str::to_owned).into(),
                columns: columns.collect(),
                keys: vec![vec![0]],
            })
        })
    }

    fn definition<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<String>> {
        Box::pin(async move {
            self.check_alive()?;
            sleep(self.latency).await;
            match self.profile {
                Profile::Relational => Ok(format!("create table {}", object.join("."))),
                Profile::Document => Err(self.unsupported("Una colección no tiene DDL.")),
            }
        })
    }

    fn routines<'a>(&'a mut self, _: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Program>>> {
        Box::pin(async {
            self.check_alive()?;
            let routines = self.programs.iter();
            let routines = routines.filter(|program| program.kind != ProgramKind::Trigger);
            Ok(routines.cloned().collect())
        })
    }

    fn triggers<'a>(&'a mut self, _: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Program>>> {
        Box::pin(async {
            self.check_alive()?;
            let triggers = self.programs.iter();
            let triggers = triggers.filter(|program| program.kind == ProgramKind::Trigger);
            Ok(triggers.cloned().collect())
        })
    }

    fn source<'a>(
        &'a mut self,
        kind: ProgramKind,
        path: &'a [String],
    ) -> BoxFuture<'a, DbResult<String>> {
        Box::pin(async move {
            self.check_alive()?;
            Ok(format!("create {kind:?} {}", path.join(".")).to_lowercase())
        })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

enum Command {
    Rows {
        total: u64,
        extra: usize,
    },
    Sleep(Duration),
    Stuck,
    /// Filas de una tabla.
    Select {
        total: u64,
    },
    Write {
        rows: u64,
    },
    Begin,
    Die,
}

impl Command {
    fn parse(text: &str) -> Option<Self> {
        let words: Vec<_> = text.split_whitespace().collect();
        match words[..] {
            ["rows", n] => n.parse().ok().map(|total| Self::Rows { total, extra: 0 }),
            ["rows", n, extra] => match (n.parse(), extra.parse()) {
                (Ok(total), Ok(extra)) => Some(Self::Rows { total, extra }),
                _ => None,
            },
            ["sleep", ms] => ms.parse().ok().map(Duration::from_millis).map(Self::Sleep),
            ["stuck"] => Some(Self::Stuck),
            ["begin"] => Some(Self::Begin),
            ["write"] => Some(Self::Write { rows: 1 }),
            ["select", .., n] => n.parse().ok().map(|total| Self::Select { total }),
            // Un valor que la tabla no admite.
            ["insert", ..] if text.contains("imposible") => None,
            ["update" | "insert" | "delete", ..] if text.contains("principal.tabla") => {
                Some(Self::Write {
                    rows: u64::from(!text.contains("conflicto")),
                })
            }
            ["die"] => Some(Self::Die),
            _ => None,
        }
    }
}

enum Step {
    Start {
        total: u64,
        extra: usize,
        table: bool,
    },
    Rows {
        sent: u64,
        total: u64,
        extra: usize,
    },
    Sleep(tokio::time::Instant),
    Stuck,
    Die,
    Done {
        affected: Option<u64>,
    },
    Finished,
}

struct MockStream<'a> {
    session: &'a mut MockSession,
    cancelled: CancellationToken,
    step: Step,
}

impl MockStream<'_> {
    /// El estado solo avanza después de la última espera: abandonar este futuro
    /// no pierde nada.
    async fn advance(&mut self, demand: Demand) -> DbResult<StreamEvent> {
        match self.step {
            Step::Sleep(until) => {
                tokio::time::sleep_until(until).await;
                self.step = Step::Finished;
                Ok(done(None, &mut self.step))
            }
            Step::Stuck => std::future::pending().await,
            Step::Start {
                total,
                extra,
                table,
            } => {
                self.step = Step::Rows {
                    sent: 0,
                    total,
                    extra,
                };
                Ok(StreamEvent::SetStart {
                    columns: columns(self.session.profile, extra, table).into(),
                })
            }
            Step::Rows { sent, total, .. } if sent == total => {
                self.step = Step::Done { affected: None };
                Ok(StreamEvent::SetEnd { rows: total })
            }
            Step::Rows { sent, total, extra } => {
                sleep(self.session.latency).await;
                let page = build_page(self.session.profile, extra, sent, total, demand);
                self.step = Step::Rows {
                    sent: sent + page.rows() as u64,
                    total,
                    extra,
                };
                Ok(StreamEvent::Page(page))
            }
            Step::Done { affected } => Ok(done(affected, &mut self.step)),
            Step::Die => {
                self.step = Step::Finished;
                self.session.state = SessionState::Lost;
                Err(DbError::connection_lost())
            }
            Step::Finished => {
                *self.session.active.lock() = None;
                Ok(StreamEvent::Finished(self.session.state))
            }
        }
    }
}

fn done(affected: Option<u64>, step: &mut Step) -> StreamEvent {
    *step = Step::Finished;
    StreamEvent::Done {
        affected,
        duration: Duration::ZERO,
    }
}

impl ResultStream for MockStream<'_> {
    fn next(&mut self, demand: Demand) -> BoxFuture<'_, DbResult<StreamEvent>> {
        Box::pin(async move {
            let cancelled = self.cancelled.clone();
            if matches!(self.step, Step::Finished | Step::Stuck) {
                return self.advance(demand).await;
            }
            tokio::select! {
                biased;
                () = cancelled.cancelled() => {
                    self.step = Step::Finished;
                    Err(self.session.fail(ErrorKind::Cancelled, "Consulta cancelada."))
                }
                event = self.advance(demand) => event,
            }
        })
    }
}

impl Drop for MockStream<'_> {
    fn drop(&mut self) {
        *self.session.active.lock() = None;
    }
}

/// La tabla de la que lee `select`.
const TABLE: [&str; 2] = ["principal", "tabla"];

struct MockChanges;

impl ChangeSql for MockChanges {
    fn name(&self, name: &str) -> String {
        name.to_owned()
    }

    fn text(&self, text: &str) -> String {
        format!("'{text}'")
    }

    fn bytes(&self, bytes: &[u8]) -> String {
        format!("{bytes:?}")
    }

    fn has_special_numbers(&self) -> bool {
        false
    }

    fn keeps(&self, column: &TableColumn, value: &Value, _: bool) -> Option<String> {
        let value = match value {
            Value::UInt(value) => value.to_string(),
            Value::Decimal(text) => text.clone(),
            Value::Text(text) => self.text(text),
            _ => return None,
        };
        Some(format!("{} = {value}", column.name))
    }

    fn defaults(&self) -> &'static str {
        "default values"
    }
}

fn columns(profile: Profile, extra: usize, table: bool) -> Vec<Column> {
    let column = |name: &str, native: &str, logical_type| Column {
        name: name.into(),
        native_type: native.into(),
        logical_type,
        nullable: None,
        origin: table.then(|| ColumnOrigin {
            table: TABLE.map(str::to_owned).into(),
            column: name.into(),
        }),
    };
    match profile {
        Profile::Relational => {
            let mut columns = vec![
                column("id", "integer", LogicalType::Integer),
                column("nombre", "text", LogicalType::Text),
                column("importe", "numeric", LogicalType::Decimal),
            ];
            let extra =
                (0..extra).map(|i| column(&format!("extra_{i}"), "text", LogicalType::Text));
            columns.extend(extra);
            columns
        }
        Profile::Document => vec![column("documento", "document", LogicalType::Document)],
    }
}

fn row(profile: Profile, extra: usize, n: u64) -> Vec<Value> {
    let id = Value::UInt(n);
    let name = match n % 7 {
        0 => Value::Null,
        _ => Value::Text(format!("fila {n}")),
    };
    match profile {
        Profile::Relational => {
            let mut row = vec![id, name, Value::Decimal(format!("{n}.10"))];
            row.extend((0..extra).map(|i| Value::Text(format!("valor {n} {i}"))));
            row
        }
        Profile::Document => {
            let mut fields = vec![("_id".to_owned(), id), ("nombre".to_owned(), name)];
            // No todos los documentos tienen los mismos campos ni los mismos tipos.
            if n.is_multiple_of(2) {
                let tags = vec![Value::Text("a".into()), Value::UInt(n)];
                fields.push(("etiquetas".into(), Value::List(tags)));
            }
            vec![Value::Document(fields)]
        }
    }
}

fn build_page(
    profile: Profile,
    extra: usize,
    sent: u64,
    total: u64,
    demand: Demand,
) -> dbv_core::page::Page {
    let mut page = PageBuilder::new(sent, columns(profile, extra, false).len());
    for n in sent..total {
        let row = row(profile, extra, n);
        let size: usize = row.iter().map(Value::byte_size).sum();
        let full = page.rows() >= demand.max_rows || page.byte_size() + size > demand.max_bytes;
        if full && !page.is_empty() {
            break;
        }
        page.push_row(row);
    }
    page.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_failed_stage_ends_the_report() {
        let connector = MockConnector::new(Profile::Relational).failing_at(Stage::Authentication);
        let report = connector
            .test(&Target::default(), &Credentials::default())
            .await;
        assert!(!report.is_ok());
        let stages: Vec<_> = report.stages.iter().map(|(stage, _)| *stage).collect();
        assert_eq!(stages, [Stage::Network, Stage::Authentication]);
        let opened = connector
            .open(&Target::default(), &Credentials::default())
            .await;
        assert_eq!(
            opened.err().map(|error| error.kind),
            Some(ErrorKind::Connect(Stage::Authentication))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_abandoned_commit_loses_the_session() {
        let connector =
            MockConnector::new(Profile::Relational).with_latency(Duration::from_secs(1));
        let mut session = connector
            .open(&Target::default(), &Credentials::default())
            .await
            .unwrap();
        session.transaction(Transaction::Begin).await.unwrap();
        let commit = session.transaction(Transaction::Commit);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), commit)
                .await
                .is_err()
        );
        assert_eq!(session.state(), SessionState::Lost);
    }
}
