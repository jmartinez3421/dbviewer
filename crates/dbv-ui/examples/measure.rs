//! Mide la aplicación completa. Tarda alrededor de un minuto.
//!
//! `cargo run --release -p dbv-ui --example measure` usa el motor simulado.
//! Admite otra consulta grande, como `rows 50000 17`.
//! `… --example measure -- <dirección> <consulta grande> <consulta lenta>` usa un
//! servidor real, con la contraseña en `DBV_PASSWORD`.
//!
//! Lee la consulta grande hasta el final sin dejar de desplazarse, recorre el
//! resultado de varias formas y cancela la consulta lenta veinte veces.

use std::{
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use dbv_app::tab::{Phase, Tab};
use dbv_core::{
    connector::{Credentials, Target},
    results::{Limits, ResultStore},
};
use dbv_driver_mock::{MockConnector, Profile};
use dbv_storage::spill::EncryptedSpills;
use dbv_ui::{
    connection::{self, Connection},
    query::{self, QueryView},
};
use gpui_kit::{
    App, AppContext as _, Entity, TaskExt as _, Window, WindowOptions, point,
    profiler::{self, FrameEvent, FrameTimingCollector},
    px,
};

const FRAMES: usize = 300;
const WARMUP: usize = 30;
const CANCELS: usize = 20;
const MB: f64 = 1024.0 * 1024.0;

/// Desplazamiento por fotograma, en píxeles.
const SCROLLS: [(&str, f32, f32); 4] = [
    ("Vertical", 0., 40.),
    ("Saltos de página", 0., 20_000.),
    ("Horizontal", 10., 0.),
    ("Diagonal", 10., 40.),
];

#[derive(Clone, Copy)]
enum Step {
    Reading,
    Scrolling(usize),
    /// Espera a que la consulta lenta esté en marcha.
    Starting(usize),
    /// Se canceló en ese instante y aún no se ha visto en pantalla.
    Cancelling(usize, Instant),
    Settling(usize),
}

struct Measure {
    view: Entity<QueryView>,
    slow: String,
    step: Step,
    frame: usize,
    started: Instant,
    collector: FrameTimingCollector,
    draws: Vec<Duration>,
    presents: Vec<Instant>,
    page_memory: usize,
    reactions: Vec<Duration>,
    completions: Vec<Duration>,
    cancelled_at: Instant,
    rss: Arc<AtomicU64>,
}

impl Measure {
    fn tick(mut self, window: &mut Window, cx: &mut App) {
        for event in self.collector.collect_unseen() {
            match event {
                FrameEvent::Draw(t) => self.draws.push(t.draw_end - t.draw_start),
                FrameEvent::Present(t) => self.presents.push(t.present_end),
            }
        }
        self.frame += 1;
        let snapshot = self.view.read(cx).tab().snapshot();
        let memory = snapshot.results.first().map_or(0, |set| set.memory());
        self.page_memory = self.page_memory.max(memory);
        match self.step {
            Step::Reading => {
                self.scroll(f32::MAX, 0., cx);
                if let Phase::Finished(outcome) = snapshot.phase {
                    let rows = snapshot
                        .results
                        .first()
                        .map_or(0, |set| set.view(0..0).total_rows);
                    println!(
                        "Lectura: {rows} filas en {:.1} s ({outcome:?})",
                        self.started.elapsed().as_secs_f64()
                    );
                    self.report("Leyendo");
                    self.enter(Step::Scrolling(0));
                }
            }
            Step::Scrolling(index) => {
                if self.frame == WARMUP {
                    self.draws.clear();
                    self.presents.clear();
                }
                let (name, dx, dy) = SCROLLS[index];
                let n = self.frame as f32;
                self.scroll(dy * n, dx * n, cx);
                if self.frame == WARMUP + FRAMES {
                    self.report(name);
                    if index + 1 < SCROLLS.len() {
                        self.enter(Step::Scrolling(index + 1));
                    } else {
                        println!(
                            "Memoria máxima de las páginas: {:.1} MB",
                            self.page_memory as f64 / MB
                        );
                        self.start_slow(0, cx);
                    }
                }
            }
            Step::Starting(n) => {
                // Un tiempo con la consulta en marcha, como haría una persona.
                if snapshot.phase == Phase::Running && self.frame > 10 {
                    self.cancelled_at = Instant::now();
                    self.view.update(cx, |view, cx| view.cancel(cx));
                    self.enter(Step::Cancelling(n, self.cancelled_at));
                }
            }
            Step::Cancelling(n, at) => {
                if let Some(seen) = self.presents.iter().find(|present| **present > at) {
                    self.reactions.push(*seen - at);
                    self.enter(Step::Settling(n));
                }
            }
            Step::Settling(n) => {
                if matches!(snapshot.phase, Phase::Finished(_)) {
                    self.completions.push(self.cancelled_at.elapsed());
                    if n + 1 == CANCELS {
                        summary("Cancelar: cambio visible", &self.reactions);
                        summary("Cancelar: consulta terminada", &self.completions);
                        let rss = self.rss.load(Ordering::Relaxed);
                        println!("Memoria máxima del proceso: {:.0} MB", rss as f64 / 1024.);
                        cx.quit();
                        return;
                    }
                    self.start_slow(n + 1, cx);
                }
            }
        }
        window.on_next_frame(move |window, cx| self.tick(window, cx));
        window.refresh();
    }

    fn enter(&mut self, step: Step) {
        self.step = step;
        self.frame = 0;
        self.draws.clear();
        self.presents.clear();
    }

    fn start_slow(&mut self, n: usize, cx: &mut App) {
        assert!(self.view.read(cx).tab().run(&self.slow));
        self.enter(Step::Starting(n));
    }

    fn scroll(&self, down: f32, right: f32, cx: &mut App) {
        let table = self.view.read(cx).table().clone();
        table.update(cx, |table, cx| {
            let vertical = table.vertical_scroll_handle.0.borrow().base_handle.clone();
            let y = px(down).min(vertical.max_offset().y);
            vertical.set_offset(point(vertical.offset().x, -y));
            let horizontal = &table.horizontal_scroll_handle;
            let x = px(right).min(horizontal.max_offset().x);
            horizontal.set_offset(point(-x, horizontal.offset().y));
            cx.notify();
        });
    }

    fn report(&self, name: &str) {
        let intervals: Vec<_> = self.presents.windows(2).map(|w| w[1] - w[0]).collect();
        summary(&format!("{name}: dibujo"), &self.draws);
        summary(&format!("{name}: intervalo"), &intervals);
    }
}

fn summary(name: &str, samples: &[Duration]) {
    let mut ms: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1e3).collect();
    ms.sort_by(f64::total_cmp);
    let Some(max) = ms.last() else {
        println!("{name:<30} sin muestras");
        return;
    };
    let at = |p: f64| ms[((p * ms.len() as f64).ceil() as usize).clamp(1, ms.len()) - 1];
    println!(
        "{name:<30} n={:<5} p50={:.2} p99={:.2} max={max:.2} ms",
        ms.len(),
        at(0.5),
        at(0.99)
    );
}

