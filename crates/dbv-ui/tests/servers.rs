//! Exportar, importar y filtrar el árbol contra servidores reales.
//!
//! Necesitan los mismos que las pruebas de los conectores: PostgreSQL en `localhost:5432` y
//! MySQL en `127.0.0.1:3306`, los dos MongoDB de `127.0.0.1`, en los puertos 27017 y 27018, y
//! Redis en `127.0.0.1:6379`.
//! Se ejecutan con `cargo test -p dbv-ui --test servers -- --ignored`.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

use dbv_app::{
    edit::{Changes, Editable, RowId, origin},
    explorer::{Content, Explorer},
    export::{self, Format},
    import::{End, Importer, Open, Rows},
    tab::{Outcome, Phase, Snapshot, Tab},
};
use dbv_core::{
    connector::{Connector, Credentials, Secret, Target},
    edit::NewValue,
    results::{Cell, Limits, ResultStore},
};
use dbv_driver_mongodb::MongoConnector;
use dbv_driver_mysql::MySqlConnector;
use dbv_driver_postgres::PostgresConnector;
use dbv_driver_redis::RedisConnector;
use dbv_storage::{export::ExportFile, spill::EncryptedSpills};
use tokio::{runtime::Handle, time::timeout};

struct Server {
    importer: Importer,
    tab: Tab,
    directory: tempfile::TempDir,
}

fn server(connector: Arc<dyn Connector>, target: Target, password: &str) -> Server {
    let credentials = Credentials {
        password: Secret::new(password),
        ..Credentials::default()
    };
    let runtime = Handle::current();
    let importer = Importer::new(
        &runtime,
        connector.clone(),
        target.clone(),
        credentials.clone(),
    );
    Server {
        importer: importer.unwrap(),
        tab: tab(connector, target, credentials),
        directory: tempfile::tempdir().unwrap(),
    }
}

fn tab(connector: Arc<dyn Connector>, target: Target, credentials: Credentials) -> Tab {
    let spills = EncryptedSpills::new(std::env::temp_dir(), EncryptedSpills::DEFAULT_LIMIT);
    let store = Arc::new(ResultStore::new(Limits::default(), Box::new(spills)));
    Tab::open(&Handle::current(), connector, target, credentials, store)
}

async fn run(tab: &Tab, text: &str) {
    assert!(tab.run(text));
    let mut changes = tab.changes();
    let ended = changes.wait_for(|s| matches!(s.phase, Phase::Finished(_) | Phase::Paused));
    let ended = timeout(Duration::from_secs(30), ended).await.unwrap();
    let phase = ended.unwrap().phase.clone();
    let done = matches!(phase, Phase::Paused | Phase::Finished(Outcome::Done { .. }));
    assert!(done, "{text}: {phase:?}");
}

fn target(host: &str, port: u16, user: &str, database: &str, tls: &str) -> Target {
    Target {
        host: host.into(),
        port,
        user: user.into(),
        database: database.into(),
        tunnel: None,
        options: [("tls".to_owned(), tls.to_owned())].into(),
    }
}

fn postgres() -> Server {
    let target = target("localhost", 5432, "postgres", "postgres", "disable");
    server(Arc::new(PostgresConnector), target, "postgres")
}

async fn mysql(database: &str) -> Server {
    let root = target("127.0.0.1", 3306, "root", "mysql", "require");
    let setup = server(Arc::new(MySqlConnector), root.clone(), "root");
    setup
        .run(&format!("drop database if exists {database}"))
        .await;
    setup.run(&format!("create database {database}")).await;
    let target = Target {
        database: database.into(),
        ..root
    };
    server(Arc::new(MySqlConnector), target, "root")
}

fn open(path: &Path) -> Open {
    let path = path.to_owned();
    Arc::new(move || Ok(Box::new(fs::File::open(&path)?) as Box<dyn Read + Send>))
}

impl Server {
    async fn run(&self, text: &str) {
        run(&self.tab, text).await;
    }

    async fn export(&self, query: &str, format: Format) -> PathBuf {
        self.run(query).await;
        let name = format!("archivo.{}", format.extension());
        let path = self.directory.path().join(name);
        let file = path.clone();
        let open = move || Ok(Box::new(ExportFile::create(&file)?) as _);
        let export = self.tab.export(0, format, open).unwrap();
        let mut progress = export.progress();
        let ended = progress.wait_for(|progress| progress.end.is_some()).await;
        let whole = export::End::Done { missing: None };
        assert_eq!(ended.unwrap().end, Some(whole));
        path
    }

