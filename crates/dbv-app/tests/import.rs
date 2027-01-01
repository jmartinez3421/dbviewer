//! Importaciones contra el conector simulado.

use std::{
    io::Read,
    sync::{Arc, Mutex},
    time::Duration,
};

use dbv_app::import::{End, Import, Importer, Rows};
use dbv_core::connector::{Credentials, Target};
use dbv_driver_mock::{MockConnector, Profile};
use tokio::{runtime::Handle, time::timeout};

fn importer() -> Importer {
    let connector = Arc::new(MockConnector::new(Profile::Relational));
    let (target, credentials) = (Target::default(), Credentials::default());
    Importer::new(&Handle::current(), connector, target, credentials).unwrap()
}

/// Un archivo cuyo contenido puede cambiar.
fn file(text: &str) -> (Arc<Mutex<String>>, dbv_app::import::Open) {
    let content = Arc::new(Mutex::new(text.to_owned()));
    let shared = content.clone();
    let open = move || {
        let text = shared.lock().unwrap().clone().into_bytes();
        Ok(Box::new(std::io::Cursor::new(text)) as Box<dyn Read + Send>)
    };
    (content, Arc::new(open))
}

async fn rows(importer: &Importer, open: dbv_app::import::Open) -> Rows {
    let path = ["principal", "tabla"].map(str::to_owned);
    let table = importer.table(path.into()).await.unwrap();
    let sheet = importer.sheet(open.clone(), None).await.unwrap();
    Rows {
        open,
        places: sheet.matches(&table.columns),
        sheet: Arc::new(sheet),
        table: Arc::new(table),
    }
}

async fn ended(import: &Import) -> (u64, End) {
    let mut progress = import.progress();
    let found = progress.wait_for(|progress| progress.end.is_some());
    let found = timeout(Duration::from_secs(20), found).await;
    let progress = found.expect("no terminó").unwrap().clone();
    (progress.done, progress.end.unwrap())
}

fn csv(rows: usize, broken: Option<usize>) -> String {
    let row = |n| match Some(n) == broken {
        true => format!("{n},imposible\n"),
        false => format!("{n},fila\n"),
    };
    let rows: String = (0..rows).map(row).collect();
    format!("id,nombre\n{rows}")
}

#[tokio::test]
async fn every_row_is_sent() {
    let importer = importer();
    let rows = rows(&importer, file(&csv(1_234, None)).1).await;
    assert_eq!(ended(&importer.load(rows)).await, (1_234, End::Done));
}

#[tokio::test]
async fn the_row_that_fails_is_found() {
    let importer = importer();
    for broken in [0, 499, 500, 777, 1_233] {
        let rows = rows(&importer, file(&csv(1_234, Some(broken))).1).await;
        let (_, end) = ended(&importer.load(rows)).await;
        let line = broken + 2;
        let message = format!("Línea {line}: Orden desconocida. No se ha importado nada.");
        assert_eq!(end, End::Failed(message));
    }
}

#[tokio::test]
async fn a_value_that_does_not_fit_stops_everything() {
    let importer = importer();
    let text = csv(1_000, None) + "uno,a\n";
    let rows = rows(&importer, file(&text).1).await;
    let (_, end) = ended(&importer.load(rows)).await;
    let message = "Línea 1002: «id» necesita un número entero. No se ha importado nada.";
    assert_eq!(end, End::Failed(message.into()));
}

#[tokio::test]
async fn a_file_that_changed_is_not_imported() {
    let importer = importer();
    let (content, open) = file(&csv(10, None));
    let rows = rows(&importer, open).await;
    *content.lock().unwrap() = csv(9, None);
    let (_, end) = ended(&importer.load(rows)).await;
    assert!(matches!(end, End::Failed(message) if message.contains("ha cambiado")));
}

#[tokio::test]
async fn a_script_runs_whole_or_says_what_was_kept() {
    let importer = importer();
    let run = async |text: &str| {
        let script = importer.script(file(text).1).await.unwrap();
        ended(&importer.run(Arc::new(script))).await
    };
    assert_eq!(run("write; rows 3; write").await, (3, End::Done));
    let (done, end) = run("write;\n\nnada;\nwrite").await;
    let message = "Línea 3: Orden desconocida. No se ha importado nada.";
    assert_eq!((done, end), (1, End::Failed(message.into())));
    let (_, end) = run("begin; write").await;
    assert!(matches!(end, End::Failed(message) if message.contains("no la confirma")));
    let (_, end) = run("begin;\nnada").await;
    assert!(matches!(end, End::Failed(message) if message.contains("Lo anterior")));
}

#[tokio::test]
async fn cancelling_keeps_nothing() {
    let importer = importer();
    let script = importer
        .script(file("write; sleep 600000").1)
        .await
        .unwrap();
    let import = importer.run(Arc::new(script));
    let mut progress = import.progress();
    progress
        .wait_for(|progress| progress.done == 1)
        .await
        .unwrap();
    import.cancel();
    assert_eq!(ended(&import).await, (1, End::Cancelled { partial: false }));
}
