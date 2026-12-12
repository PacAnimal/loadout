//! Golden images: the real app painted headlessly at a fixed size and time from scripted samples,
//! compared with PNGs in `tests/golden/`. `LOADOUT_BLESS=1` rewrites them.

use std::path::{Path, PathBuf};

use loadout_core::raw::{CpuTime, CpuTimes, NetKind, ProcessRecord};
use loadout_core::{Frame as EngineFrame, History, RawSample, Value};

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
    render_with(page, world, None, crate::themes::DEFAULT)
}

/// [`render`] on the GPU with `renderer` when given (the frame read back from it).
fn render_with(
    page: &str,
    world: &(EngineFrame, History),
    renderer: Option<super::gpu::Renderer>,
    theme: &str,
) -> (Canvas, Vec<String>) {
    let fonts = golden_fonts();
    let m = fonts.metrics(1.0);
    let px = (
        u32::from(COLS) * u32::from(m.width) + 2 * m.pad,
        u32::from(ROWS) * u32::from(m.height) + 2 * m.pad,
    );
    let mut screen = Screen::new(fonts, 1.0, px);
    if let Some(r) = renderer {
        screen.use_gpu(r);
    }
    assert_eq!(screen.grid(), (COLS, ROWS));
    let settings = Settings {
        theme: theme.into(),
        ..Settings::default()
    };
    let bg = crate::theme::Theme::for_settings(&settings).bg_rgb();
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
    (screen.frame().expect("the frame"), rows)
}

/// The fonts the goldens are painted with: macOS kitty's cells on every OS, so one golden holds.
fn golden_fonts() -> Fonts {
    let mut f = Fonts::load().unwrap();
    f.coretext = true;
    f
}

/// The headless GPU renderer: an adapter is required, so its absence fails the test with what
/// the machine offers instead.
pub fn test_renderer() -> super::gpu::Renderer {
    super::gpu::headless().unwrap_or_else(|e| panic!("GPU renderer unavailable: {e}"))
}

/// Fails unless `gpu` matches `cpu` within the golden tolerance; writes both on failure. Colour
/// only: the CPU painter is opaque, the GPU frame's opacity is checked on its own.
fn assert_same(what: &str, gpu: &Canvas, cpu: &Canvas) {
    assert_eq!((gpu.width, gpu.height), (cpu.width, cpu.height), "{what}: size");
    let colour = |c: &Canvas| {
        Canvas {
            alpha: Vec::new(),
            ..c.clone()
        }
        .to_rgba()
    };
    let (bad, worst, bbox) = compare(&colour(gpu), &colour(cpu), cpu.width);
    let total = (cpu.width * cpu.height) as usize;
    if bad as f64 > total as f64 * PIXEL_TOLERANCE {
        let dir = std::env::temp_dir();
        let (g, c) = (
            dir.join(format!("loadout-gpu-{what}.png")),
            dir.join(format!("loadout-cpu-{what}.png")),
        );
        write_png(&g, gpu);
        write_png(&c, cpu);
        panic!(
            "{what}: {bad} of {total} pixels ({:.2} %) differ by more than {CHANNEL_TOLERANCE} (worst {worst}, \
             box {bbox:?}); gpu {}, cpu {}",
            bad as f64 * 100.0 / total as f64,
            g.display(),
            c.display()
        );
    }
}

#[test]
fn gpu_matches_cpu_on_every_page() {
    let world = world();
    let r = test_renderer();
    eprintln!("renderer: {}", super::gpu::describe(r.info()));
    let mut renderer = Some(r);
    for page in ["summary", "performance", "processes", "settings"] {
        let (cpu, _) = render(page, &world);
        let (gpu, _) = render_with(page, &world, renderer.take(), crate::themes::DEFAULT);
        assert_same(page, &gpu, &cpu);
        renderer = Some(test_renderer());
    }
}

#[test]
fn a_lost_gpu_device_falls_back_to_the_cpu_painter() {
    let world = world();
    let fonts = golden_fonts();
    let m = fonts.metrics(1.0);
    let px = (
        u32::from(COLS) * u32::from(m.width) + 2 * m.pad,
        u32::from(ROWS) * u32::from(m.height) + 2 * m.pad,
    );
    let mut screen = Screen::new(fonts, 1.0, px);
    screen.use_gpu(test_renderer());
    let settings = Settings::default();
    let bg = crate::theme::Theme::for_settings(&settings).bg_rgb();
    let mut app = App::new(settings, caps(&screen.metrics, px, bg), Some("summary"));
    app.resize(COLS);
    app.on_frame(world.0.clone());
    app.now_ns = world.0.snapshot.timestamp_ns;
    screen.draw(&mut app, &world.1);
    assert!(screen.fall_back_if_failed().is_none(), "a working GPU stays");
    // the driver resets: the device is gone, and drawing on it must not panic
    screen.gpu().expect("on the GPU").destroy_device();
    screen.paint(&app);
    let reason = screen.fall_back_if_failed().expect("the loss is noticed");
    assert!(reason.contains("lost") || reason.contains("error"), "{reason}");
    assert!(screen.gpu().is_none());
    assert!(screen.fall_back_if_failed().is_none(), "reported once");
    // the CPU painter takes over with the whole frame
    screen.draw(&mut app, &world.1);
    let (cpu, _) = render("summary", &world);
    assert_same("after-device-loss", &screen.frame().unwrap(), &cpu);
}

