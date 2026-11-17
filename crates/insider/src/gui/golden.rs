//! Golden images: the real app painted headlessly at a fixed size and time from scripted samples,
//! compared with PNGs in `tests/golden/`. `INSIDER_BLESS=1` rewrites them.

use std::path::{Path, PathBuf};

use insider_core::raw::{CpuTime, CpuTimes, NetKind, ProcessRecord};
use insider_core::{Frame as EngineFrame, History, RawSample, Value};

use super::font::Fonts;
use super::paint::Canvas;
use super::screen::{Screen, caps};
use crate::app::App;
use crate::settings::Settings;
use crate::testkit::{self, SEC};

const COLS: u16 = 110;
const ROWS: u16 = 34;
/// samples in the scripted history, 500 ms apart (the default speed)
const SAMPLES: u64 = 48;
const STEP_NS: u64 = SEC / 2;
/// largest per-channel difference that still counts as equal (float rounding across CPUs)
const CHANNEL_TOLERANCE: u8 = 8;
/// share of pixels allowed beyond the channel tolerance
const PIXEL_TOLERANCE: f64 = 0.005;

/// A deterministic busy curve in percent: two slow waves, 5–95 %.
fn busy_pct(k: u64, core: u64) -> u64 {
    let t = k as f64 + core as f64 * 3.0;
    let v = 50.0 + 30.0 * (t / 5.0).sin() + 15.0 * (t / 2.3).cos();
    v.clamp(5.0, 95.0).round() as u64
}

/// Odd PIDs above Linux's largest `pid_max` (Windows PIDs are multiples of 4, macOS's stay below
/// 100 000): never the test's own PID, which the page hides by default.
const PID0: u32 = 4_200_001;

fn procs(k: u64) -> Vec<ProcessRecord> {
    let p = |pid: u32, ppid: u32, name, mem: u64, per_step: u64| {
        let parent = if ppid == 0 { 0 } else { PID0 + ppid };
        testkit::proc_record(PID0 + pid, parent, name, mem, per_step * k)
    };
    vec![
        p(0, 0, "launchd", 40 << 20, 2_000_000),
        p(120, 0, "WindowServer", 900 << 20, 60_000_000),
        p(230, 0, "firefox", 2 << 30, 140_000_000),
        p(232, 230, "firefox-gpu", 700 << 20, 45_000_000),
        p(340, 0, "kernel_task", 1 << 30, 30_000_000),
        p(450, 0, "zsh", 12 << 20, 1_000_000),
        p(452, 450, "cargo", 300 << 20, 90_000_000),
        p(454, 452, "rustc", 1500 << 20, 220_000_000),
    ]
}

fn sample(k: u64) -> RawSample {
    let mut s = testkit::device_sample(
        k,
        &["disk0", "disk1"],
        &[("en0", NetKind::Wifi), ("en1", NetKind::Ethernet)],
    );
    // cumulative counters whose per-step deltas follow the busy curve
    let cum = |core: u64| (1..=k).map(|i| busy_pct(i, core)).sum::<u64>();
    s.cpu_times = Value::ok(CpuTimes {
        per_cpu: (0..4)
            .map(|c| {
                Value::ok(CpuTime {
                    busy: cum(c),
                    kernel: cum(c) / 4,
                    total: 100 * k,
                })
            })
            .collect(),
        aggregate: Value::not_supported(),
    });
    for (i, f) in s.net_ifs.value.iter_mut().enumerate() {
        let rx = (1..=k).map(|j| busy_pct(j, 7 + i as u64) << 14).sum::<u64>();
        f.rx_bytes = Value::ok(rx);
        f.tx_bytes = Value::ok(rx / 3);
    }
    s.processes = Value::ok(procs(k));
    s
}

/// The newest frame and its history after the scripted samples.
fn world() -> (EngineFrame, History) {
    testkit::frames((1..=SAMPLES).map(sample).collect(), 10 * SEC, STEP_NS)
        .pop()
        .expect("frames")
}

/// The app on `page` drawn and painted at 110×34 cells, scale 1.
fn render(page: &str, world: &(EngineFrame, History)) -> (Canvas, Vec<String>) {
    let fonts = Fonts::load().unwrap();
    let m = fonts.metrics(1.0);
    let px = (
        u32::from(COLS) * u32::from(m.width),
        u32::from(ROWS) * u32::from(m.height),
    );
    let mut screen = Screen::new(fonts, 1.0, px);
    assert_eq!(screen.grid(), (COLS, ROWS));
    let settings = Settings::default();
    let bg = crate::theme::Theme::new(settings.tint()).bg_rgb();
    let mut app = App::new(settings, caps(&screen.metrics, px, bg), Some(page));
    assert_eq!(app.page().slug(), page);
    app.resize(COLS);
    let (frame, history) = world;
    let ts = frame.snapshot.timestamp_ns;
    app.on_frame(frame.clone());
    app.now_ns = ts;
    screen.draw(&mut app, history);
    // the settings page shows the config path of whoever runs the test
    blank_after(&mut screen, SETTINGS_HINT);
    screen.paint(&app);
    let rows = screen.text_rows();
    (screen.canvas.clone(), rows)
}

