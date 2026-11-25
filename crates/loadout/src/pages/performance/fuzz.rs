//! Regression: every page draws at every size, with and without a frame and images, without panicking.

use std::sync::Arc;
use std::time::Duration;

use loadout_core::engine::ManualClock;
use loadout_core::raw::{
    CpuStatic, CpuTime, CpuTimes, DiskRecord, Memory, NetIfRecord, NetKind, ProcStatus, ProcessRecord, SystemInfo,
};
use loadout_core::{Engine, EngineConfig, FakeProvider, Frame as EngineFrame, History, RawSample, UpdateSpeed, Value};
use loadout_kitty::Caps;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use crate::gfx::{GraphView, Slots};
use crate::page::Ctx;
use crate::settings::Settings;
use crate::theme::Theme;

const SEC: u64 = 1_000_000_000;

fn sample(k: u64) -> RawSample {
    let cpu = |i: u64| {
        Value::ok(CpuTime {
            busy: k * (30 + 5 * i),
            kernel: k * 7,
            total: k * 100,
        })
    };
    let procs = (1..40u32)
        .map(|pid| ProcessRecord {
            pid,
            ppid: Value::ok(pid / 3),
            start_time: u64::from(pid),
            name: Value::ok(format!("process-with-a-long-name-{pid}")),
            user: Value::ok("someone".into()),
            path: Value::ok(format!("/usr/libexec/p{pid}")),
            status: ProcStatus::Running,
            user_time_ns: Value::ok(k * u64::from(pid) * 1_000_000),
            kernel_time_ns: Value::ok(0),
            mem: Value::ok(u64::from(pid) << 24),
            threads: Value::ok(i64::from(pid)),
            ..ProcessRecord::default()
        })
        .collect();
    RawSample {
        cpu_times: Value::ok(CpuTimes {
            per_cpu: (0..8).map(cpu).collect(),
            aggregate: Value::not_supported(),
        }),
        cpu_static: Value::ok(CpuStatic {
            logical_count: Value::ok(8),
            class_hint: (0..8).map(|i| Value::ok(if i < 4 { 2 } else { 1 })).collect(),
            model: Value::ok("Fuzz CPU".into()),
            ..CpuStatic::default()
        }),
        memory: Value::ok(Memory {
            total: Value::ok(16 << 30),
            available: Value::ok(5 << 30),
            wired: Value::ok(2 << 30),
            compressed: Value::ok(1 << 30),
            cached: Value::ok(3 << 30),
            ..Memory::default()
        }),
        processes: Value::ok(procs),
        disks: Value::ok(vec![DiskRecord {
            id: "disk0".into(),
            read_bytes: Value::ok(k << 22),
            write_bytes: Value::ok(k << 21),
            busy_time_ns: Value::ok(k * 100_000_000),
            ..DiskRecord::default()
        }]),
        net_ifs: Value::ok(vec![NetIfRecord {
            name: "en0".into(),
            kind: Value::ok(NetKind::Wifi),
            up: Value::ok(true),
            rx_bytes: Value::ok(k << 20),
            tx_bytes: Value::ok(k << 18),
            ..NetIfRecord::default()
        }]),
        system: Value::ok(SystemInfo {
            uptime_s: Value::ok(3_600_000),
            hostname: Value::ok("a-rather-long-host-name.local".into()),
            ..SystemInfo::default()
        }),
        ..RawSample::default()
    }
}

fn world() -> (EngineFrame, History) {
    let clock = ManualClock::new(10 * SEC);
    let provider = FakeProvider::new([sample(1), sample(2), sample(3)]);
    let config = EngineConfig {
        speed: UpdateSpeed::Paused,
        clock: Arc::new(clock.clone()),
        ..EngineConfig::default()
    };
    let engine = Engine::start(Box::new(provider), config).unwrap();
    let wait = Duration::from_secs(10);
    let mut last = None;
    for _ in 0..3 {
        engine.refresh();
        last = engine.recv_timeout(wait);
        clock.advance(SEC);
    }
    let history = engine.history().read().clone();
    engine.shutdown();
    (last.expect("frame"), history)
}

/// page layout switch points (body cells): performance WIDE_MIN 100 and 60-column halves, summary
/// WIDE 150, 56 / 50 columns and the 16-column card floor; heights: inspector 12, memory extras 10, 8
const WIDTH_SWITCHES: [u16; 6] = [16, 50, 56, 60, 100, 150];
const HEIGHT_SWITCHES: [u16; 3] = [8, 10, 12];
/// chrome around the page body in the full app: block border 2, sidebar 18 (+2 border)
const CHROME: [u16; 3] = [0, 2, 20];

fn band(switches: &[u16], max: u16) -> Vec<u16> {
    let mut v = Vec::new();
    for &t in switches {
        for c in CHROME {
            let at = t + c;
            v.extend(at.saturating_sub(2)..=(at + 2).min(max));
        }
    }
    v
}

fn coarse(max: u16) -> Vec<u16> {
    (0..=max).step_by(17).chain([1, 2, 3, max]).collect()
}

const MAX_W: u16 = 200;
const MAX_H: u16 = 60;

/// the full 0..=40 square
fn square() -> Vec<(u16, u16)> {
    (0..=40u16).flat_map(|w| (0..=40u16).map(move |h| (w, h))).collect()
}

