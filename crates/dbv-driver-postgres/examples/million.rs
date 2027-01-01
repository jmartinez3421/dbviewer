//! Mide la lectura de un millón de filas y 20 columnas, y la cancelación, contra el
//! servidor de las pruebas.
//!
//! `cargo run --release -p dbv-driver-postgres --example million`

use std::time::{Duration, Instant};

use dbv_core::connector::{
    Connector, Credentials, Demand, ExecutionId, Request, Secret, Session, StreamEvent, Target,
};
use dbv_driver_postgres::PostgresConnector;

fn request(id: u64, text: &str) -> Request {
    Request {
        execution: ExecutionId(id),
        text: text.into(),
    }
}

async fn read(session: &mut dyn Session, id: u64, text: &str) {
    let start = Instant::now();
    let mut stream = session.execute(request(id, text)).await.unwrap();
    let (mut rows, mut bytes, mut first) = (0, 0, None);
    loop {
        match stream.next(Demand::default()).await.unwrap() {
            StreamEvent::Page(page) => {
                first.get_or_insert_with(|| start.elapsed());
                rows += page.rows();
                bytes += page.byte_size();
            }
            StreamEvent::Finished(_) => break,
            _ => {}
        }
    }
    println!(
        "{rows} filas, {} MB: {:.2} s; primera página en {:.1} ms",
        bytes / 1024 / 1024,
        start.elapsed().as_secs_f64(),
        first.unwrap().as_secs_f64() * 1e3
    );
}

#[tokio::main]
async fn main() {
    let target = Target {
        host: "localhost".into(),
        port: 5432,
        user: "postgres".into(),
        database: "postgres".into(),
        tunnel: None,
        options: [("tls".to_owned(), "disable".to_owned())].into(),
    };
    let secret = Credentials {
        password: Secret::new("postgres"),
        ..Credentials::default()
    };
    let mut session = PostgresConnector.open(&target, &secret).await.unwrap();
    let group = "n, n * 1.01, 'cliente_' || n, now(), n::float8 / 7";
    let text = format!(
        "select {} from (select generate_series(1, 1000000) n) t",
        [group; 4].join(", ")
    );
    for id in 0..3 {
        read(&mut *session, id, &text).await;
    }

    let mut times = Vec::new();
    for id in 100..120 {
        let canceller = session.canceller();
        let mut stream = session
            .execute(request(id, "select pg_sleep(60)"))
            .await
            .unwrap();
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let start = Instant::now();
            canceller.cancel(ExecutionId(id)).await.unwrap();
            start
        };
        let running = async {
            while stream.next(Demand::default()).await.is_ok() {}
            Instant::now()
        };
        let (start, end) = tokio::join!(cancel, running);
        times.push(end - start);
    }
    times.sort();
    println!("Cancelar: p50 {:?}, máximo {:?}", times[10], times[19]);
}