/// The settings page's hint, followed by the settings file path.
const SETTINGS_HINT: &str = "←→/Enter change";

/// Blanks what follows `marker` on its row, up to the panel border.
fn blank_after(screen: &mut Screen, marker: &str) {
    let rows = screen.text_rows();
    let buf = screen.buffer_mut();
    for (y, row) in rows.iter().enumerate() {
        let Some(at) = row.find(marker) else {
            continue;
        };
        let start = (row[..at].chars().count() + marker.chars().count()) as u16;
        for x in start..buf.area.width {
            let c = &mut buf[(x, y as u16)];
            if c.symbol() == "│" {
                break;
            }
            c.set_symbol(" ");
        }
    }
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("golden")
}

fn write_png(path: &Path, c: &Canvas) {
    let file = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), c.width, c.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().unwrap();
    w.write_image_data(&c.to_rgba()).unwrap();
    w.finish().unwrap();
}

/// (width, height, RGBA bytes)
fn read_png(path: &Path) -> std::io::Result<(u32, u32, Vec<u8>)> {
    let file = std::fs::File::open(path)?;
    let mut dec = png::Decoder::new(std::io::BufReader::new(file));
    dec.set_transformations(png::Transformations::EXPAND);
    let mut reader = dec.read_info().map_err(std::io::Error::other)?;
    let mut buf = vec![0; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut buf).map_err(std::io::Error::other)?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        other => return Err(std::io::Error::other(format!("unexpected colour type {other:?}"))),
    };
    Ok((info.width, info.height, rgba))
}

/// x0, y0, x1, y1 inclusive
type Bounds = (u32, u32, u32, u32);

/// Pixels differing by more than the channel tolerance, the largest channel difference and the
/// bounding box of the differing pixels.
fn compare(actual: &[u8], expected: &[u8], width: u32) -> (usize, u8, Option<Bounds>) {
    let mut bad = 0;
    let mut worst = 0;
    let mut bbox: Option<Bounds> = None;
    for (i, (a, e)) in actual.chunks(4).zip(expected.chunks(4)).enumerate() {
        let d = a.iter().zip(e).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
        worst = worst.max(d);
        if d > CHANNEL_TOLERANCE {
            bad += 1;
            let (x, y) = (i as u32 % width, i as u32 / width);
            bbox = Some(bbox.map_or((x, y, x, y), |(x0, y0, x1, y1)| {
                (x0.min(x), y0.min(y), x1.max(x), y1.max(y))
            }));
        }
    }
    (bad, worst, bbox)
}

fn check(page: &str, world: &(EngineFrame, History), must_show: &[&str]) {
    let (canvas, rows) = render(page, world);
    let text = rows.join("\n");
    for s in must_show {
        assert!(text.contains(s), "{page}: {s:?} missing from\n{text}");
    }
    let path = golden_dir().join(format!("{page}.png"));
    if std::env::var_os("INSIDER_BLESS").is_some_and(|v| v == "1") {
        std::fs::create_dir_all(golden_dir()).unwrap();
        write_png(&path, &canvas);
        return;
    }
    let (w, h, expected) =
        read_png(&path).unwrap_or_else(|e| panic!("{}: {e}; run with INSIDER_BLESS=1 to create it", path.display()));
    let actual_path = std::env::temp_dir().join(format!("insider-golden-{page}.actual.png"));
    if (w, h) != (canvas.width, canvas.height) {
        write_png(&actual_path, &canvas);
        panic!(
            "{page}: size {}x{} != golden {w}x{h}; actual in {}",
            canvas.width,
            canvas.height,
            actual_path.display()
        );
    }
    let (bad, worst, bbox) = compare(&canvas.to_rgba(), &expected, w);
    let total = (w * h) as usize;
    if bad as f64 > total as f64 * PIXEL_TOLERANCE {
        write_png(&actual_path, &canvas);
        panic!(
            "{page}: {bad} of {total} pixels ({:.2} %) differ by more than {CHANNEL_TOLERANCE} \
             (worst {worst}, box {bbox:?}); actual in {}; INSIDER_BLESS=1 rewrites the golden",
            bad as f64 * 100.0 / total as f64,
            actual_path.display()
        );
    }
}

#[test]
fn golden_pages() {
    let world = world();
    check("summary", &world, &["SUMMARY", "Performance", "Processes"]);
    check("performance", &world, &["PERFORMANCE"]);
    check("processes", &world, &["PROCESSES", "firefox"]);
    check("settings", &world, &["SETTINGS"]);
}

#[test]
fn render_is_deterministic() {
    let world = world();
    let (a, _) = render("summary", &world);
    let (b, _) = render("summary", &world);
    assert_eq!(compare(&a.to_rgba(), &b.to_rgba(), a.width).0, 0);
}

#[test]
fn compare_counts_and_bounds() {
    let e = vec![10u8; 4 * 6];
    let mut a = e.clone();
    a[4 * 4] = 10 + CHANNEL_TOLERANCE;
    assert_eq!(compare(&a, &e, 3).0, 0);
    a[4 * 4 + 1] = 30;
    a[4] = 0;
    assert_eq!(compare(&a, &e, 3), (2, 20, Some((1, 0, 1, 1))));
}
