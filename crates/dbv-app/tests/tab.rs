//! Comportamiento de una pestaña contra el conector simulado.

use std::{
    io::{self, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use dbv_app::{
    arrange::{Arrangement, Sort},
    export::{self, Export, Format},
    tab::{End, Outcome, Phase, Snapshot, Tab},
};
use dbv_core::{
    capabilities::Syntax,
    connector::{
        BoxFuture, Connector, Credentials, DbResult, ObjectKind, Session, SessionState, Stage,
        Target, TestReport,
    },
    edit::ChangeSql,
    error::ErrorKind,
    export::Output,
    page::{Page, ValueRef},
    results::{
        Cell, Limits, ResultStore, Spill, SpillFactory, SpillRef, Status, StoreError, Window,
    },
};
use dbv_driver_mock::{MockConnector, Profile};
use tokio::{runtime::Handle, time::timeout};

/// Cuenta cuántas veces se abre una conexión.
struct Counting {
    inner: MockConnector,
    opened: AtomicUsize,
}

impl Connector for Counting {
    fn id(&self) -> &'static str {
        self.inner.id()
    }

    fn syntax(&self) -> Syntax {
        Syntax::default()
    }

    fn preview(&self, object: &[String], kind: ObjectKind) -> String {
        self.inner.preview(object, kind)
    }

    fn change_sql(&self) -> Option<&'static dyn ChangeSql> {
        self.inner.change_sql()
    }

    fn namespace(&self, target: &Target) -> Vec<String> {
        self.inner.namespace(target)
    }

    fn test<'a>(&'a self, t: &'a Target, c: &'a Credentials) -> BoxFuture<'a, TestReport> {
        self.inner.test(t, c)
    }

    fn open<'a>(
        &'a self,
        target: &'a Target,
        credentials: &'a Credentials,
    ) -> BoxFuture<'a, DbResult<Box<dyn Session>>> {
        self.opened.fetch_add(1, Ordering::Relaxed);
        self.inner.open(target, credentials)
    }
}

/// Disco en memoria. Si está lleno, rechaza todas las páginas.
#[derive(Clone, Copy)]
struct FakeDisk {
    full: bool,
}

struct FakeSpill(bool, Mutex<Vec<Page>>);

impl SpillFactory for FakeDisk {
    fn create(&self) -> Result<Box<dyn Spill>, StoreError> {
        Ok(Box::new(FakeSpill(self.full, Mutex::default())))
    }
}

impl Spill for FakeSpill {
    fn write(&self, page: &Page) -> Result<SpillRef, StoreError> {
        if self.0 {
            return Err(StoreError::DiskLimit);
        }
        let mut pages = self.1.lock().unwrap();
        pages.push(page.clone());
        let offset = pages.len() as u64 - 1;
        Ok(SpillRef { offset, len: 1 })
    }

    fn read(&self, at: SpillRef) -> Result<Page, StoreError> {
        Ok(self.1.lock().unwrap()[at.offset as usize].clone())
    }
}

struct Fixture {
    tab: Tab,
    connector: Arc<Counting>,
}

fn open_with(inner: MockConnector, limits: Limits, disk: FakeDisk) -> Fixture {
    let connector = Arc::new(Counting {
        inner,
        opened: AtomicUsize::new(0),
    });
    let tab = Tab::open(
        &Handle::current(),
        connector.clone(),
        Target::default(),
        Credentials::default(),
        Arc::new(ResultStore::new(limits, Box::new(disk))),
    );
    Fixture { tab, connector }
}

fn mock() -> MockConnector {
    MockConnector::new(Profile::Relational)
}

fn open() -> Fixture {
    open_with(mock(), Limits::default(), FakeDisk { full: false })
}

impl Fixture {
    fn run(&self, text: &str) {
        assert!(self.tab.run(text));
    }

    fn run_script(&self, statements: &[&str]) {
        let statements = statements.iter().map(|text| (*text).to_owned());
        assert!(self.tab.run_script("", statements.collect()));
    }

    fn opened(&self) -> usize {
        self.connector.opened.load(Ordering::Relaxed)
    }