#[test]
fn gpu_scrolls_graphs_as_the_cpu_does() {
    // the Performance page while the graph clock runs toward the newest sample: the rasters stay,
    // each frame warps them to the clock, and the shader's warp must show what the CPU warp shows
    let frames = testkit::frames((1..=SAMPLES).map(sample).collect(), 10 * SEC, STEP_NS);
    let (prev, newest) = (&frames[frames.len() - 2], &frames[frames.len() - 1]);
    let fonts = golden_fonts;
    let m = fonts().metrics(1.0);
    let px = (
        u32::from(COLS) * u32::from(m.width) + 2 * m.pad,
        u32::from(ROWS) * u32::from(m.height) + 2 * m.pad,
    );
    let make = |gpu: bool| {
        let mut screen = Screen::new(fonts(), 1.0, px);
        if gpu {
            screen.use_gpu(test_renderer());
        }
        let settings = Settings {
            graph_scroll: crate::settings::GraphScroll::Smooth,
            ..Settings::default()
        };
        let bg = crate::theme::Theme::for_settings(&settings).bg_rgb();
        let mut app = App::new(settings, caps(&screen.metrics, px, bg), Some("performance"));
        app.resize(COLS);
        let t0 = prev.0.snapshot.timestamp_ns;
        app.on_frame(prev.0.clone());
        app.clock.on_sample_at(t0, t0);
        // the newest sample arrives; the clock then runs toward it
        app.on_frame(newest.0.clone());
        app.clock.on_sample_at(newest.0.snapshot.timestamp_ns, t0);
        (screen, app, t0)
    };
    let (mut cpu, mut app_c, t0) = make(false);
    let (mut gpu, mut app_g, _) = make(true);
    let mut shown = Vec::new();
    let mut last: Option<Canvas> = None;
    let mut moved = 0;
    for step_ms in [0u64, 16, 33, 50, 100, 170, 260, 380, 499] {
        for (screen, app) in [(&mut cpu, &mut app_c), (&mut gpu, &mut app_g)] {
            app.clock.tick(t0 + step_ms * 1_000_000);
            app.now_ns = t0 + step_ms * 1_000_000;
            screen.draw(app, &newest.1);
            screen.paint(app);
        }
        assert_eq!(app_c.clock.shown(), app_g.clock.shown());
        shown.push(app_c.clock.shown());
        let c = cpu.frame().unwrap();
        let g = gpu.frame().unwrap();
        assert_same(&format!("performance-{step_ms}ms"), &g, &c);
        // inside the graphs the warp alone decides: every pixel within 2 levels
        for slot in &app_c.slots.items {
            let (x0, y0) = m.origin(slot.area.x, slot.area.y);
            let (x0, y0) = (x0 as u32, y0 as u32);
            let (w, h) = (
                u32::from(slot.area.width) * u32::from(m.width),
                u32::from(slot.area.height) * u32::from(m.height),
            );
            for y in y0..(y0 + h).min(c.height) {
                for x in x0..(x0 + w).min(c.width) {
                    let (a, b) = (c.get(x, y).unwrap(), g.get(x, y).unwrap());
                    let d = a.iter().zip(&b).map(|(p, q)| p.abs_diff(*q)).max().unwrap();
                    assert!(d <= 2, "{step_ms} ms, {} at ({x},{y}): cpu {a:?} gpu {b:?}", slot.key);
                }
            }
        }
        moved += usize::from(last.as_ref().is_some_and(|l| l.pixels != c.pixels));
        last = Some(c);
    }
    assert!(
        moved >= 6,
        "the graphs scrolled between the steps ({moved} changed frames, clock {shown:?})"
    );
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
    std::fs::write(path, c.to_png().unwrap()).unwrap();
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
    check_themed(page, crate::themes::DEFAULT, world, must_show);
}

/// [`check`] in `theme`; the golden is `<page>.png` for the default theme, else `<page>-<theme>.png`.
fn check_themed(page: &str, theme: &str, world: &(EngineFrame, History), must_show: &[&str]) {
    let (canvas, rows) = render_with(page, world, None, theme);
    let text = rows.join("\n");
    for s in must_show {
        assert!(text.contains(s), "{page}: {s:?} missing from\n{text}");
    }
    let page = &match theme {
        crate::themes::DEFAULT => page.to_string(),
        t => format!("{page}-{t}"),
    };
    let path = golden_dir().join(format!("{page}.png"));
    if std::env::var_os("LOADOUT_BLESS").is_some_and(|v| v == "1") {
        std::fs::create_dir_all(golden_dir()).unwrap();
        write_png(&path, &canvas);
        return;
    }
    let (w, h, expected) =
        read_png(&path).unwrap_or_else(|e| panic!("{}: {e}; run with LOADOUT_BLESS=1 to create it", path.display()));
    let actual_path = std::env::temp_dir().join(format!("loadout-golden-{page}.actual.png"));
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
             (worst {worst}, box {bbox:?}); actual in {}; LOADOUT_BLESS=1 rewrites the golden",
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
fn golden_themes() {
    let world = world();
    for theme in ["synthwave", "glacier"] {
        check_themed("summary", theme, &world, &["SUMMARY"]);
        check_themed("performance", theme, &world, &["PERFORMANCE"]);
    }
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