    async fn import(&self, path: &Path, table: &[&str]) -> End {
        let table = table.iter().map(|name| (*name).to_owned()).collect();
        let sheet = self.importer.sheet(open(path), None).await.unwrap();
        let to = self.importer.destination(table, &sheet).await.unwrap();
        let import = self.importer.load(Rows {
            open: open(path),
            sheet: Arc::new(sheet),
            to,
        });
        let mut progress = import.progress();
        let ended = progress.wait_for(|progress| progress.end.is_some()).await;
        ended.unwrap().end.clone().unwrap()
    }

    async fn script(&self, path: &Path) -> End {
        let script = self.importer.script(open(path)).await.unwrap();
        let import = self.importer.run(Arc::new(script));
        let mut progress = import.progress();
        let ended = progress.wait_for(|progress| progress.end.is_some()).await;
        ended.unwrap().end.clone().unwrap()
    }

    /// Lo que hay en una tabla, como lo escribe la exportación a CSV.
    async fn content(&self, query: &str) -> String {
        fs::read_to_string(self.export(query, Format::Csv).await).unwrap()
    }

    /// Lleva la tabla a los tres formatos y de vuelta: debe quedar igual.
    async fn json(&self, query: &str) -> String {
        fs::read_to_string(self.export(query, Format::Json).await).unwrap()
    }

    async fn round_trip(&self, path: &[&str], written: &str) {
        let query = format!("select * from {written} order by id");
        let before = self.content(&query).await;
        assert!(before.lines().count() > 2, "{before}");
        let formats = [
            Format::Csv,
            Format::Json,
            Format::Sql {
                table: "otra".into(),
            },
        ];
        for format in formats {
            let file = self.export(&query, format.clone()).await;
            self.run(&format!("delete from {written}")).await;
            let end = match &format {
                Format::Sql { .. } => self.script(&file).await,
                _ => self.import(&file, path).await,
            };
            assert_eq!(end, End::Done, "{format:?}");
            assert_eq!(self.content(&query).await, before, "{format:?}");
        }
    }
}

/// Los dos servidores: uno con transacciones y otro sin ellas.
fn mongo(database: &str) -> [Server; 2] {
    let server = |port, user, password| {
        let target = target("127.0.0.1", port, user, database, "disable");
        server(Arc::new(MongoConnector), target, password)
    };
    [server(27017, "", ""), server(27018, "root", "root")]
}