    async fn until(&self, condition: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let mut changes = self.tab.changes();
        let found = timeout(Duration::from_secs(60), changes.wait_for(|s| condition(s))).await;
        let Ok(found) = found else {
            panic!("no llegó; fase actual: {:?}", self.tab.snapshot().phase);
        };
        found.unwrap().clone()
    }

    async fn finished(&self) -> (Snapshot, Outcome) {
        let snapshot = self
            .until(|snapshot| matches!(snapshot.phase, Phase::Finished(_)))
            .await;
        let Phase::Finished(outcome) = snapshot.phase.clone() else {
            unreachable!()
        };
        (snapshot, outcome)
    }

    async fn paused(&self) -> Snapshot {
        self.until(|snapshot| snapshot.phase == Phase::Paused).await
    }
}

fn window(snapshot: &Snapshot) -> Window {
    snapshot.results[0].view(0..1)
}

#[tokio::test(start_paused = true)]
async fn a_small_result_is_read_to_the_end() {
    let f = open();
    f.run("rows 10");
    let (snapshot, outcome) = f.finished().await;
    assert!(matches!(outcome, Outcome::Done { affected: None, .. }));
    assert_eq!(snapshot.session, Some(SessionState::Ready));
    assert_eq!(window(&snapshot).total_rows, 10);
    assert_eq!(window(&snapshot).status, Status::Complete);
}

#[tokio::test(start_paused = true)]
async fn a_large_result_is_read_as_it_is_shown() {
    let f = open();
    f.run("rows 100000");
    let first = window(&f.paused().await);
    assert!((500..5_000).contains(&first.total_rows));
    assert_eq!(first.status, Status::Paused);

    f.tab.show(0, 20_000..20_060);
    let more = f
        .until(|s| s.phase == Phase::Paused && window(s).total_rows > 20_060)
        .await;
    assert!(window(&more).total_rows < 25_000);

    f.tab.show(0, 99_000..u64::MAX);
    let (all, _) = f.finished().await;
    assert_eq!(window(&all).total_rows, 100_000);
}

#[tokio::test(start_paused = true)]
async fn cancelling_shows_at_once_and_keeps_the_session() {
    let f = open();
    f.run("sleep 600000");
    f.until(|s| s.phase == Phase::Running).await;
    f.tab.cancel();
    assert_eq!(f.tab.snapshot().phase, Phase::Cancelling);
    assert_eq!(f.finished().await.1, Outcome::Cancelled);

    f.run("rows 1");
    assert!(matches!(f.finished().await.1, Outcome::Done { .. }));
    assert_eq!(f.opened(), 1);
}

