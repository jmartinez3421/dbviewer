//! El editor con el lenguaje de MongoDB, contra el conector simulado.

use std::sync::Arc;

use dbv_app::{
    complete::{Completer, Suggestion},
    explorer::Explorer,
};
use dbv_core::{
    capabilities::Syntax,
    connector::{Credentials, Target},
};
use dbv_driver_mock::{MockConnector, Profile};
use dbv_sql::check::Severity;
use tokio::runtime::Handle;

fn open() -> (Explorer, Completer) {
    let connector = MockConnector::new(Profile::Document)
        .with_syntax(Syntax::MONGODB)
        .with_table(
            "ventas",
            &["_id", "cliente", "cliente.ciudad", "con espacio"],
            &[],
        )
        .with_table("ventas.2026", &["_id"], &[])
        .with_table("stats", &["_id"], &[]);
    let explorer = Explorer::open(
        &Handle::current(),
        Arc::new(connector),
        Target::default(),
        Credentials::default(),
    );
    let completer = explorer.completer();
    (explorer, completer)
}

async fn suggest(completer: &Completer, text: &str) -> Vec<Suggestion> {
    let cursor = text.find('|').unwrap();
    let text = text.replacen('|', "", 1);
    completer.suggest(text, cursor).await.items
}

/// El texto que queda al aceptar la sugerencia `label`, con el cursor marcado.
async fn accept(completer: &Completer, text: &str, label: &str) -> String {
    let cursor = text.find('|').unwrap();
    let text = text.replacen('|', "", 1);
    let found = completer.suggest(text.clone(), cursor).await;
    let chosen = found.items.iter().find(|item| item.label == label);
    let chosen = chosen.unwrap_or_else(|| panic!("{text}: falta {label} en {found:?}"));
    let mut written = chosen.text.clone();
    written.insert(chosen.cursor.unwrap_or(written.len()), '|');
    format!("{}{written}{}", &text[..found.start], &text[found.end..])
}

#[tokio::test(start_paused = true)]
async fn suggestions_are_written_as_the_language_needs() {
    let (_explorer, completer) = open();
    for (text, label, expected) in [
        ("sh|", "show dbs", "show dbs|"),
        ("use pri|", "principal", "use principal|"),
        ("db.ven|", "ventas", "db.ventas|"),
        ("db.sta|", "stats", "db.getCollection(\"stats\")|"),
        ("db.ventas.fin|", "find", "db.ventas.find({|})"),
        ("db.ventas.aggr|", "aggregate", "db.ventas.aggregate([|])"),
        ("db.ventas.fin|()", "find", "db.ventas.find|()"),
        (
            "db.ventas.find({}).li|",
            "limit",
            "db.ventas.find({}).limit(|)",
        ),
        (
            "db.ventas.find({ cl|",
            "cliente",
            "db.ventas.find({ cliente: |",
        ),
        (
            "db.ventas.find({ cl|: 1 })",
            "cliente.ciudad",
            "db.ventas.find({ \"cliente.ciudad\"|: 1 })",
        ),
        (
            "db.ventas.find({ cliente.c| })",
            "cliente.ciudad",
            "db.ventas.find({ \"cliente.ciudad\": | })",
        ),
        (
            "db.ventas.find({ 'cliente.c|' })",
            "cliente.ciudad",
            "db.ventas.find({ 'cliente.ciudad': | })",
        ),
        (
            "db.ventas.find({ cliente: { c| } })",
            "ciudad",
            "db.ventas.find({ cliente: { ciudad: | } })",
        ),
        (
            "db.ventas.find({ n: { $g| } })",
            "$gte",
            "db.ventas.find({ n: { $gte: | } })",
        ),
        (
            "db.ventas.find({ _id: Obj| })",
            "ObjectId",
            "db.ventas.find({ _id: ObjectId(|) })",
        ),
        (
            "db.a.aggregate([{ $lookup: { from: 'v|' } }])",
            "ventas",
            "db.a.aggregate([{ $lookup: { from: 'ventas'| } }])",
        ),
        (
            "db.ventas.aggregate([{ $group: { _id: \"$cli|\" } }])",
            "$cliente.ciudad",
            "db.ventas.aggregate([{ $group: { _id: \"$cliente.ciudad\"| } }])",
        ),
        (
            "use otra\ndb.getSiblingDB(\"|\")",
            "principal",
            "use otra\ndb.getSiblingDB(\"principal\"|)",
        ),
    ] {
        assert_eq!(accept(&completer, text, label).await, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_is_suggested_where_anything_fits() {
    let (_explorer, completer) = open();
    for text in [
        "db.ventas.find({ cliente: 'cl|' })",
        "// db.ven|",
        "db.ventas|",
        "use otra\ndb.ven|",
    ] {
        assert_eq!(suggest(&completer, text).await, [], "{text}");
    }
}

#[tokio::test(start_paused = true)]
async fn errors_and_unknown_collections_are_marked() {
    let (_explorer, completer) = open();
    let text = "db.vemtas.find({});\ndb.ventas.find({ x: });\ndb.nueva.insertOne({});\n\
                db.nueva.find({ campo_raro: 1 });\ndb.stat.find({})";
    let found = completer.check(text.into(), None).await;
    let found: Vec<_> = found
        .iter()
        .map(|p| (&text[p.range.clone()], p.severity, p.fix.as_deref()))
        .collect();
    assert_eq!(
        found,
        [
            ("vemtas", Severity::Warning, Some("ventas")),
            ("}", Severity::Error, None),
            // No se puede escribir sin getCollection().
            ("stat", Severity::Warning, None),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn names_are_described() {
    let (_explorer, completer) = open();
    let text = "db.ventas.find({ \"cliente.ciudad\": 1 })";
    let title = async |word: &str| {
        let at = text.find(word).unwrap();
        let found = completer.describe(text.into(), at).await;
        found.map(|found| found.title)
    };
    assert_eq!(title("ventas").await.as_deref(), Some("principal.ventas"));
    assert_eq!(
        title("ciudad").await.as_deref(),
        Some("ventas.cliente.ciudad: text")
    );
    assert_eq!(
        title("find").await.as_deref(),
        Some("find(filtro?, proyección?, opciones?)")
    );
}