/// a band around the 0..=40 diagonal (|w − 2h| ≤ 3: cells are about 1:2)
fn diagonal() -> Vec<(u16, u16)> {
    square()
        .into_iter()
        .filter(|&(w, h)| (i32::from(w) - 2 * i32::from(h)).abs() <= 3 || w == h)
        .collect()
}

/// `small` sizes, each width switch band (±2, also with the chrome added) against the coarse
/// heights, each height switch band against the coarse widths, and a step-17 grid to 200×60
fn sizes_with(small: Vec<(u16, u16)>) -> Vec<(u16, u16)> {
    let (cw, ch) = (coarse(MAX_W), coarse(MAX_H));
    let mut out = small;
    for w in band(&WIDTH_SWITCHES, MAX_W) {
        out.extend(ch.iter().map(|&h| (w, h)));
    }
    for h in band(&HEIGHT_SWITCHES, MAX_H) {
        out.extend(cw.iter().map(|&w| (w, h)));
    }
    for &w in &cw {
        out.extend(ch.iter().map(|&h| (w, h)));
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn sizes() -> Vec<(u16, u16)> {
    sizes_with(square())
}

fn panic_text(e: &(dyn std::any::Any + Send)) -> String {
    e.downcast_ref::<String>()
        .cloned()
        .or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_string()))
        .unwrap_or_default()
}

fn pages_at_every_size(frame: Option<&EngineFrame>, history: &History, images: bool) {
    let theme = Theme::default();
    let settings = Settings::default();
    let caps = Caps::default();
    let view = GraphView {
        shown_ns: frame.map_or(0, |f| f.snapshot.timestamp_ns),
        ..GraphView::default()
    };
    // the buffer must hold every test size: a page only ever gets an area inside the frame
    let mut term = Terminal::new(TestBackend::new(MAX_W, MAX_H)).unwrap();
    assert!(sizes().iter().all(|&(w, h)| w <= MAX_W && h <= MAX_H));
    let mut pages = crate::pages::all();
    // images on: the raster is the slow part, so only the diagonal band of the small square
    let sizes = if images { sizes_with(diagonal()) } else { sizes() };
    for &(w, h) in &sizes {
        for page in pages.iter_mut() {
            // tiny cells keep the raster cheap; layout is in cells and unaffected
            let mut slots = Slots::new(images, Some((2, 4)));
            let mut gauges = crate::odometer::Gauges::new();
            let mut f = term.get_frame();
            let mut ctx = Ctx {
                frame,
                history,
                theme: &theme,
                slots: &mut slots,
                settings: &settings,
                caps: &caps,
                view,
                bloom: 0.6,
                filter: "",
                focused: true,
                now_ns: 0,
                gauges: &mut gauges,
                window_blur: None,
            };
            // a filtered draw on every third size covers the match path
            if (w + h) % 3 == 0 {
                ctx.filter = "4";
            }
            let title = page.title();
            let drawn = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                page.draw(&mut f, Rect::new(0, 0, w, h), &mut ctx);
            }));
            if let Err(e) = drawn {
                panic!(
                    "{title} panicked at {w}x{h} (frame {}, images {}): {}",
                    frame.is_some(),
                    images,
                    panic_text(e.as_ref())
                );
            }
        }
    }
}

#[test]
fn every_page_draws_at_every_size() {
    let (frame, history) = world();
    let empty = History::default();
    // the four combinations in parallel to keep the wall time low
    std::thread::scope(|s| {
        let jobs = [
            (Some(&frame), &history, false),
            (Some(&frame), &history, true),
            (None, &empty, false),
            (None, &empty, true),
        ];
        let handles: Vec<_> = jobs
            .into_iter()
            .map(|(f, h, images)| s.spawn(move || pages_at_every_size(f, h, images)))
            .collect();
        for h in handles {
            if let Err(e) = h.join() {
                panic!("{}", panic_text(e.as_ref()));
            }
        }
    });
}

#[test]
fn chrome_and_overlays_draw_at_every_size() {
    use crate::app::App;
    use crate::keymap::Action;
    let (frame, history) = world();
    let caps = Caps {
        kitty_graphics: true,
        cell_px: Some((2, 4)),
        ..Caps::default()
    };
    // images on here, so the small square is the diagonal band (the pages test covers the rest)
    let sizes = sizes_with(diagonal());
    // overlays and chrome at every size (each page as the background in turn), in parallel
    std::thread::scope(|s| {
        let handles: Vec<_> = [
            (None, 0),
            (Some(Action::Help), 1),
            (Some(Action::Palette), 2),
            (None, 3),
        ]
        .into_iter()
        .map(|(overlay, page)| {
            let (caps, frame, history, sizes) = (caps.clone(), frame.clone(), &history, &sizes);
            s.spawn(move || {
                let mut app = App::new(Settings::default(), caps, None);
                app.on_frame(frame);
                app.go_page(page);
                if let Some(a) = &overlay {
                    app.run_action(a);
                }
                let mut term = Terminal::new(TestBackend::new(1, 1)).unwrap();
                for &(w, h) in sizes {
                    term.resize(Rect::new(0, 0, w, h)).unwrap();
                    let drawn = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        term.draw(|f| app.draw(f, history)).unwrap();
                    }));
                    if let Err(e) = drawn {
                        panic!(
                            "app on page {page} with overlay {overlay:?} panicked at {w}x{h}: {}",
                            panic_text(e.as_ref())
                        );
                    }
                }
            })
        })
        .collect();
        for h in handles {
            if let Err(e) = h.join() {
                panic!("{}", panic_text(e.as_ref()));
            }
        }
    });
}