#[tokio::test(start_paused = true)]
async fn cancelling_right_after_running_is_not_lost() {
    let f = open();
    f.run("rows 1");
    f.finished().await;
    for _ in 0..50 {
        f.run("sleep 600000");
        f.tab.cancel();
        assert_eq!(f.finished().await.1, Outcome::Cancelled);
    }
    assert_eq!(f.opened(), 1);
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_paused_read_keeps_its_rows() {
    let f = open();
    f.run("rows 100000");
    let rows = window(&f.paused().await).total_rows;
    f.tab.cancel();
    let (snapshot, outcome) = f.finished().await;
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(window(&snapshot).total_rows, rows);
    assert!(matches!(window(&snapshot).status, Status::Partial(_)));
}

#[tokio::test(start_paused = true)]
async fn cancelling_while_connecting_gives_up() {
    let slow = mock().with_latency(Duration::from_secs(3600));
    let f = open_with(slow, Limits::default(), FakeDisk { full: false });
    f.run("rows 1");
    f.until(|s| s.phase == Phase::Connecting).await;
    f.tab.cancel();
    assert_eq!(f.finished().await.1, Outcome::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_ignores_the_cancel_loses_the_session() {
    let f = open();
    f.run("stuck");
    f.until(|s| s.phase == Phase::Running).await;
    f.tab.cancel();
    let (snapshot, outcome) = f.finished().await;
    assert_eq!(outcome, Outcome::Cancelled);
    assert_eq!(snapshot.session, Some(SessionState::Lost));
    assert_eq!(snapshot.notices.len(), 1);

    f.run("rows 1");
    f.finished().await;
    assert_eq!(f.opened(), 2);
}

#[tokio::test(start_paused = true)]
async fn an_error_does_not_prevent_the_next_run() {
    let f = open();
    f.run("nada");
    let (_, outcome) = f.finished().await;
    assert!(matches!(outcome, Outcome::Failed(e) if e.kind == ErrorKind::Syntax));
    f.run("write");
    let (_, outcome) = f.finished().await;
    assert!(matches!(
        outcome,
        Outcome::Done {
            affected: Some(1),
            ..
        }
    ));
    assert_eq!(f.opened(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_lost_connection_is_reopened_by_the_next_run() {
    let f = open();
    f.run("die");
    let (snapshot, outcome) = f.finished().await;
    assert!(matches!(outcome, Outcome::Failed(e) if e.kind == ErrorKind::ConnectionLost));
    assert_eq!(snapshot.session, Some(SessionState::Lost));
    f.run("rows 1");
    assert!(matches!(f.finished().await.1, Outcome::Done { .. }));
    assert_eq!(f.opened(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_failed_connection_is_reported() {
    let failing = mock().failing_at(Stage::Network);
    let f = open_with(failing, Limits::default(), FakeDisk { full: false });
    f.run("rows 1");
    let (snapshot, outcome) = f.finished().await;
    assert!(matches!(outcome, Outcome::Failed(e) if e.kind == ErrorKind::Connect(Stage::Network)));
    assert_eq!(snapshot.session, None);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_never_answers_is_given_up() {
    let slow = mock().with_latency(Duration::from_secs(3600));
    let f = open_with(slow, Limits::default(), FakeDisk { full: false });
    f.run("rows 1");
    let (_, outcome) = f.finished().await;
    assert!(matches!(outcome, Outcome::Failed(e) if e.kind == ErrorKind::Connect(Stage::Network)));
}

#[tokio::test(start_paused = true)]
async fn only_a_paused_read_can_be_replaced() {
    let f = open();
    f.run("sleep 1000");
    assert!(!f.tab.run("rows 1"));
    f.finished().await;

    f.run("rows 100000");
    f.paused().await;
    f.run("rows 3");
    let (snapshot, _) = f.finished().await;
    assert_eq!(snapshot.results.len(), 1);
    assert_eq!(window(&snapshot).total_rows, 3);
    assert_eq!(f.opened(), 1);
}

const SMALL: Limits = Limits {
    per_result: 100_000,
    total: 1_000_000,
};

#[tokio::test(start_paused = true)]
async fn rows_on_disk_come_back_when_shown() {
    let f = open_with(mock(), SMALL, FakeDisk { full: false });
    f.run("rows 20000");
    f.tab.show(0, 0..20_000);
    let (snapshot, _) = f.finished().await;
    let set = &snapshot.results[0];
    assert!(set.memory() <= SMALL.per_result);
    assert_eq!(set.view(100..101).get(100, 0), Some(Cell::Pending));

    f.tab.show(0, 100..101);
    let id = Cell::Loaded(ValueRef::UInt(100));
    f.until(|s| s.results[0].view(100..101).get(100, 0) == Some(id))
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_full_disk_stops_the_read() {
    let f = open_with(mock(), SMALL, FakeDisk { full: true });
    f.run("rows 100000");
    f.tab.show(0, 0..100_000);
    let (snapshot, outcome) = f.finished().await;
    assert!(matches!(outcome, Outcome::Stopped(_)));
    assert!(matches!(window(&snapshot).status, Status::Partial(_)));
    f.run("rows 1");
    assert!(matches!(f.finished().await.1, Outcome::Done { .. }));
}

#[tokio::test(start_paused = true)]
async fn closing_the_tab_ends_its_work() {
    for text in ["sleep 600000", "rows 100000"] {
        let f = open();
        f.run(text);
        f.until(|s| matches!(s.phase, Phase::Running | Phase::Paused))
            .await;
        drop(f.tab);
        let released = async {
            while Arc::strong_count(&f.connector) > 1 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        timeout(Duration::from_secs(1), released).await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_script_runs_in_order_and_keeps_every_result() {
    let f = open();
    f.run_script(&["write", "rows 5000", "write", "rows 100000"]);
    let snapshot = f.paused().await;
    assert_eq!(snapshot.statement, 3);
    // El resultado intermedio se leyó entero, aunque nadie lo mirara.
    assert_eq!(snapshot.results[0].view(0..1).total_rows, 5_000);
    assert_eq!(snapshot.results[0].view(0..1).status, Status::Complete);

    f.tab.show(1, 0..100_000);
    let (snapshot, outcome) = f.finished().await;
    assert_eq!(snapshot.results.len(), 2);
    assert!(matches!(
        outcome,
        Outcome::Done {
            affected: Some(2),
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn a_script_stops_at_the_first_failure() {
    let f = open();
    f.run_script(&["rows 1", "nada", "rows 2"]);
    let (snapshot, outcome) = f.finished().await;
    assert!(matches!(outcome, Outcome::Failed(e) if e.kind == ErrorKind::Syntax));
    assert_eq!((snapshot.statement, snapshot.results.len()), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_script_skips_the_rest() {
    let f = open();
    f.run_script(&["sleep 600000", "rows 1"]);
    f.until(|s| s.phase == Phase::Running).await;
    f.tab.cancel();
    let (snapshot, outcome) = f.finished().await;
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(snapshot.results.is_empty());
    f.run("rows 1");
    assert!(matches!(f.finished().await.1, Outcome::Done { .. }));
}

#[tokio::test(start_paused = true)]
async fn in_manual_mode_changes_wait_to_be_confirmed() {
    let f = open();
    assert!(!f.tab.end(End::Commit), "no hay nada que confirmar");
    f.tab.set_manual(true);
    for end in [End::Commit, End::Rollback] {
        f.run_script(&["write", "rows 3"]);
        let (snapshot, _) = f.finished().await;
        assert_eq!(snapshot.session, Some(SessionState::InTransaction));
        assert!(f.tab.end(end));
        let (snapshot, outcome) = f.finished().await;
        assert_eq!(outcome, Outcome::Ended(end));
        assert_eq!(snapshot.session, Some(SessionState::Ready));
        assert_eq!(
            window(&snapshot).total_rows,
            3,
            "se siguen viendo las filas"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_transaction_shows_while_its_first_statement_runs() {
    let f = open();
    f.tab.set_manual(true);
    f.run("sleep 600000");
    f.until(|s| s.session == Some(SessionState::InTransaction))
        .await;
    assert!(!f.tab.end(End::Commit), "la sentencia sigue en marcha");
}

#[tokio::test(start_paused = true)]
async fn leaving_manual_mode_keeps_the_open_transaction() {
    let f = open();
    f.tab.set_manual(true);
    f.run("write");
    f.finished().await;
    f.tab.set_manual(false);
    f.run("write");
    assert_eq!(
        f.finished().await.0.session,
        Some(SessionState::InTransaction)
    );
    assert!(f.tab.end(End::Commit));
    f.finished().await;
    f.run("write");
    assert_eq!(f.finished().await.0.session, Some(SessionState::Ready));
}

#[tokio::test(start_paused = true)]
async fn a_failed_transaction_can_only_be_rolled_back() {
    let f = open();
    f.tab.set_manual(true);
    f.run("nada");
    let (snapshot, _) = f.finished().await;
    assert_eq!(snapshot.session, Some(SessionState::FailedTransaction));
    assert!(!f.tab.end(End::Commit));
    assert!(f.tab.end(End::Rollback));
    assert_eq!(f.finished().await.1, Outcome::Ended(End::Rollback));
}

#[tokio::test(start_paused = true)]
async fn a_paused_read_does_not_prevent_confirming() {
    let f = open();
    f.tab.set_manual(true);
    f.run("rows 100000");
    let rows = window(&f.paused().await).total_rows;
    assert!(f.tab.end(End::Commit));
    let (snapshot, outcome) = f.finished().await;
    assert_eq!(outcome, Outcome::Ended(End::Commit));
    assert_eq!(window(&snapshot).total_rows, rows);
    assert!(matches!(window(&snapshot).status, Status::Partial(_)));
}

#[tokio::test(start_paused = true)]
async fn confirming_cannot_be_cancelled() {
    let slow = mock().with_latency(Duration::from_millis(100));
    let f = open_with(slow, Limits::default(), FakeDisk { full: false });
    f.tab.set_manual(true);
    f.run("write");
    f.finished().await;
    assert!(f.tab.end(End::Commit));
    f.until(|s| s.phase == Phase::Ending(End::Commit)).await;
    f.tab.cancel();
    assert!(!f.tab.run("rows 1"));
    assert_eq!(f.finished().await.1, Outcome::Ended(End::Commit));
}

#[tokio::test(start_paused = true)]
async fn a_server_without_transactions_says_so() {
    let documents = MockConnector::new(Profile::Document);
    let f = open_with(documents, Limits::default(), FakeDisk { full: false });
    f.tab.set_manual(true);
    f.run("write");
    let (_, outcome) = f.finished().await;
    assert!(matches!(outcome, Outcome::Failed(e) if e.kind == ErrorKind::Unsupported));
}

#[tokio::test(start_paused = true)]
async fn a_new_connection_warns_about_what_was_lost() {
    let f = open();
    f.run("die");
    f.finished().await;
    f.run("rows 1");
    assert_eq!(f.finished().await.0.notices.len(), 1);
    f.run("rows 1");
    assert!(f.finished().await.0.notices.is_empty());
}

/// Archivo en memoria. Está vacío hasta que se termina.
#[derive(Clone, Default)]
struct FakeFile {
    written: Vec<u8>,
    finished: Arc<Mutex<Option<String>>>,
}

impl Write for FakeFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.written.extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Output for FakeFile {
    fn finish(self: Box<Self>) -> io::Result<()> {
        *self.finished.lock().unwrap() = Some(String::from_utf8(self.written).unwrap());
        Ok(())
    }
}

impl FakeFile {
    fn export(&self, tab: &Tab, format: Format) -> Export {
        let file = self.clone();
        let open = move || Ok(Box::new(file) as Box<dyn Output>);
        tab.export(0, format, open).unwrap()
    }

    fn text(&self) -> String {
        self.finished.lock().unwrap().clone().unwrap_or_default()
    }
}

async fn ended(export: &Export) -> (u64, export::End) {
    let mut progress = export.progress();
    let found = progress.wait_for(|progress| progress.end.is_some());
    let found = timeout(Duration::from_secs(20), found).await;
    let progress = found.expect("no terminó").unwrap().clone();
    (progress.rows, progress.end.unwrap())
}

const WHOLE: export::End = export::End::Done { missing: None };

#[tokio::test]
async fn exporting_reads_what_was_not_shown() {
    // Con tan poca memoria, casi todo pasa por el disco.
    let f = open_with(mock(), SMALL, FakeDisk { full: false });
    f.run("rows 20000");
    assert!(window(&f.paused().await).total_rows < 20_000);
    let (csv, json) = (FakeFile::default(), FakeFile::default());
    let exports = [
        csv.export(&f.tab, Format::Csv),
        json.export(&f.tab, Format::Json),
    ];
    for export in &exports {
        assert_eq!(ended(export).await, (20_000, WHOLE));
    }
    assert_eq!(csv.text().lines().count(), 20_001);
    assert!(
        csv.text()
            .lines()
            .nth(20_000)
            .unwrap()
            .starts_with("19999,")
    );
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.text()).unwrap();
    assert_eq!((rows.len(), &rows[19_999]["id"]), (20_000, &19_999.into()));

    // Lo siguiente se vuelve a leer a medida que se muestra.
    f.run("rows 100000");
    f.paused().await;
}

#[tokio::test]
async fn rows_are_exported_as_inserts() {
    let f = open();
    let format = || Format::Sql {
        table: "copia".into(),
    };
    // Aún no se ha leído entero, así que la tabla se describe con otra conexión.
    f.run("select 1200");
    f.paused().await;
    let file = FakeFile::default();
    let export = file.export(&f.tab, format());
    assert_eq!(ended(&export).await, (1200, WHOLE));
    // La tabla está en el esquema por defecto.
    assert_eq!(export.progress().borrow().table.as_deref(), Some("tabla"));
    let text = file.text();
    let head = "insert into tabla (id, nombre, importe) values\n(0, null, 0.10),\n(1, 'fila 1'";
    assert!(text.starts_with(head), "{text}");
    assert_eq!(text.matches("insert into").count(), 3);
    assert_eq!(text.matches(";\n").count(), 3);
    assert!(text.ends_with("1199.10);\n"));

    // Sin una tabla de origen, se usa el nombre que se dio.
    f.run("rows 1");
    f.finished().await;
    let file = FakeFile::default();
    ended(&file.export(&f.tab, format())).await;
    assert!(file.text().starts_with("insert into copia ("));
}

#[tokio::test]
async fn an_interrupted_export_says_what_is_missing() {
    let f = open_with(mock(), SMALL, FakeDisk { full: true });
    f.run("rows 100000");
    f.until(|s| !s.results.is_empty()).await;
    let file = FakeFile::default();
    let (rows, end) = ended(&file.export(&f.tab, Format::Csv)).await;
    assert!(matches!(end, export::End::Done { missing: Some(_) }));
    assert!(rows > 0);
    assert_eq!(file.text().lines().count() as u64, rows + 1);
}

#[tokio::test]
async fn an_abandoned_export_leaves_no_file() {
    let f = open_with(
        mock().with_latency(Duration::from_millis(5)),
        Limits::default(),
        FakeDisk { full: false },
    );
    f.run("rows 1000000");
    f.paused().await;
    let file = FakeFile::default();
    let export = file.export(&f.tab, Format::Csv);
    let mut progress = export.progress();
    progress
        .wait_for(|progress| progress.rows > 0)
        .await
        .unwrap();
    drop(export);
    // El archivo se descarta sin terminar y se deja de leer.
    while Arc::strong_count(&file.finished) > 1 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert_eq!(file.text(), "");
    f.paused().await;
}

#[tokio::test]
async fn a_file_that_cannot_be_created_is_reported() {
    let f = open();
    f.run("rows 1");
    f.finished().await;
    let export = f
        .tab
        .export(0, Format::Csv, || Err(io::Error::other("sin permiso")))
        .unwrap();
    let (_, end) = ended(&export).await;
    assert_eq!(
        end,
        export::End::Failed("No se pudo exportar: sin permiso".into())
    );
    assert!(
        f.tab
            .export(1, Format::Csv, || Err(io::Error::other("")))
            .is_none()
    );
}

#[tokio::test]
async fn rows_are_sorted_and_filtered_without_reading_more() {
    let f = open_with(mock(), SMALL, FakeDisk { full: false });
    f.run("rows 20000");
    let read = window(&f.paused().await).total_rows;
    let set = f.tab.snapshot().results[0].clone();
    let mut arrangement = Arrangement {
        sort: Some(Sort {
            column: 0,
            descending: true,
        }),
        filter: "FILA 10".into(),
    };
    let arranged = f
        .tab
        .arrange(set.clone(), arrangement.clone())
        .await
        .unwrap();
    assert_eq!(arranged.scanned, read);
    assert!(arranged.rows.is_sorted_by(|a, b| a > b));
    assert!(arranged.rows.contains(&10) && arranged.rows.contains(&100));
    assert!(!arranged.rows.contains(&20));

    // Con el resto leído, y casi todo en disco, se miran todas.
    let reading = f.tab.read_all();
    f.finished().await;
    drop(reading);
    arrangement.filter.clear();
    let arranged = f.tab.arrange(set.clone(), arrangement).await.unwrap();
    assert_eq!((arranged.scanned, arranged.rows.len()), (20_000, 20_000));
    assert_eq!(arranged.rows[0], 19_999);

    let rows: Arc<[u32]> = [150, 9_000, 15_000].into();
    f.tab.show_scattered(0, rows.clone());
    f.until(|s| {
        let set = &s.results[0];
        let here = |row: &u32| {
            set.view(u64::from(*row)..u64::from(*row) + 1)
                .missing
                .is_empty()
        };
        rows.iter().all(here)
    })
    .await;
}

fn changes(statements: &[&str]) -> Vec<String> {
    statements.iter().map(|text| (*text).to_owned()).collect()
}

#[tokio::test]
async fn changes_are_applied_together_and_keep_the_rows() {
    let f = open();
    f.run("select * from tabla 20");
    f.finished().await;
    assert_eq!(f.tab.snapshot().sources, [0]);
    assert!(f.tab.apply(changes(&[
        "update principal.tabla a",
        "delete principal.tabla b"
    ])));
    let (done, _) = f.finished().await;
    let applied = matches!(
        done.phase,
        Phase::Finished(Outcome::Applied { changes: 2, .. })
    );
    assert!(applied, "{:?}", done.phase);
    assert_eq!(done.session, Some(SessionState::Ready));
    assert_eq!(done.results.len(), 1);
}

#[tokio::test]
async fn a_conflict_undoes_every_change() {
    let f = open();
    f.run("write");
    f.finished().await;
    f.tab.apply(changes(&[
        "update principal.tabla a",
        "update principal.tabla conflicto",
    ]));
    let (done, _) = f.finished().await;
    let conflict = Outcome::Conflict { statement: 1 };
    assert_eq!(done.phase, Phase::Finished(conflict.clone()));
    assert_eq!(done.session, Some(SessionState::Ready));
    // Una transacción ya abierta sigue como estaba.
    f.run("begin");
    f.finished().await;
    f.tab.apply(changes(&["update principal.tabla conflicto"]));
    let (done, _) = f.finished().await;
    assert_eq!(
        done.phase,
        Phase::Finished(Outcome::Conflict { statement: 0 })
    );
    assert_eq!(done.session, Some(SessionState::InTransaction));
    // También si la invalida un error.
    f.tab.apply(changes(&["update principal.tabla a", "nada"]));
    let (done, _) = f.finished().await;
    assert!(matches!(done.phase, Phase::Finished(Outcome::Failed(_))));
    assert_eq!(
        (done.statement, done.session),
        (1, Some(SessionState::InTransaction))
    );
}

#[tokio::test]
async fn without_transactions_the_first_changes_are_kept() {
    let documents = MockConnector::new(Profile::Document);
    let f = open_with(documents, Limits::default(), FakeDisk { full: false });
    f.tab.apply(changes(&[
        "update principal.tabla a",
        "update principal.tabla conflicto",
        "update principal.tabla b",
    ]));
    let (done, _) = f.finished().await;
    assert_eq!(
        done.phase,
        Phase::Finished(Outcome::Conflict { statement: 1 })
    );
    assert_eq!((done.kept, done.is_atomic()), (1, false));
    f.tab.apply(changes(&["update principal.tabla b"]));
    let (done, _) = f.finished().await;
    assert!(matches!(
        done.phase,
        Phase::Finished(Outcome::Applied { changes: 1, .. })
    ));
    assert_eq!(done.kept, 0);
    // En modo manual se espera poder revertirlos.
    f.tab.set_manual(true);
    f.tab.apply(changes(&["update principal.tabla b"]));
    let (done, _) = f.finished().await;
    assert!(matches!(done.phase, Phase::Finished(Outcome::Failed(_))));
}

#[tokio::test]
async fn in_manual_mode_changes_wait_for_the_user() {
    let f = open();
    f.tab.set_manual(true);
    f.tab.apply(changes(&["update principal.tabla a"]));
    let (done, _) = f.finished().await;
    assert!(matches!(
        done.phase,
        Phase::Finished(Outcome::Applied { .. })
    ));
    assert_eq!(done.session, Some(SessionState::InTransaction));
}

#[tokio::test]
async fn cancelled_changes_are_undone() {
    let f = open();
    f.tab
        .apply(changes(&["update principal.tabla a", "sleep 600000"]));
    f.until(|snapshot| snapshot.statement == 1).await;
    f.tab.cancel();
    let (done, _) = f.finished().await;
    assert_eq!(done.phase, Phase::Finished(Outcome::Cancelled));
    assert_eq!(done.session, Some(SessionState::Ready));
}

#[tokio::test]
async fn a_table_is_described_without_stopping_the_reading() {
    let f = open();
    let origin = || vec!["principal".to_owned(), "tabla".to_owned()];
    f.run("select * from tabla 20");
    f.finished().await;
    assert_eq!(f.tab.table(origin()).await.unwrap().keys, [[0]]);
    assert_eq!(f.opened(), 1);
    f.run("select * from tabla 100000");
    f.until(|snapshot| snapshot.phase == Phase::Paused).await;
    assert_eq!(f.tab.table(origin()).await.unwrap().keys, [[0]]);
    assert_eq!(f.opened(), 2);
    assert_eq!(f.tab.snapshot().phase, Phase::Paused);
    assert!(f.tab.table(vec!["otra".into()]).await.is_err());
}
