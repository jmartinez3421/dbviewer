//! Sugerencias contra el conector simulado.

use std::{sync::Arc, time::Duration};

use dbv_app::{complete::Completer, explorer::Explorer};
use dbv_core::{
    capabilities::Syntax,
    connector::{Credentials, Stage, Target},
};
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

fn shop(syntax: Syntax) -> MockConnector {
    MockConnector::new(Profile::Relational)
        .with_syntax(syntax)
        .with_tables(3)
        .with_table("Clientes", &["Id", "Nombre", "email"], &[])
        .with_table(
            "pedidos",
            &["id", "cliente_id", "total"],
            &["(cliente_id) REFERENCES \"Clientes\" (\"Id\")"],
        )
}

/// El texto tras aceptar la primera sugerencia en `|`.
async fn accept(completer: &Completer, text: &str) -> String {
    let cursor = text.find('|').unwrap();
    let text = text.replacen('|', "", 1);
    let found = completer.suggest(text.clone(), cursor).await;
    let Some(first) = found.items.first() else {
        return String::new();
    };
    let (before, after) = first
        .text
        .split_at(first.cursor.unwrap_or(first.text.len()));
    let (start, end) = (&text[..found.start], &text[found.end..]);
    format!("{start}{before}|{after}{end}")
}

#[tokio::test(start_paused = true)]
async fn what_is_accepted_is_ready_to_run() {
    let (_explorer, completer) = open(shop(Syntax::POSTGRES));
    for (text, expected) in [
        // Las comillas se ponen solas, y las que ya hay se aprovechan.
        ("select * from cli|", "select * from \"Clientes\"|"),
        ("select * from Clientes|", "select * from \"Clientes\"|"),
        ("select * from \"cli|\"", "select * from \"Clientes\"|"),
        (
            "select * from \"ped| where a",
            "select * from \"pedidos\"| where a",
        ),
        (
            "select c.nom| from \"Clientes\" c",
            "select c.\"Nombre\"| from \"Clientes\" c",
        ),
        // No hace falta escribir todas las letras.
        (
            "select cid| from pedidos",
            "select cliente_id| from pedidos",
        ),
        (
            "select coale| from pedidos",
            "select coalesce(|) from pedidos",
        ),
        (
            "select coale|(a) from pedidos",
            "select coalesce|(a) from pedidos",
        ),
        ("select gen_r|", "select gen_random_uuid()|"),
        (
            "select total::nume| from pedidos",
            "select total::numeric| from pedidos",
        ),
        // Las claves ajenas dicen cómo se unen las tablas, en los dos sentidos.
        (
            "select * from pedidos p join |",
            "select * from pedidos p join \"Clientes\" c on c.\"Id\" = p.cliente_id|",
        ),
        (
            "select * from pedidos p join Cli|",
            "select * from pedidos p join \"Clientes\" c on c.\"Id\" = p.cliente_id|",
        ),
        (
            "select * from \"Clientes\" join ped|",
            "select * from \"Clientes\" join pedidos on pedidos.cliente_id = \"Clientes\".\"Id\"|",
        ),
        (
            "select * from \"Clientes\" c join pedidos p on |",
            "select * from \"Clientes\" c join pedidos p on p.cliente_id = c.\"Id\"|",
        ),
        // La que está en dos tablas se escribe con la suya.
        (
            "select i| from pedidos a, pedidos b",
            "select a.id| from pedidos a, pedidos b",
        ),
    ] {
        assert_eq!(accept(&completer, text).await, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn a_star_becomes_its_columns() {
    let (_explorer, completer) = open(shop(Syntax::POSTGRES));
    for (text, expected) in [
        ("select |* from \"Clientes\"", "\"Id\", \"Nombre\", email"),
        ("select p.*| from pedidos p", "p.id, p.cliente_id, p.total"),
        (
            "select 1, * |from pedidos p join \"Clientes\" c on true",
            "",
        ),
        ("select count(|*) from pedidos", ""),
        ("select id |* 2 from pedidos", ""),
        ("select |* from otra", ""),
        ("select |* from pedidos, generate_series(1, 2) g", ""),
    ] {
        let at = text.find('|').unwrap();
        let change = completer.expand(text.replacen('|', "", 1), at).await;
        let change = change.map_or(String::new(), |change| change.text);
        assert_eq!(change, expected, "{text}");
    }
}

#[tokio::test(start_paused = true)]
async fn names_are_explained() {
    let (_explorer, completer) = open(shop(Syntax::POSTGRES));
    for (text, title, columns) in [
        ("select to|tal from pedidos", "pedidos.total: text", 0),
        ("select * from ped|idos", "principal.pedidos", 3),
        ("select p.total from pedidos |p", "principal.pedidos", 3),
        ("select |p.total from pedidos p", "principal.pedidos", 3),
        ("select rou|nd(1, 2)", "round(número, decimales)", 0),
        ("sel|ect 1", "", 0),
    ] {
        let at = text.find('|').unwrap();
        let found = completer.describe(text.replacen('|', "", 1), at).await;
        let found = found.map_or((String::new(), 0), |it| (it.title, it.columns.len()));
        assert_eq!(found, (title.to_owned(), columns), "{text}");
    }
}
