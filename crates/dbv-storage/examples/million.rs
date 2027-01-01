//! Mide el almacén de resultados con un millón de filas.
//!
//! `cargo run --release -p dbv-storage --example million -- [columnas]`

use std::{sync::Arc, time::Instant};

use dbv_core::{
    page::PageBuilder,
    results::{Limits, ResultStore, Status},
    value::Value,
};
use dbv_storage::spill::EncryptedSpills;

const ROWS: u64 = 1_000_000;
const PAGE: u64 = 500;
const MB: f64 = 1024.0 * 1024.0;

fn value(row: u64, column: u64) -> Value {
    let n = row.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17) ^ column;
    match (n % 10, column % 4) {
        (0, _) => Value::Null,
        (_, 0) => Value::Int((n >> 32) as i64),
        (_, 1) => Value::Decimal(format!("{}.{:02}", n % 1_000_000, n % 97)),
        (_, 2) => Value::Text(format!("cliente_{n:016x}")),
        _ => Value::Float(n as f64 / 7.0),
    }
}

fn percentile(samples: &mut [f64], p: f64) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[((samples.len() - 1) as f64 * p) as usize]
}

fn main() {
    let columns: u64 = std::env::args()
        .nth(1)
        .map_or(20, |arg| arg.parse().expect("número de columnas"));
    let spills = EncryptedSpills::new(std::env::temp_dir(), EncryptedSpills::DEFAULT_LIMIT);
    let store = ResultStore::new(Limits::default(), Box::new(spills));
    let set = store.create(Arc::from([]));

    let (mut peak, mut logical) = (0, 0);
    let mut appends = Vec::new();
    for first in (0..ROWS).step_by(PAGE as usize) {
        let mut page = PageBuilder::new(first, columns as usize);
        for row in first..first + PAGE {
            page.push_row((0..columns).map(|column| value(row, column)));
        }
        let page = page.finish();
        logical += page.byte_size();
        let start = Instant::now();
        let appended = set.append(page);
        appends.push(start.elapsed().as_secs_f64() * 1e3);
        if let Err(error) = appended {
            println!("Lectura detenida en la fila {}: {error}", first + PAGE);
            break;
        }
        peak = peak.max(set.memory());
    }
    set.set_status(Status::Complete);
    let total = set.view(0..0).total_rows;

    let (mut views, mut loads) = (Vec::new(), Vec::new());
    for step in 0..2_000_u64 {
        let first = step.wrapping_mul(2_654_435_761) % (total - 60);
        let start = Instant::now();
        let window = set.view(first..first + 60);
        views.push(start.elapsed().as_secs_f64() * 1e3);
        for id in window.missing {
            let start = Instant::now();
            set.load(id).unwrap();
            loads.push(start.elapsed().as_secs_f64() * 1e3);
        }
        assert!(set.view(first..first + 60).missing.is_empty());
    }

    println!(
        "{total} filas × {columns} columnas, {:.0} MB de datos",
        logical as f64 / MB
    );
    println!("Memoria máxima del resultado: {:.1} MB", peak as f64 / MB);
    for (name, samples) in [
        ("añadir", &mut appends),
        ("ver", &mut views),
        ("cargar", &mut loads),
    ] {
        println!(
            "{name:<7} n={:<5} p50={:.4} p99={:.4} max={:.4} ms",
            samples.len(),
            percentile(samples, 0.5),
            percentile(samples, 0.99),
            percentile(samples, 1.0)
        );
    }
}
