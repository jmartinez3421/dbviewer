//! Suite que todo conector debe superar.
//!
//! Cada conector la ejecuta desde sus pruebas con un [`Harness`] que describe cómo
//! provocar cada situación en su motor. Las comprobaciones se adaptan a las
//! capacidades declaradas y fallan con un `panic`, como cualquier prueba.

use std::{collections::HashSet, time::Duration};

use dbv_core::{
    capabilities::Cancellation,
    connector::{
        CancelOutcome, Connector, Credentials, Demand, ExecutionId, Request, ResultStream, Session,
        SessionState, StreamEvent, Target, Transaction,
    },
    error::{DbError, ErrorKind},
    page::Page,
};
use tokio::time::timeout;

/// Ninguna comprobación puede quedarse colgada.
const LIMIT: Duration = Duration::from_secs(30);

pub struct Harness {
    pub connector: Box<dyn Connector>,
    pub target: Target,
    pub credentials: Credentials,
    pub queries: Queries,
}

/// Peticiones propias del motor para provocar cada situación.
pub struct Queries {
    /// Devuelve exactamente N filas en un solo conjunto.
    pub rows: fn(u64) -> String,
    /// Tarda al menos un minuto en producir su primer resultado.
    pub slow: String,
    /// Contiene un error de sintaxis.
    pub invalid: String,
    /// Hace que el servidor corte esta conexión.
    pub lose_connection: String,
}

/// Ejecuta todas las comprobaciones, cada una con una sesión nueva.
pub async fn run(harness: &Harness) {
    test_reports_every_stage(harness).await;
    streams_all_rows_in_order(harness).await;
    empty_results_still_have_columns(harness).await;
    pages_respect_the_demand(harness).await;
    abandoned_reads_lose_no_rows(harness).await;
    dropped_streams_leave_the_session_usable(harness).await;
    sql_errors_leave_the_session_usable(harness).await;
    transactions_follow_the_declared_capabilities(harness).await;
    running_queries_can_be_cancelled(harness).await;
    late_cancellation_does_not_hit_the_next_query(harness).await;
    a_lost_connection_is_reported_and_final(harness).await;
    listings_page_without_duplicates(harness).await;
}

pub async fn test_reports_every_stage(h: &Harness) {
    let report = within(h.connector.test(&h.target, &h.credentials)).await;
    assert!(report.is_ok(), "la prueba de conexión falló: {report:?}");
    assert!(
        report.stages.is_sorted_by(|a, b| a.0 < b.0),
        "etapas desordenadas: {report:?}"
    );
}

pub async fn streams_all_rows_in_order(h: &Harness) {
    let mut session = open(h).await;
    let text = (h.queries.rows)(2_500);
    let read = read_all(&mut *session, 1, text, Demand::default()).await;
    assert_eq!(read.unwrap().rows, 2_500);
    assert_eq!(session.state(), SessionState::Ready);
    within(session.close()).await;
}

pub async fn empty_results_still_have_columns(h: &Harness) {
    let mut session = open(h).await;
    let read = read_all(&mut *session, 1, (h.queries.rows)(0), Demand::default())
        .await
        .unwrap();
    assert_eq!(read.rows, 0);
    assert!(read.columns > 0, "un resultado vacío perdió sus columnas");
}

pub async fn pages_respect_the_demand(h: &Harness) {
    let mut session = open(h).await;
    let few_rows = Demand {
        max_rows: 7,
        ..Demand::default()
    };
    let read = read_all(&mut *session, 1, (h.queries.rows)(50), few_rows).await;
    assert!(read.unwrap().largest_page <= 7, "página con filas de más");

    let few_bytes = Demand {
        max_bytes: 1,
        ..Demand::default()
    };
    let read = read_all(&mut *session, 2, (h.queries.rows)(5), few_bytes)
        .await
        .unwrap();
    assert_eq!((read.rows, read.largest_page), (5, 1));
}

/// Abandona cada lectura tras un solo sondeo y comprueba que no falta ninguna fila.
pub async fn abandoned_reads_lose_no_rows(h: &Harness) {
    let mut session = open(h).await;
    let demand = Demand {
        max_rows: 10,
        ..Demand::default()
    };
    let mut stream = execute(&mut *session, 1, (h.queries.rows)(200))
        .await
        .unwrap();
    let mut read = Read::default();
    loop {
        let event = match timeout(Duration::ZERO, stream.next(demand)).await {
            Ok(event) => event,
            Err(_) => within(stream.next(demand)).await,
        };
        if read.accept(event.unwrap()) {
            break;
        }
    }
    assert_eq!(read.rows, 200);
}