const DOCUMENTS: &str = "db.datos.insertMany([
    { _id: ObjectId('65a000000000000000000001'), nombre: 'Ana', n: 1, peso: 2.0,
      alta: ISODate('2026-01-02T03:04:05Z'), dir: { calle: 'Mar', piso: 3 }, tags: [1, 'a'] },
    { _id: 2, nombre: 'Luis \\n ñ', precio: NumberDecimal('1.10'), nada: null,
      clave: UUID('00112233-4455-6677-8899-aabbccddeeff') }
])";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita MongoDB"]
async fn mongodb_documents_survive_json() {
    for s in mongo("dbv_ida_y_vuelta") {
        s.run("db.dropDatabase()").await;
        s.run(DOCUMENTS).await;
        let query = "db.datos.find().sort({ nombre: 1 })";
        let before = s.json(query).await;
        assert!(before.contains("$oid"), "{before}");
        let file = s.export(query, Format::Json).await;
        // Sin borrarlos, el primero ya existe y no se queda ninguno.
        let extra = s.directory.path().join("extra.json");
        let text = "{\"n\": 1}\n{\"n\": 2}\n{\"_id\": 2}\n{\"n\": 3}\n";
        fs::write(&extra, text).unwrap();
        let End::Failed(problem) = s.import(&extra, &["dbv_ida_y_vuelta", "datos"]).await else {
            panic!("el identificador se repite");
        };
        assert!(problem.starts_with("Fila 3: E11000"), "{problem}");
        assert!(problem.ends_with("Se ha quitado lo que ya se había añadido."));
        assert_eq!(s.json(query).await, before);
        s.run("db.datos.deleteMany({})").await;
        let end = s.import(&file, &["dbv_ida_y_vuelta", "datos"]).await;
        assert_eq!(end, End::Done);
        assert_eq!(s.json(query).await, before);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita MongoDB"]
async fn mongodb_reads_a_csv_with_its_types() {
    for s in mongo("dbv_csv") {
        s.run("db.dropDatabase()").await;
        let file = s.directory.path().join("gente.csv");
        let text = "_id,nombre,edad,cp,dir.calle,dir.piso,alta\n\
                    1,Ana,30,08001,Mar,3,2026-01-31\n2,Luis,,28001,Sol,,\n";
        fs::write(&file, text).unwrap();
        assert_eq!(s.import(&file, &["dbv_csv", "gente"]).await, End::Done);
        let found = s.json("db.gente.find().sort({ _id: 1 })").await;
        for expected in [
            r#"{"_id":1,"nombre":"Ana","edad":30,"cp":"08001","dir":{"calle":"Mar","piso":3},"alta":{"$date":"2026-01-31T00:00:00.000Z"}}"#,
            r#"{"_id":2,"nombre":"Luis","cp":"28001","dir":{"calle":"Sol"}}"#,
        ] {
            assert!(found.contains(expected), "{found}");
        }
    }
}

/// Cambia las filas de `query` como lo hace la tabla.
async fn edit(
    s: &Server,
    query: &str,
    // Lo que hace otro antes de aplicarlos.
    meanwhile: Option<(&Server, &str)>,
    change: impl FnOnce(&Editable, &mut Changes),
) -> Snapshot {
    s.run(query).await;
    let set = s.tab.snapshot().results[0].clone();
    let syntax = *s.tab.syntax();
    let path = origin(set.columns(), query, &syntax).unwrap();
    let table = s.tab.table(path).await.unwrap();
    let changer = s.tab.changer().unwrap();
    let editable = Editable::new(set.columns(), query, &syntax, table, changer).unwrap();
    let mut changes = Changes::default();
    change(&editable, &mut changes);
    let plan = editable.plan(&changes).unwrap();
    if let Some((other, order)) = meanwhile {
        other.run(order).await;
    }
    assert!(
        s.tab
            .apply(plan.into_iter().map(|(_, text)| text).collect())
    );
    let mut all = s.tab.changes();
    let ended = all.wait_for(|s| matches!(s.phase, Phase::Finished(_)));
    let ended = timeout(Duration::from_secs(30), ended).await.unwrap();
    ended.unwrap().clone()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita MongoDB"]
async fn mongodb_documents_are_edited() {
    let text = |text: &str| NewValue::Text(text.into());
    for (index, s) in mongo("dbv_cambios").into_iter().enumerate() {
        s.run("db.dropDatabase()").await;
        s.run(DOCUMENTS).await;
        let query = "db.datos.find().sort({ nombre: 1 })";
        let set = |editable: &Editable, changes: &mut Changes, row, name: &str, value| {
            let set = s.tab.snapshot().results[0].clone();
            let window = set.view(row..row + 1);
            let original = editable.original(|column| match window.get(row, column)? {
                Cell::Loaded(value) => Some(value.into()),
                Cell::Pending => None,
            });
            let columns = &editable.table().columns;
            let place = columns.iter().position(|column| column.name == name);
            let place = place.unwrap_or_else(|| panic!("falta {name}"));
            editable.check(place, &value, original.as_deref()).unwrap();
            changes.set(RowId::Read(row), place, value, original);
        };
        let done = edit(&s, query, None, |editable, changes| {
            set(editable, changes, 0, "nombre", text("Eva"));
            set(editable, changes, 0, "peso", text("3"));
            set(editable, changes, 0, "tags", NewValue::Default);
            set(editable, changes, 0, "nada", NewValue::Null);
            set(
                editable,
                changes,
                0,
                "dir",
                text("{ calle: 'Mar', piso: 4, cp: '08' }"),
            );
            set(
                editable,
                changes,
                1,
                "(otros campos)",
                text("{ nuevo: [1] }"),
            );
            changes.insert();
        })
        .await;
        let applied = matches!(
            done.phase,
            Phase::Finished(Outcome::Applied { changes: 3, .. })
        );
        assert!(applied, "{:?}", done.phase);
        let found = s.json(query).await;
        for expected in [
            r#""nombre":"Eva","n":1,"peso":3.0,"#,
            r#""dir":{"calle":"Mar","piso":4,"cp":"08"},"nada":null}"#,
            r#""nuevo":[1]}"#,
        ] {
            assert!(found.contains(expected), "{expected}\n{found}");
        }
        assert!(!found.contains("tags"), "{found}");
        // Alguien cambia el segundo documento entretanto.
        let other = mongo("dbv_cambios").into_iter().nth(index).unwrap();
        let meanwhile = "db.datos.updateOne({ _id: 2 }, { $set: { nombre: 'Luisa' } })";
        let done = edit(&s, query, Some((&other, meanwhile)), |editable, changes| {
            set(editable, changes, 1, "n", text("50"));
            set(editable, changes, 2, "nombre", text("Otro"));
        })
        .await;
        let conflict = Outcome::Conflict { statement: 1 };
        assert_eq!(done.phase, Phase::Finished(conflict));
        // Solo con transacciones se puede deshacer el primero.
        assert_eq!(done.kept, index);
        let count = s.json("db.datos.find({ n: 50 })").await;
        assert_eq!(count.contains("50"), index == 1, "{count}");
    }
}

fn redis(database: &str) -> Server {
    let target = target("127.0.0.1", 6379, "", database, "disable");
    server(Arc::new(RedisConnector), target, "")
}

const KEYS: &[&str] = &[
    r#"SET "con espacio" "a, \"b\"\nc""#,
    "SET vacia ''",
    "HSET usuario:1 nombre Ana edad 30",
    "RPUSH cola 3 1 2",
    "SADD etiquetas roja",
    "ZADD puntos 1.5 ana 20 luis",
    "XADD eventos 1-1 tipo alta quien ana",
    "XADD eventos 1-2 tipo baja",
    r#"JSON.SET ficha $ '{"a":[1,"x"],"b":null}'"#,
];

impl Server {
    /// Las claves, en orden: el servidor no las da en ninguno.
    async fn keys(&self) -> Vec<String> {
        let found = self.json("KEYS *").await;
        let mut lines: Vec<_> = found
            .lines()
            .map(|line| line.trim_end_matches(',').to_owned())
            .collect();
        lines.sort();
        lines
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita Redis"]
async fn redis_keys_survive_every_format() {
    let s = redis("13");
    s.run("FLUSHDB").await;
    for order in KEYS {
        s.run(order).await;
    }
    let before = s.keys().await;
    for format in [Format::Json, Format::Csv] {
        let file = s.export("KEYS *", format.clone()).await;
        s.run("FLUSHDB").await;
        assert_eq!(s.import(&file, &[]).await, End::Done, "{format:?}");
        assert_eq!(s.keys().await, before, "{format:?}");
        // Lo que ya existe no se cambia.
        let End::Failed(problem) = s.import(&file, &[]).await else {
            panic!("las claves ya existían");
        };
        assert!(problem.contains("No se ha importado nada"), "{problem}");
        assert_eq!(s.keys().await, before);
    }
    // Lo que hay dentro de una clave también.
    for (query, key) in [
        ("HGETALL usuario:1", "usuario:1"),
        ("LRANGE cola 0 -1", "cola"),
        ("SMEMBERS etiquetas", "etiquetas"),
        ("ZRANGE puntos 0 -1 WITHSCORES", "puntos"),
        ("XRANGE eventos - +", "eventos"),
    ] {
        let before = s.json(query).await;
        let file = s.export(query, Format::Json).await;
        // Hace falta que siga existiendo, para saber de qué tipo es.
        let (rest, last) = match key {
            "usuario:1" => ("HDEL usuario:1 nombre edad", "HSET usuario:1 x 1"),
            "cola" => ("DEL cola", "RPUSH cola x"),
            "etiquetas" => ("DEL etiquetas", "SADD etiquetas x"),
            "puntos" => ("DEL puntos", "ZADD puntos 1 x"),
            _ => ("DEL eventos", "XADD eventos 0-1 x 1"),
        };
        s.run(rest).await;
        s.run(last).await;
        assert_eq!(s.import(&file, &[key]).await, End::Done, "{query}");
        let after = s.json(query).await;
        let rows = |text: &str| text.lines().count();
        assert_eq!(rows(&after), rows(&before) + 1, "{after}");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita Redis"]
async fn redis_rows_are_edited() {
    let text = |text: &str| NewValue::Text(text.into());
    let s = redis("14");
    s.run("FLUSHDB").await;
    for order in KEYS {
        s.run(order).await;
    }
    let original = |editable: &Editable, row: u64| {
        let set = s.tab.snapshot().results[0].clone();
        let window = set.view(row..row + 1);
        editable.original(|column| match window.get(row, column)? {
            Cell::Loaded(value) => Some(value.into()),
            Cell::Pending => None,
        })
    };
    // Los borrados no mueven lo que se cambia ni lo que se añade.
    let done = edit(&s, "LRANGE cola 0 -1", None, |editable, changes| {
        let new = changes.insert();
        changes.set(new, 1, text("nueva"), None);
        let rows = [0, 1].map(|row| (RowId::Read(row), original(editable, row)));
        changes.delete(rows.into());
        changes.set(RowId::Read(2), 1, text("dos"), original(editable, 2));
    })
    .await;
    let applied = |phase: &Phase, count| matches!(phase, Phase::Finished(Outcome::Applied { changes, .. }) if *changes == count);
    assert!(applied(&done.phase, 4), "{:?}", done.phase);
    let found = s.content("LRANGE cola 0 -1").await;
    assert_eq!(
        found.lines().skip(1).collect::<Vec<_>>(),
        ["0,dos", "1,nueva"]
    );

    let done = edit(&s, "KEYS usuario:1", None, |editable, changes| {
        changes.set(RowId::Read(0), 0, text("usuario:2"), original(editable, 0));
        changes.set(RowId::Read(0), 2, text("500"), original(editable, 0));
        let new = changes.insert();
        changes.set(new, 0, text("otra"), None);
        changes.set(new, 4, text("1"), None);
    })
    .await;
    assert!(applied(&done.phase, 2), "{:?}", done.phase);
    let found = s.content("KEYS usuario:*").await;
    assert!(found.contains("usuario:2,hash,500,2,"), "{found}");

    let other = redis("14");
    let meanwhile = Some((&other, "HSET usuario:2 edad 31"));
    let done = edit(&s, "HGETALL usuario:2", meanwhile, |editable, changes| {
        changes.set(RowId::Read(1), 1, text("50"), original(editable, 1));
    })
    .await;
    let conflict = Outcome::Conflict { statement: 0 };
    assert_eq!(done.phase, Phase::Finished(conflict));
    assert!(s.content("HGETALL usuario:2").await.contains("edad,31"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita Redis"]
async fn redis_keys_are_found_and_suggested() {
    let s = redis("15");
    s.run("FLUSHDB").await;
    for order in KEYS {
        s.run(order).await;
    }
    s.run("SET sesion:1:a x").await;
    s.run("SET sesion:1:b x").await;
    s.run("SET sesion:2:b x").await;
    let connector: Arc<dyn Connector> = Arc::new(RedisConnector);
    let mut place = target("127.0.0.1", 6379, "", "15", "disable");
    let option = (Target::ALL_DATABASES.to_owned(), "true".to_owned());
    place.options.extend([option]);
    let found = filtered_by(connector.clone(), place.clone(), "", "b").await;
    assert!(found.contains(&"db15.sesion:.1:.b".to_owned()), "{found:?}");

    let explorer = Explorer::open(&Handle::current(), connector, place, Credentials::default());
    let completer = explorer.completer();
    let suggest = async |text: &str| {
        let found = completer.suggest(text.into(), text.len()).await.items;
        found
            .into_iter()
            .map(|found| found.text)
            .collect::<Vec<_>>()
    };
    assert_eq!(suggest("hgeta").await, ["hgetall"]);
    assert_eq!(suggest("HGETALL us").await, ["usuario:1"]);
    assert_eq!(suggest("GET ses").await, ["sesion:"]);
    assert_eq!(suggest("GET sesion:1:").await, ["sesion:1:a", "sesion:1:b"]);
    assert_eq!(suggest("KEYS ses").await, ["sesion:*"]);
    assert_eq!(suggest("HGET usuario:1 no").await, ["nombre"]);
    assert_eq!(suggest("GET con").await, ["\"con espacio\""]);
    assert!(suggest("SET a 1 K").await.contains(&"KEEPTTL".to_owned()));
    let text = "HGETALL usuario:1";
    let about = completer.describe(text.into(), 10).await.unwrap();
    assert_eq!(
        (about.title.as_str(), about.columns.len()),
        ("usuario:1", 2)
    );
    assert_eq!(completer.check("GET no-existe".into(), None).await, []);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita PostgreSQL"]
async fn postgres_rows_survive_every_format() {
    let s = postgres();
    s.run("drop schema if exists importar cascade").await;
    s.run("create schema importar").await;
    s.run(
        "create table importar.\"Tipos\" (id int generated always as identity primary key, \
         doble int generated always as (1 + 1) stored, texto text, fijo text not null, \
         si bool, grande numeric, real8 float8, real4 float4, bytes bytea, cuando timestamptz, \
         dia date, plazo interval, doc jsonb, crudo json, lista int[], textos text[], \
         uid uuid, red inet, bits bit(3), rango int4range)",
    )
    .await;
    s.run(
        r#"insert into importar."Tipos" (texto, fijo, si, grande, real8, real4, bytes, cuando,
           dia, plazo, doc, crudo, lista, textos, uid, red, bits, rango) values
           (E'a\\b ''c''\n"d";ñ', '', true, 12345678901234567890.1234567890, 1e300, 0.1, '\x00ff5c',
            '2024-02-29 12:00:00.123456+02', '0044-03-15 BC', '1 mon -3 days 04:05:06.7',
            '{"a": [1, "x\\y", null]}', '{"z" : 1.10}', '{1,null,3}', '{"a,b","c\"d",null}',
            'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '10.0.0.1/8', B'101', '[1,5)'),
           ('', 'NULL', false, 'NaN', 'Infinity', '-Infinity', '', 'infinity', null, null, 'null',
            '"texto"', '{}', '{}', null, null, null, 'empty'),
           (null, '\N x', null, null, null, null, null, null, null, null, null, null, null, null,
            null, null, null, null)"#,
    )
    .await;
    // Un null de JSON y un nulo se escriben igual en un archivo.
    s.run("update importar.\"Tipos\" set doc = null where id = 2")
        .await;
    s.round_trip(&["importar", "Tipos"], "importar.\"Tipos\"")
        .await;
    s.run("drop schema importar cascade").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita MySQL"]
async fn mysql_rows_survive_every_format() {
    let s = mysql("importar_tipos").await;
    s.run(
        "create table `Tipos` (id int auto_increment primary key, \
         doble int generated always as (1 + 1) stored, texto text, fijo varchar(20) not null, \
         si bool, mucho bigint unsigned, grande decimal(40, 10), real8 double, real4 float, \
         bytes varbinary(20), cuando datetime(6), sello timestamp null, dia date, hora time, \
         doc json, bits bit(3), tipo enum('a', 'b''c'), anio year)",
    )
    .await;
    s.run(
        r#"insert into `Tipos` (texto, fijo, si, mucho, grande, real8, real4, bytes, cuando, sello,
           dia, hora, doc, bits, tipo, anio) values
           ('a\\b ''c''\n"d";ñ😀', '', true, 18446744073709551615, 12345678901234567890.123456789,
            1e300, 0.1, x'00ff5c27', '2024-02-29 12:00:00.123456', '2024-01-01 00:00:00',
            '2024-02-29', '-838:59:59', '{"a": [1, "x\\\\y", null]}', b'101', 'b''c', 2024),
           ('', 'NULL', false, 0, 0, 0, 0, '', null, null, null, null, '"texto"', null, null, null),
           (null, 'x', null, null, null, null, null, null, null, null, null, null, null, null,
            null, null)"#,
    )
    .await;
    s.round_trip(&["importar_tipos", "Tipos"], "`Tipos`").await;
    s.run("drop database importar_tipos").await;
}

/// Un lote con un fallo, para comprobar que se señala y que no queda nada.
async fn rejects(s: &Server, path: &[&str], written: &str, problem: &str) {
    let rows: String = (1..=1_500)
        .map(|n| format!("{},{n}\n", if n == 1_203 { 7 } else { n }))
        .collect();
    let file = s.directory.path().join("repetida.csv");
    fs::write(&file, format!("id,valor\n{rows}")).unwrap();
    let End::Failed(message) = s.import(&file, path).await else {
        panic!("se importó");
    };
    assert!(message.starts_with("Línea 1204: "), "{message}");
    assert!(message.contains(problem), "{message}");
    let left = s.content(&format!("select count(*) from {written}")).await;
    assert!(left.ends_with("\r\n0\r\n"), "{left}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita PostgreSQL"]
async fn postgres_keeps_nothing_after_a_failure() {
    let s = postgres();
    s.run("drop table if exists importar_fallo, importar_script")
        .await;
    s.run("create table importar_fallo (id int primary key, valor int)")
        .await;
    let path = ["public", "importar_fallo"];
    rejects(&s, &path, "importar_fallo", "duplicate key").await;

    let file = s.directory.path().join("script.sql");
    let text =
        "create table importar_script (a int);\n\ninsert into importar_script\nvalues ('x');";
    fs::write(&file, text).unwrap();
    let End::Failed(message) = s.script(&file).await else {
        panic!("se ejecutó");
    };
    assert!(message.starts_with("Línea 4: "), "{message}");
    // No se creó la tabla.
    s.run("create table importar_script (a int)").await;
    s.run("drop table importar_script, importar_fallo").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita MySQL"]
async fn mysql_keeps_nothing_after_a_failure() {
    let s = mysql("importar_fallo").await;
    s.run("create table t (id int primary key, valor int)")
        .await;
    rejects(&s, &["importar_fallo", "t"], "t", "Duplicate entry").await;
    s.run("drop database importar_fallo").await;
}

/// Un script largo se cancela en el servidor y no deja nada.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita PostgreSQL"]
async fn a_running_script_is_cancelled() {
    let s = postgres();
    s.run("drop table if exists importar_cancelado").await;
    let file = s.directory.path().join("lento.sql");
    fs::write(
        &file,
        "create table importar_cancelado (a int); select pg_sleep(600)",
    )
    .unwrap();
    let script = s.importer.script(open(&file)).await.unwrap();
    let import = s.importer.run(Arc::new(script));
    let mut progress = import.progress();
    progress
        .wait_for(|progress| progress.done == 1)
        .await
        .unwrap();
    import.cancel();
    let ended = progress.wait_for(|progress| progress.end.is_some());
    let ended = timeout(Duration::from_secs(4), ended).await.unwrap();
    let cancelled = End::Cancelled { partial: false };
    assert_eq!(ended.unwrap().end, Some(cancelled));
    s.run("create table importar_cancelado (a int)").await;
    s.run("drop table importar_cancelado").await;
}

/// Los volcados de las herramientas de cada motor se ejecutan tal como salen.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita PostgreSQL, MySQL, pg_dump y mysqldump"]
async fn dumps_are_run() {
    let s = postgres();
    s.run("drop schema if exists importar_volcado cascade")
        .await;
    s.run("create schema importar_volcado").await;
    s.run("create table importar_volcado.t (id serial primary key, a text)")
        .await;
    s.run("insert into importar_volcado.t (a) values ('uno;'), (E'dos\\n\\\\.')")
        .await;
    let before = s.content("select * from importar_volcado.t").await;
    let url = "postgres://postgres:postgres@localhost/postgres";
    let dump = |extra: &[&str]| {
        let mut command = Command::new("pg_dump");
        command.args([url, "-n", "importar_volcado"]).args(extra);
        dumped(&mut command, &s)
    };
    let file = dump(&["--inserts"]);
    s.run("drop schema importar_volcado cascade").await;
    assert_eq!(s.script(&file).await, End::Done);
    assert_eq!(s.content("select * from importar_volcado.t").await, before);
    // Con `copy` no se puede, y se dice antes de ejecutar nada.
    let refused = s.importer.script(open(&dump(&[]))).await.unwrap_err();
    assert!(refused.contains("--inserts"), "{refused}");
    s.run("drop schema importar_volcado cascade").await;

    let s = mysql("importar_volcado").await;
    s.run("create table t (id int auto_increment primary key, a text)")
        .await;
    s.run("insert into t (a) values ('uno;'), ('dos')").await;
    let before = s.content("select * from t").await;
    let mut command = Command::new("mysqldump");
    command.args(["-uroot", "-proot", "-h127.0.0.1", "importar_volcado"]);
    let file = dumped(&mut command, &s);
    s.run("drop table t").await;
    assert_eq!(s.script(&file).await, End::Done);
    assert_eq!(s.content("select * from t").await, before);
    s.run("drop database importar_volcado").await;
}

fn dumped(command: &mut Command, server: &Server) -> PathBuf {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let path = server.directory.path().join("volcado.sql");
    fs::write(&path, output.stdout).unwrap();
    path
}

/// Filtra el árbol sin abrir nada y devuelve los objetos que enseña.
async fn filtered(connector: Arc<dyn Connector>, target: Target, password: &str) -> Vec<String> {
    filtered_by(connector, target, password, "dbv_escondida").await
}

async fn filtered_by(
    connector: Arc<dyn Connector>,
    target: Target,
    password: &str,
    text: &str,
) -> Vec<String> {
    let credentials = Credentials {
        password: Secret::new(password),
        ..Credentials::default()
    };
    let explorer = Explorer::open(&Handle::current(), connector, target, credentials);
    let mut changes = explorer.changes();
    for text in ["", text] {
        explorer.filter(text);
        let loading = |row: &dbv_app::explorer::Row| row.content == Content::Loading;
        let ready = changes.wait_for(|_| !explorer.rows().iter().any(loading));
        let ready = timeout(Duration::from_secs(30), ready).await.unwrap();
        ready.unwrap();
    }
    let rows = explorer.rows().into_iter();
    rows.map(|row| row.path.join(".")).collect()
}

#[tokio::test]
#[ignore = "necesita PostgreSQL y MySQL"]
async fn the_filter_finds_a_table_nobody_has_opened() {
    let s = postgres();
    s.run("create schema if not exists dbv_filtro").await;
    s.run("create table if not exists dbv_filtro.dbv_escondida (id int)")
        .await;
    let place = target("localhost", 5432, "postgres", "postgres", "disable");
    let found = filtered(Arc::new(PostgresConnector), place, "postgres").await;
    let expected = [
        "postgres.dbv_filtro",
        "postgres.dbv_filtro.dbv_escondida",
        "postgres.information_schema",
        "postgres.pg_catalog",
    ];
    assert_eq!(found, expected);

    let s = mysql("dbv_filtro").await;
    s.run("create table dbv_escondida (id int)").await;
    // Conectado a otra base de datos.
    let place = target("127.0.0.1", 3306, "root", "mysql", "require");
    let found = filtered(Arc::new(MySqlConnector), place, "root").await;
    let expected = [
        "dbv_filtro",
        "dbv_filtro.dbv_escondida",
        "information_schema",
        "mysql",
        "performance_schema",
        "sys",
    ];
    assert_eq!(found, expected);
}

#[tokio::test]
#[ignore = "necesita MongoDB"]
async fn the_filter_finds_a_collection_nobody_has_opened() {
    let place = target("127.0.0.1", 27017, "", "dbv_filtro", "disable");
    let setup = tab(
        Arc::new(MongoConnector),
        place.clone(),
        Credentials::default(),
    );
    run(&setup, "db.dbv_escondida.insertOne({ a: 1 })").await;
    // Conectado a otra base de datos.
    let place = Target {
        database: "test".into(),
        ..place
    };
    let found = filtered(Arc::new(MongoConnector), place, "").await;
    let expected = [
        "admin",
        "config",
        "dbv_filtro",
        "dbv_filtro.dbv_escondida",
        "local",
    ];
    assert_eq!(found, expected);
}

/// Una tabla de otra base de datos se encuentra con el filtro y se describe allí.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "necesita PostgreSQL"]
async fn postgres_shows_every_database() {
    let s = postgres();
    s.run("drop database if exists \"Dbv otra\"").await;
    s.run("create database \"Dbv otra\"").await;
    let mut place = target("localhost", 5432, "postgres", "postgres", "disable");
    let secret = Credentials {
        password: Secret::new("postgres"),
        ..Credentials::default()
    };
    let connector: Arc<dyn Connector> = Arc::new(PostgresConnector);
    let other = place.with_database("Dbv otra");
    let other = tab(connector.clone(), other, secret.clone());
    run(&other, "create table dbv_ajena (id int primary key)").await;

    let option = (Target::ALL_DATABASES.to_owned(), "true".to_owned());
    place.options.extend([option]);
    let found = filtered_by(connector.clone(), place.clone(), "postgres", "dbv_ajena").await;
    let table = ["Dbv otra", "public", "dbv_ajena"];
    assert!(found.contains(&table.join(".")), "{found:?}");
    assert!(!found.iter().any(|path| path.starts_with("template")));

    let explorer = Explorer::open(&Handle::current(), connector, place, secret);
    let table: Vec<_> = table.iter().map(|name| (*name).to_owned()).collect();
    let definition = explorer.definition(&table).await.unwrap();
    assert!(definition.contains("dbv_ajena"), "{definition}");
    drop((explorer, other));
    s.run("drop database \"Dbv otra\" with (force)").await;
}
