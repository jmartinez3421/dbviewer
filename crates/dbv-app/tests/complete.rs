//! Sugerencias contra el conector simulado.

use std::{sync::Arc, time::Duration};

use dbv_app::{complete::Completer, explorer::Explorer};
use dbv_core::connector::{Credentials, Stage, Target};
use dbv_driver_mock::{MockConnector, Profile};
use tokio::{runtime::Handle, time::Instant};

fn open(connector: MockConnector) -> (Explorer, Completer) {
    let explorer = Explorer::open(
        &Handle::current(),
        Arc::new(connector),
        Target::default(),
        Credentials::default(),
    );
    let completer = explorer.completer();
    (explorer, completer)
}

/// Sugerencias en `|`, y dónde empieza la palabra.
async fn labels(completer: &Completer, text: &str) -> (usize, Vec<String>) {
    let cursor = text.find('|').unwrap();
    let found = completer.suggest(text.replacen('|', "", 1), cursor).await;
    let labels = found.items.into_iter().map(|item| item.label).collect();
    (found.start, labels)
}

#[tokio::test(start_paused = true)]
async fn names_come_from_the_database() {
    let (_explorer, completer) = open(MockConnector::new(Profile::Relational));
    let (start, tables) = labels(&completer, "select * from tabla_00|").await;
    assert_eq!(start, 14);
    assert_eq!(tables.len(), 10);
    assert_eq!(tables[3], "tabla_003");
    // Sin esquema, con él, y por su alias.
    for text in [
        "select n| from tabla_003",
        "select n| from principal.TABLA_003",
        "select * from tabla_003 x where x.n|",
        "select tabla_003.n| from tabla_003",
    ] {
        assert_eq!(labels(&completer, text).await.1[0], "nombre", "{text}");
    }
    let (_, tables) = labels(&completer, "select * from principal.tabla_2|").await;
    assert!(tables.contains(&"tabla_249".to_owned()));
    let (_, members) = labels(&completer, "select * from tabla_003 x where x.|").await;
    assert_eq!(members, ["id", "nombre"]);
}

#[tokio::test(start_paused = true)]
async fn words_are_suggested_until_they_are_complete() {
    let (_explorer, completer) = open(MockConnector::new(Profile::Relational));
    assert_eq!(labels(&completer, "sele|").await.1, ["select"]);
    assert_eq!(labels(&completer, "SELE|").await.1, ["SELECT"]);
    assert!(labels(&completer, "select|").await.1.is_empty());
    assert!(labels(&completer, "select 'sele|'").await.1.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_server_that_fails_does_not_block_writing() {
    let broken = MockConnector::new(Profile::Relational).failing_at(Stage::Network);
    let (_explorer, completer) = open(broken);
    let start = Instant::now();
    assert!(labels(&completer, "select * from t|").await.1.is_empty());
    assert!(start.elapsed() < Duration::from_secs(5));
    let (_, words) = labels(&completer, "select * from t whe|").await;
    assert_eq!(words, ["when", "where"]);
}

#[tokio::test(start_paused = true)]
async fn what_is_read_to_suggest_is_not_opened_in_the_tree() {
    let (explorer, completer) = open(MockConnector::new(Profile::Relational));
    labels(&completer, "select n| from tabla_003").await;
    assert_eq!(explorer.rows().len(), 1);
}