pub async fn dropped_streams_leave_the_session_usable(h: &Harness) {
    let mut session = open(h).await;
    {
        let mut stream = execute(&mut *session, 1, (h.queries.rows)(5_000))
            .await
            .unwrap();
        while !matches!(next(&mut *stream).await.unwrap(), StreamEvent::Page(_)) {}
    }
    assert_usable(&mut *session, 2, h).await;
}

pub async fn sql_errors_leave_the_session_usable(h: &Harness) {
    let mut session = open(h).await;
    let error = run_to_error(&mut *session, 1, h.queries.invalid.clone()).await;
    assert_eq!(error.kind, ErrorKind::Syntax, "{error:?}");
    assert_eq!(error.session, session.state());
    assert_usable(&mut *session, 2, h).await;
}

pub async fn transactions_follow_the_declared_capabilities(h: &Harness) {
    let mut session = open(h).await;
    let Some(transactions) = session.capabilities().transactions else {
        let error = within(session.transaction(Transaction::Begin))
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
        return assert_usable(&mut *session, 1, h).await;
    };
    for end in [Transaction::Commit, Transaction::Rollback] {
        assert_eq!(
            within(session.transaction(Transaction::Begin)).await,
            Ok(SessionState::InTransaction)
        );
        let read = read_all(&mut *session, 1, (h.queries.rows)(3), Demand::default()).await;
        assert_eq!(read.unwrap().state, SessionState::InTransaction);
        assert_eq!(
            within(session.transaction(end)).await,
            Ok(SessionState::Ready)
        );
    }

    within(session.transaction(Transaction::Begin))
        .await
        .unwrap();
    let error = run_to_error(&mut *session, 2, h.queries.invalid.clone()).await;
    let expected = if transactions.error_aborts {
        SessionState::FailedTransaction
    } else {
        SessionState::InTransaction
    };
    assert_eq!((error.session, session.state()), (expected, expected));
    if transactions.error_aborts {
        // Algunos servidores la revierten y dicen que fue bien.
        let commit = within(session.transaction(Transaction::Commit)).await;
        assert_eq!(commit.unwrap_err().session, expected);
    }
    within(session.transaction(Transaction::Rollback))
        .await
        .unwrap();
    assert_usable(&mut *session, 3, h).await;
}

pub async fn running_queries_can_be_cancelled(h: &Harness) {
    let mut session = open(h).await;
    let canceller = session.canceller();
    let id = ExecutionId(1);
    if session.capabilities().cancellation == Cancellation::ByClosing {
        let outcome = within(canceller.cancel(id)).await;
        assert_eq!(outcome, Ok(CancelOutcome::Unsupported));
        return;
    }
    let running = run_to_error(&mut *session, id.0, h.queries.slow.clone());
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        within(canceller.cancel(id)).await
    };
    let (error, outcome) = tokio::join!(running, cancel);
    assert_eq!(outcome, Ok(CancelOutcome::Accepted));
    assert_eq!(error.kind, ErrorKind::Cancelled, "{error:?}");
    assert_usable(&mut *session, 2, h).await;
}

pub async fn late_cancellation_does_not_hit_the_next_query(h: &Harness) {
    let mut session = open(h).await;
    let canceller = session.canceller();
    assert_usable(&mut *session, 1, h).await;
    if session.capabilities().cancellation == Cancellation::OnServer {
        let outcome = within(canceller.cancel(ExecutionId(1))).await;
        assert_eq!(outcome, Ok(CancelOutcome::AlreadyFinished));
    }

    let mut stream = execute(&mut *session, 2, (h.queries.rows)(1_000))
        .await
        .unwrap();
    within(canceller.cancel(ExecutionId(1))).await.unwrap();
    let mut read = Read::default();
    while !read.accept(next(&mut *stream).await.unwrap()) {}
    assert_eq!(read.rows, 1_000);
}

pub async fn a_lost_connection_is_reported_and_final(h: &Harness) {
    let mut session = open(h).await;
    let error = run_to_error(&mut *session, 1, h.queries.lose_connection.clone()).await;
    assert_eq!(error.kind, ErrorKind::ConnectionLost, "{error:?}");
    assert_eq!(session.state(), SessionState::Lost);
    let error = within(session.ping()).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::ConnectionLost);
    let error = run_to_error(&mut *session, 2, (h.queries.rows)(1)).await;
    assert_eq!(error.kind, ErrorKind::ConnectionLost);
}

