//! Lo que se señala en el texto, contra el conector simulado.

use std::sync::Arc;

use dbv_app::{complete::Completer, explorer::Explorer};
use dbv_core::{
    capabilities::Syntax,
    connector::{Credentials, Stage, Target},
};
use dbv_driver_mock::{MockConnector, Profile};
use tokio::runtime::Handle;

fn shop(syntax: Syntax) -> MockConnector {
    MockConnector::new(Profile::Relational)
        .with_syntax(syntax)
        .with_tables(3)
        .with_table("Clientes", &["Id", "Nombre", "email"], &[])
        .with_table("pedidos", &["id", "cliente_id", "total"], &[])
}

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

/// Lo señalado y cómo se arregla. El cursor puede estar en `|`.
async fn problems(completer: &Completer, text: &str) -> Vec<(String, Option<String>)> {
    let (cursor, text) = (text.find('|'), text.replacen('|', "", 1));
    let found = completer.check(text.clone(), cursor).await;
    let found = found.into_iter();
    found
        .map(|problem| (text[problem.range].to_owned(), problem.fix))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn postgres_needs_quotes_for_capitals() {
    let (_explorer, completer) = open(shop(Syntax::POSTGRES));
    let text = "select Nombre, c.ID, email from Clientes c where c.\"nombre\" = 'a'";
    let found = completer.check(text.to_owned(), None).await;
    assert!(found.iter().all(|problem| problem.certain));
    let found: Vec<_> = found
        .into_iter()
        .map(|problem| (&text[problem.range], problem.fix.unwrap()))
        .collect();
    let expected = [
        ("Nombre", "\"Nombre\""),
        ("ID", "\"Id\""),
        ("Clientes", "\"Clientes\""),
        ("\"nombre\"", "\"Nombre\""),
    ];
    assert_eq!(found, expected.map(|(text, fix)| (text, fix.to_owned())));
    for fine in [
        "select \"Nombre\", \"Clientes\".\"Id\", EMAIL from \"Clientes\"",
        "select p.ID from PEDIDOS p join principal.\"Clientes\" c on c.\"Id\" = p.cliente_id",
    ] {
        assert_eq!(problems(&completer, fine).await, [], "{fine}");
    }
    let owner = "select Clientes.email from \"Clientes\"";
    let expected = ("Clientes".to_owned(), Some("\"Clientes\"".to_owned()));
    assert_eq!(problems(&completer, owner).await, [expected]);

    // Aunque el cursor siga ahí, para poder arreglarlo antes de ejecutar.
    let unfinished = "select * from Clientes|";
    assert_eq!(problems(&completer, unfinished).await.len(), 1);

    let (_explorer, completer) = open(shop(Syntax::MYSQL));
    let fine = "select nombre, c.ID from clientes c";
    assert_eq!(problems(&completer, fine).await, []);
}

#[tokio::test(start_paused = true)]
async fn what_does_not_exist_is_marked() {
    let (_explorer, completer) = open(shop(Syntax::POSTGRES));
    for (text, place, fix) in [
        ("select * from pedido", "pedido", Some("pedidos")),
        ("select totla from pedidos", "totla", Some("total")),
        ("select p.fecha from pedidos p", "fecha", None),
        ("select x.total from pedidos p", "x", None),
        ("select total form pedidos", "form", Some("from")),
        ("insert into pedidos (id, otro) values (1, 2)", "otro", None),
    ] {
        let expected = (place.to_owned(), fix.map(str::to_owned));
        assert_eq!(problems(&completer, text).await, [expected], "{text}");
    }
}

#[tokio::test(start_paused = true)]
async fn what_cannot_be_known_is_not_marked() {
    let (_explorer, completer) = open(shop(Syntax::POSTGRES));
    for text in [
        "with x as (select id y from pedidos) select y, z from x",
        "select a from (select total as a from pedidos) s where s.b = 1",
        "create temp table nueva (a int); select a from nueva",
        "select * from pg_class, otro_esquema.tabla",
        "select total as t, xmin from pedidos order by t",
        "set search_path to otro; select * from cosas",
        "insert into pedidos (id) values (1) on conflict (id) do update set id = excluded.id",
        "select g from generate_series(1, 2) g, pedidos p where p.total = g and dia = 1",
        // Aún se está escribiendo.
        "select * from ped|",
        "select * from pedidos where |",
        "select tot| from pedidos",
        "sel|",
    ] {
        assert_eq!(problems(&completer, text).await, [], "{text}");
    }
    // Sin conexión solo se mira la sintaxis.
    let (_explorer, completer) = open(shop(Syntax::POSTGRES).failing_at(Stage::Network));
    assert_eq!(problems(&completer, "select a from nada").await, []);
    assert_eq!(problems(&completer, "select (1").await.len(), 1);
}