/// Consulta al sistema la memoria del proceso cada medio segundo.
fn watch_memory() -> Arc<AtomicU64> {
    let peak = Arc::new(AtomicU64::new(0));
    let shared = peak.clone();
    std::thread::spawn(move || {
        let pid = std::process::id().to_string();
        loop {
            let output = Command::new("ps").args(["-o", "rss=", "-p", &pid]).output();
            let text = output.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
            if let Ok(Ok(kb)) = text.map(|text| text.parse()) {
                shared.fetch_max(kb, Ordering::Relaxed);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    peak
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mock = || Connection {
        connector: Arc::new(MockConnector::new(Profile::Relational)),
        target: Target::default(),
        credentials: Credentials::default(),
    };
    let (connection, large, slow) = match &args[..] {
        [address, large, slow] => {
            let password = std::env::var("DBV_PASSWORD").unwrap_or_default();
            let connection = connection::parse(address, &password).expect("dirección");
            (connection, large.as_str(), slow.as_str())
        }
        [large] => (mock(), large.as_str(), "sleep 600000"),
        _ => (mock(), "rows 1000000 17", "sleep 600000"),
    };
    let (large, slow) = (large.to_owned(), slow.to_owned());
    let runtime = tokio::runtime::Runtime::new().expect("hilos");
    let spills = EncryptedSpills::new(std::env::temp_dir(), EncryptedSpills::DEFAULT_LIMIT);
    let store = Arc::new(ResultStore::new(Limits::default(), Box::new(spills)));
    let tab = Tab::open(
        runtime.handle(),
        connection.connector,
        connection.target,
        connection.credentials,
        store,
    );
    let rss = watch_memory();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            query::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                let view = cx.new(|cx| QueryView::new(tab, &large, window, cx));
                profiler::set_trace_enabled(true);
                assert!(view.read(cx).tab().run(&large));
                let now = Instant::now();
                let measure = Measure {
                    view: view.clone(),
                    slow,
                    step: Step::Reading,
                    frame: 0,
                    started: now,
                    collector: FrameTimingCollector::new(),
                    draws: Vec::new(),
                    presents: Vec::new(),
                    page_memory: 0,
                    reactions: Vec::new(),
                    completions: Vec::new(),
                    cancelled_at: now,
                    rss,
                };
                window.on_next_frame(move |window, cx| measure.tick(window, cx));
                view
            })
            .detach_and_log_err(cx);
        });
}