pub async fn listings_page_without_duplicates(h: &Harness) {
    let mut session = open(h).await;
    let root = within(session.list(&[], None)).await.unwrap();
    assert!(!root.objects.is_empty(), "la raíz no contiene nada");
    for container in root.objects {
        let path = [container.name];
        let mut seen = HashSet::new();
        let mut cursor = None;
        loop {
            let page = within(session.list(&path, cursor)).await.unwrap();
            for object in page.objects {
                let key = (object.name, format!("{:?}", object.kind));
                assert!(seen.insert(key), "objeto repetido en {path:?}");
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
    }
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(LIMIT, future)
        .await
        .expect("la operación no terminó a tiempo")
}

async fn open(h: &Harness) -> Box<dyn Session> {
    let session = within(h.connector.open(&h.target, &h.credentials))
        .await
        .expect("no se pudo abrir la sesión");
    assert_eq!(session.state(), SessionState::Ready);
    session
}

async fn execute(
    session: &mut dyn Session,
    id: u64,
    text: String,
) -> Result<Box<dyn ResultStream + '_>, DbError> {
    let execution = ExecutionId(id);
    within(session.execute(Request { execution, text })).await
}

async fn next(stream: &mut dyn ResultStream) -> Result<StreamEvent, DbError> {
    within(stream.next(Demand::default())).await
}

async fn run_to_error(session: &mut dyn Session, id: u64, text: String) -> DbError {
    let mut stream = match execute(session, id, text).await {
        Ok(stream) => stream,
        Err(error) => return error,
    };
    loop {
        match next(&mut *stream).await {
            Ok(StreamEvent::Finished(_)) => panic!("terminó sin el error esperado"),
            Ok(_) => {}
            Err(error) => {
                let after = next(&mut *stream).await;
                assert_eq!(after, Ok(StreamEvent::Finished(error.session)));
                return error;
            }
        }
    }
}

async fn read_all(
    session: &mut dyn Session,
    id: u64,
    text: String,
    demand: Demand,
) -> Result<Read, DbError> {
    let mut stream = execute(session, id, text).await?;
    let mut read = Read::default();
    while !read.accept(within(stream.next(demand)).await?) {}
    Ok(read)
}

async fn assert_usable(session: &mut dyn Session, id: u64, h: &Harness) {
    let read = read_all(session, id, (h.queries.rows)(3), Demand::default()).await;
    assert_eq!(read.unwrap().rows, 3, "la sesión no quedó utilizable");
}

/// Consume eventos y comprueba su orden y que las páginas sean contiguas.
struct Read {
    phase: Phase,
    rows: u64,
    columns: usize,
    largest_page: usize,
    state: SessionState,
}

#[derive(Debug, PartialEq)]
enum Phase {
    Before,
    InSet,
    AfterSet,
    Done,
}

impl Default for Read {
    fn default() -> Self {
        Self {
            phase: Phase::Before,
            rows: 0,
            columns: 0,
            largest_page: 0,
            state: SessionState::Lost,
        }
    }
}

impl Read {
    /// Devuelve `true` al terminar.
    fn accept(&mut self, event: StreamEvent) -> bool {
        match (&self.phase, event) {
            (_, StreamEvent::Notice(_)) => {}
            (Phase::Before, StreamEvent::SetStart { columns }) => {
                self.columns = columns.len();
                self.phase = Phase::InSet;
            }
            (Phase::InSet, StreamEvent::Page(page)) => self.accept_page(&page),
            (Phase::InSet, StreamEvent::SetEnd { rows }) => {
                assert_eq!(rows, self.rows, "el total no coincide con las páginas");
                self.phase = Phase::AfterSet;
            }
            (Phase::AfterSet, StreamEvent::Done { .. }) => self.phase = Phase::Done,
            (Phase::Done, StreamEvent::Finished(state)) => {
                self.state = state;
                return true;
            }
            (phase, event) => panic!("evento fuera de orden tras {phase:?}: {event:?}"),
        }
        false
    }

    fn accept_page(&mut self, page: &Page) {
        assert_eq!(page.first_row(), self.rows, "páginas no contiguas");
        assert_eq!(page.columns(), self.columns);
        assert!(page.rows() > 0, "página vacía");
        self.rows += page.rows() as u64;
        self.largest_page = self.largest_page.max(page.rows());
    }
}
