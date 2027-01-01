//! Prueba desechable de la tabla de GPUI Kit.
//!
//! `cargo run --release -p spike-grid` abre la tabla para probarla a mano.
//! `cargo run --release -p spike-grid -- --bench` la desplaza sola y mide cada fotograma.
//! Con `--full-text` se maquetan los textos largos enteros, para comparar.

mod data;
mod stats;

use std::{
    ops::Range,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Pixels, Render,
    Styled as _, TaskExt as _, Window, WindowOptions,
    component::table::{Column, DataTable, TableDelegate, TableState},
    div, point,
    profiler::{self, FrameEvent, FrameTimingCollector},
    px,
};

const ROWS: usize = 1_000_000;
const COLS: usize = 100;
const FRAMES: usize = 300;
/// Los primeros fotogramas compilan sombreadores y llenan la caché de glifos.
const WARMUP: usize = 30;

/// Caracteres que se envían a maquetar: los que caben en la columna, con margen.
const PREVIEW_CHARS: usize = 32;

struct Synthetic {
    full_text: bool,
}

impl TableDelegate for Synthetic {
    fn columns_count(&self, _: &App) -> usize {
        COLS
    }

    fn rows_count(&self, _: &App) -> usize {
        ROWS
    }

    fn column(&self, col: usize, _: &App) -> Column {
        Column::new(format!("c{col}"), format!("columna_{col}")).width(px(140.))
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let mut text = data::cell(row, col).unwrap_or_else(|| "NULL".into());
        if !self.full_text
            && let Some((end, _)) = text.char_indices().nth(PREVIEW_CHARS)
        {
            text.truncate(end);
        }
        div().truncate().child(text)
    }
}

#[derive(Clone, Copy, Debug)]
enum Scenario {
    Vertical,
    PageJumps,
    Horizontal,
    Diagonal,
}

impl Scenario {
    const ALL: [Self; 4] = [
        Self::Vertical,
        Self::PageJumps,
        Self::Horizontal,
        Self::Diagonal,
    ];

    /// Desplazamiento por fotograma, en píxeles.
    fn step(self) -> (f32, f32) {
        match self {
            Self::Vertical => (0., 40.),
            Self::PageJumps => (0., 20_000.),
            Self::Horizontal => (25., 0.),
            Self::Diagonal => (25., 40.),
        }
    }
}

struct Spike {
    table: Entity<TableState<Synthetic>>,
}

impl Spike {
    fn scroll(&self, x: Pixels, y: Pixels, cx: &mut App) {
        self.table.update(cx, |table, cx| {
            let vertical = table.vertical_scroll_handle.0.borrow().base_handle.clone();
            vertical.set_offset(point(vertical.offset().x, -y));
            let horizontal = &table.horizontal_scroll_handle;
            horizontal.set_offset(point(-x, horizontal.offset().y));
            cx.notify();
        });
    }

    fn visible(&self, cx: &App) -> (Range<usize>, Range<usize>) {
        let range = self.table.read(cx).visible_range();
        (range.rows().clone(), range.cols().clone())
    }

    /// GPUI guarda las posiciones en `f32`: con muchas filas, los desplazamientos
    /// pequeños se pierden. Devuelve los píxeles avanzados tras pedir 20 pasos de 1 px
    /// cerca del final de la tabla.
    fn small_steps_near_end(&self, cx: &App) -> f32 {
        let table = self.table.read(cx);
        let handle = table.vertical_scroll_handle.0.borrow().base_handle.clone();
        let start = -handle.max_offset().y + px(1_000.);
        handle.set_offset(point(px(0.), start));
        for _ in 0..20 {
            handle.set_offset(handle.offset() - point(px(0.), px(1.)));
        }
        (start - handle.offset().y).as_f32()
    }
}

impl Render for Spike {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(DataTable::new(&self.table))
    }
}

struct Bench {
    view: Entity<Spike>,
    scenario: usize,
    frame: usize,
    collector: FrameTimingCollector,
    draws: Vec<Duration>,
    presents: Vec<Instant>,
}

impl Bench {
    fn tick(mut self, window: &mut Window, cx: &mut App) {
        for event in self.collector.collect_unseen() {
            match event {
                FrameEvent::Draw(t) => self.draws.push(t.draw_end - t.draw_start),
                FrameEvent::Present(t) => self.presents.push(t.present_end),
            }
        }
        if self.frame == WARMUP {
            self.draws.clear();
            self.presents.clear();
        }
        let scenario = Scenario::ALL[self.scenario];
        if self.frame == WARMUP + FRAMES {
            self.report(scenario, cx);
            self.scenario += 1;
            self.frame = 0;
            if self.scenario == Scenario::ALL.len() {
                let moved = self.view.read(cx).small_steps_near_end(cx);
                println!("Precisión al final: 20 pasos de 1 px avanzan {moved} px");
                cx.quit();
                return;
            }
        }
        let (dx, dy) = Scenario::ALL[self.scenario].step();
        let n = self.frame as f32;
        self.view
            .update(cx, |view, cx| view.scroll(px(dx * n), px(dy * n), cx));
        self.frame += 1;
        window.on_next_frame(move |window, cx| self.tick(window, cx));
        window.refresh();
    }

    fn report(&self, scenario: Scenario, cx: &App) {
        let intervals: Vec<_> = self.presents.windows(2).map(|w| w[1] - w[0]).collect();
        let (rows, cols) = self.view.read(cx).visible(cx);
        println!("{scenario:?}: filas visibles {rows:?}, columnas {cols:?}");
        for (name, samples) in [("dibujo", &self.draws), ("intervalo", &intervals)] {
            match stats::summarize(samples) {
                Some(s) => println!(
                    "  {name:<10} n={:<4} p50={:.2} p95={:.2} p99={:.2} max={:.2} ms",
                    s.frames, s.p50, s.p95, s.p99, s.max
                ),
                None => println!("  {name:<10} sin muestras"),
            }
        }
    }
}

fn main() {
    let has = |flag: &str| std::env::args().any(|arg| arg == flag);
    let bench = has("--bench");
    let full_text = has("--full-text");
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                let table = cx.new(|cx| TableState::new(Synthetic { full_text }, window, cx));
                let view = cx.new(|_| Spike { table });
                if bench {
                    profiler::set_trace_enabled(true);
                    let state = Bench {
                        view: view.clone(),
                        scenario: 0,
                        frame: 0,
                        collector: FrameTimingCollector::new(),
                        draws: Vec::new(),
                        presents: Vec::new(),
                    };
                    window.on_next_frame(move |window, cx| state.tick(window, cx));
                }
                view
            })
            .detach_and_log_err(cx);
        });
}
