use loadout_core::raw::NetKind;
use loadout_core::{Frame as EngineFrame, History, RawSample, Value};
use loadout_kitty::{Caps, KeyEvent, Modifiers, MouseButton};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::gfx::Slots;
use crate::keymap::{self, Action};
use crate::testkit::{self, SEC};

fn sample(k: u64, disks: &[&str], nets: &[(&str, NetKind)]) -> RawSample {
    testkit::device_sample(k, disks, nets)
}

struct World {
    frame: EngineFrame,
    history: History,
}

/// Two engine ticks from a FakeProvider, 1 s apart, so rates exist.
fn world(disks: &[&str], nets: &[(&str, NetKind)]) -> World {
    let (frame, history) = testkit::frames(vec![sample(1, disks, nets), sample(2, disks, nets)], 10 * SEC, SEC)
        .pop()
        .unwrap();
    World { frame, history }
}

fn default_world() -> World {
    world(
        &["disk0", "disk1"],
        &[("en0", NetKind::Wifi), ("en1", NetKind::Ethernet)],
    )
}

fn render(p: &mut Performance, w: &World, s: &Settings, cols: u16, rows: u16) -> String {
    let theme = Theme::default();
    let caps = Caps::default();
    let mut slots = Slots::new(false, None);
    let mut gauges = crate::odometer::Gauges::new();
    let mut t = Terminal::new(TestBackend::new(cols, rows)).unwrap();
    t.draw(|f| {
        let mut ctx = Ctx {
            frame: Some(&w.frame),
            history: &w.history,
            theme: &theme,
            slots: &mut slots,
            settings: s,
            caps: &caps,
            view: GraphView {
                shown_ns: w.frame.snapshot.timestamp_ns,
                ..GraphView::default()
            },
            bloom: 0.6,
            filter: "",
            focused: true,
            now_ns: 0,
            gauges: &mut gauges,
            window_blur: None,
        };
        p.draw(f, f.area(), &mut ctx);
    })
    .unwrap();
    let buf = t.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn event(p: &mut Performance, w: &World, s: &mut Settings, ev: PageEvent) -> bool {
    let mut ctx = EventCtx::new(Some(&w.frame), s, "");
    p.on_event(&ev, &mut ctx)
}

fn key(c: KeyCode) -> PageEvent {
    PageEvent::Key(KeyEvent::new(c, Modifiers::NONE))
}

fn selected(s: &Settings) -> (String, String) {
    devices::persisted(s)
}

fn pick(s: &mut Settings, kind: &str, id: &str) {
    s.performance_selected_device_kind = kind.into();
    s.performance_selected_device_id = id.into();
}

fn split() -> Settings {
    Settings {
        combined_disks: false,
        combined_network: false,
        ..Settings::default()
    }
}

#[test]
fn renders_every_kind_at_both_sizes() {
    let w = default_world();
    let cases = [
        (
            "cpu",
            "",
            vec!["% UTILIZATION", "Logical processors", "Up time", "1:02:03:04"],
        ),
        (
            "memory",
            "",
            vec!["MEMORY USAGE", "In use", "Swap used / total", "Memory pressure"],
        ),
        (
            "disk",
            "disk0",
            vec!["ACTIVE TIME", "TRANSFER RATE", "Read speed", "System disk"],
        ),
        (
            "network",
            "en0",
            vec!["THROUGHPUT", "Send", "Receive", "Hardware address"],
        ),
    ];
    for (cols, rows) in [(80, 24), (160, 48)] {
        for (kind, id, want) in &cases {
            let mut s = split();
            pick(&mut s, kind, id);
            let out = render(&mut Performance::default(), &w, &s, cols, rows);
            assert!(out.contains("[ PERFORMANCE ]"), "{kind} {cols}x{rows}\n{out}");
            for needle in want {
                // narrow screens may scroll later detail rows out of view; check the first rows
                if cols < 100
                    && [
                        "Up time",
                        "1:02:03:04",
                        "Swap used / total",
                        "Memory pressure",
                        "System disk",
                        "Hardware address",
                    ]
                    .contains(needle)
                {
                    continue;
                }
                assert!(out.contains(needle), "{kind} {cols}x{rows}: {needle}\n{out}");
            }
        }
    }
}

#[test]
fn wide_shows_list_narrow_shows_strip() {
    let w = default_world();
    let s = split();
    let wide = render(&mut Performance::default(), &w, &s, 160, 48);
    for t in ["CPU", "Memory", "Disk 0", "Disk 1", "Wi-Fi en0", "Ethernet en1"] {
        assert!(wide.contains(t), "{t}\n{wide}");
    }
    let narrow = render(&mut Performance::default(), &w, &s, 80, 24);
    let strip = narrow.lines().nth(1).unwrap();
    assert!(strip.contains("CPU ") && strip.contains("MEMORY "), "{narrow}");
}

#[test]
fn rates_and_values_appear() {
    let w = default_world();
    let mut s = split();
    pick(&mut s, "disk", "disk0");
    let out = render(&mut Performance::default(), &w, &s, 160, 48);
    // 50 MiB read per second
    assert!(out.contains("50.0 MB/sec"), "{out}");
    assert!(out.contains("30.0%"), "{out}");
    pick(&mut s, "network", "en0");
    s.network_throughput_unit = crate::settings::ThroughputUnit::Bits;
    let out = render(&mut Performance::default(), &w, &s, 160, 48);
    // 3 MiB/s received = 25.2 Mbps
    assert!(out.contains("25.2 Mbps"), "{out}");
    pick(&mut s, "cpu", "");
    let out = render(&mut Performance::default(), &w, &s, 160, 48);
    assert!(out.contains("35.0%"), "{out}");
    assert!(out.contains("3.20 GHz"), "{out}");
    assert!(out.contains("192.0 KB"), "L1 = l1i + l1d\n{out}");
}

#[test]
fn combined_rows() {
    let w = default_world();
    let s = Settings::default();
    let devs = devices::list(Some(&w.frame), &s);
    let kinds: Vec<(Kind, &str)> = devs.iter().map(|d| (d.kind, d.id.as_str())).collect();
    assert_eq!(
        kinds,
        vec![
            (Kind::Cpu, ""),
            (Kind::Memory, ""),
            (Kind::Disk, ""),
            (Kind::Network, "")
        ]
    );
    let devs = devices::list(Some(&w.frame), &split());
    assert_eq!(devs.len(), 6);
}

#[test]
fn selection_persists_and_navigates() {
    let w = default_world();
    let mut s = split();
    let mut p = Performance::default();
    assert_eq!(selected(&s), ("cpu".into(), String::new()));
    assert!(event(&mut p, &w, &mut s, key(KeyCode::Down)));
    assert_eq!(selected(&s), ("memory".into(), String::new()));
    event(&mut p, &w, &mut s, key(KeyCode::Char('j')));
    assert_eq!(selected(&s), ("disk".into(), "disk0".into()));
    event(&mut p, &w, &mut s, key(KeyCode::End));
    assert_eq!(selected(&s), ("network".into(), "en1".into()));
    event(&mut p, &w, &mut s, key(KeyCode::Char('k')));
    assert_eq!(selected(&s), ("network".into(), "en0".into()));
    // the selection is a settings key, so it round-trips through the settings file
    let text = serde_json::to_vec(&s.to_json()).unwrap();
    let back = Settings::from_json_text(&text).unwrap().settings;
    assert_eq!(selected(&back), ("network".into(), "en0".into()));
    let devs = devices::list(Some(&w.frame), &back);
    assert_eq!(devs[devices::resolve(&devs, &back)].id, "en0");
    // focus moves to the detail pane; up/down then scroll instead of selecting
    event(&mut p, &w, &mut s, key(KeyCode::Enter));
    assert_eq!(p.focus, Pane::Detail);
    event(&mut p, &w, &mut s, key(KeyCode::Up));
    assert_eq!(selected(&s), ("network".into(), "en0".into()));
    event(&mut p, &w, &mut s, key(KeyCode::Left));
    assert_eq!(p.focus, Pane::List);
}

#[test]
fn fallback_when_persisted_device_is_gone() {
    let w = default_world();
    let mut s = split();
    // gone device → first of its kind
    pick(&mut s, "disk", "disk9");
    let devs = devices::list(Some(&w.frame), &s);
    assert_eq!(devs[devices::resolve(&devs, &s)].id, "disk0");
    // gone kind → first row
    pick(&mut s, "gpu", "gpu0");
    assert_eq!(devices::resolve(&devs, &s), 0);
    // a machine without network interfaces
    let bare = world(&["disk0"], &[]);
    pick(&mut s, "network", "en1");
    let devs = devices::list(Some(&bare.frame), &s);
    assert_eq!(devs[devices::resolve(&devs, &s)].kind, Kind::Cpu);
    let out = render(&mut Performance::default(), &bare, &s, 160, 48);
    assert!(out.contains("% UTILIZATION"), "{out}");
    // a split device id with combined view on → the combined row
    let mut c = Settings::default();
    pick(&mut c, "disk", "disk1");
    let devs = devices::list(Some(&w.frame), &c);
    let d = &devs[devices::resolve(&devs, &c)];
    assert!(d.kind == Kind::Disk && d.combined());
}

#[test]
fn reveal_selects_kind() {
    let w = default_world();
    let mut s = split();
    let mut p = Performance::default();
    assert!(p.reveal(&Target::Device("network".into())));
    assert!(!p.reveal(&Target::Device("toaster".into())));
    assert!(render(&mut p, &w, &s, 160, 48).contains("THROUGHPUT"));
    event(&mut p, &w, &mut s, key(KeyCode::Down));
    assert_eq!(selected(&s), ("network".into(), "en1".into()));
}

#[test]
fn reveal_by_kind_and_id() {
    let w = default_world();
    let mut s = split();
    let mut p = Performance::default();
    render(&mut p, &w, &s, 160, 48);
    for (target, want) in [
        ("cpu", ("cpu", "")),
        ("memory", ("memory", "")),
        ("disk", ("disk", "disk0")),
        ("network", ("network", "en0")),
        ("disk:disk1", ("disk", "disk1")),
        ("network:en1", ("network", "en1")),
        ("en1", ("network", "en1")),
        ("disk1", ("disk", "disk1")),
        // a gone id of a known kind → first device of that kind
        ("disk:disk9", ("disk", "disk0")),
    ] {
        assert!(p.reveal(&Target::Device(target.into())), "{target}");
        event(&mut p, &w, &mut s, PageEvent::Action("none"));
        assert_eq!(selected(&s), (want.0.to_string(), want.1.to_string()), "{target}");
    }
    assert!(!p.reveal(&Target::Device("gpu:gpu0".into())));
    assert!(!p.reveal(&Target::Device("disk7".into())));
    assert!(!p.reveal(&Target::Process(loadout_core::processes::ProcKey {
        pid: 1,
        start_time: 0
    })));
}

fn app_screen(app: &mut crate::app::App, w: &World) {
    let mut t = Terminal::new(TestBackend::new(200, 60)).unwrap();
    t.draw(|f| app.draw(f, &w.history)).unwrap();
}

#[test]
fn summary_enter_reveals_device() {
    use loadout_kitty::Event;
    let w = default_world();
    // summary focus ring: top cpu, top memory, cpu, memory, disk, network
    for (tabs, want) in [(2, "cpu:"), (3, "memory:"), (4, "disk:"), (5, "network:")] {
        let mut app = crate::app::App::new(Settings::default(), Caps::default(), Some("summary"));
        app.on_frame(w.frame.clone());
        app_screen(&mut app, &w);
        for _ in 0..tabs {
            app.on_event(Event::Key(KeyEvent::new(KeyCode::Tab, Modifiers::NONE)));
        }
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Enter, Modifiers::NONE)));
        assert_eq!(app.page().slug(), "performance", "{want}");
        app_screen(&mut app, &w);
        assert_eq!(
            app.page().selected_target(&app.settings),
            Some(Target::Device(want.into())),
            "{want}"
        );
    }
    // a specific id through the navigation hook, with split rows
    let mut app = crate::app::App::new(split(), Caps::default(), Some("summary"));
    app.on_frame(w.frame.clone());
    app_screen(&mut app, &w);
    app.navigate(&crate::page::Navigation {
        slug: "performance",
        target: Some(Target::Device("network:en1".into())),
    });
    app_screen(&mut app, &w);
    assert_eq!(
        app.page().selected_target(&app.settings),
        Some(Target::Device("network:en1".into()))
    );
}

#[test]
fn devices_find() {
    let w = default_world();
    let devs = devices::list(Some(&w.frame), &split());
    let id = |t: &str| devices::find(&devs, t).map(|i| devs[i].id.clone());
    assert_eq!(id("disk:disk1").as_deref(), Some("disk1"));
    assert_eq!(id("en0").as_deref(), Some("en0"));
    assert_eq!(id("toaster"), None);
    assert_eq!(id("cpu").as_deref(), Some(""));
}

#[test]
fn hidden_not_supported_fields() {
    let w = default_world();
    let s = split();
    let devs = devices::list(Some(&w.frame), &s);
    let cpu = detail::fields(&devs[0], &w.frame, &s, &mut crate::odometer::Gauges::new());
    let labels: Vec<&str> = cpu.iter().map(|f| f.0).collect();
    // base clock, threads, L3 and load are not supplied by the fake → not_supported → hidden
    for gone in ["Base speed", "L3 cache", "Load average", "Threads"] {
        assert!(!labels.contains(&gone), "{gone}: {labels:?}");
    }
    for kept in ["Utilization", "Speed", "L1 cache", "L2 cache", "Up time", "Cores"] {
        assert!(labels.contains(&kept), "{kept}: {labels:?}");
    }
    let mem = detail::fields(&devs[1], &w.frame, &s, &mut crate::odometer::Gauges::new());
    assert!(!mem.iter().any(|f| f.0 == "Committed"));
    let out = render(&mut Performance::default(), &w, &s, 160, 48);
    assert!(!out.contains("Base speed") && !out.contains("L3 cache"), "{out}");
}

#[test]
fn other_states_show_their_text() {
    assert_eq!(
        detail::show(&Value::<f64>::no_baseline(), |_| "x".into()),
        Some("—".into())
    );
    assert_eq!(
        detail::show(&Value::<f64>::access_denied(), |_| "x".into()),
        Some("Access denied".into())
    );
    assert_eq!(
        detail::show(&Value::<f64>::unavailable(), |_| "x".into()),
        Some("Unavailable".into())
    );
    assert_eq!(
        detail::show(&Value::stale(1.0), |v| format!("{v}")),
        Some("1 (stale)".into())
    );
    assert_eq!(detail::show(&Value::<f64>::not_supported(), |_| "x".into()), None);
}

#[test]
fn graph_modes_kernel_and_combined_toggle() {
    let w = default_world();
    let mut s = split();
    let mut p = Performance::default();
    let act = |p: &mut Performance, s: &mut Settings, a: &'static str| event(p, &w, s, PageEvent::Action(a));
    act(&mut p, &mut s, ACT_GRAPH);
    assert_eq!(p.mode, GraphMode::Logical);
    let out = render(&mut p, &w, &s, 160, 48);
    assert!(out.contains("Logical processors"), "{out}");
    act(&mut p, &mut s, ACT_GRAPH);
    assert_eq!(p.mode, GraphMode::Classes);
    let out = render(&mut p, &w, &s, 160, 48);
    assert!(
        out.contains("PERFORMANCE CORES · 2") && out.contains("EFFICIENCY CORES · 2"),
        "{out}"
    );
    act(&mut p, &mut s, ACT_GRAPH);
    assert_eq!(p.mode, GraphMode::Overall);
    act(&mut p, &mut s, ACT_KERNEL);
    assert!(p.kernel);
    assert!(render(&mut p, &w, &s, 160, 48).contains("Kernel times on"));
    // combined toggles the selected kind only
    pick(&mut s, "disk", "disk1");
    act(&mut p, &mut s, ACT_COMBINED);
    assert!(s.combined_disks && !s.combined_network);
    let devs = devices::list(Some(&w.frame), &s);
    assert!(devs[devices::resolve(&devs, &s)].combined());
    act(&mut p, &mut s, ACT_COMBINED);
    assert!(!s.combined_disks);
    pick(&mut s, "cpu", "");
    assert!(!act(&mut p, &mut s, ACT_COMBINED));
}

#[test]
fn bindings_have_no_duplicates_in_page_context() {
    let p = Performance::default();
    let mut all = keymap::global_bindings();
    all.extend(p.bindings());
    assert!(keymap::duplicates(&all).is_empty());
    let page = p.bindings();
    assert!(page.iter().all(|b| b.context == Context::Page(SLUG)));
    let actions: Vec<Action> = page.iter().map(|b| b.action.clone()).collect();
    for a in [ACT_GRAPH, ACT_KERNEL, ACT_COMBINED] {
        assert!(actions.contains(&Action::Page(a)));
    }
    // `k` stays free for list navigation
    assert!(keymap::lookup(&all, &Context::Page(SLUG), &Chord::ch('k')).is_none());
}

#[test]
fn click_and_wheel_in_list() {
    let w = default_world();
    let mut s = split();
    let mut p = Performance::default();
    render(&mut p, &w, &s, 160, 48);
    let m = |kind, col, row| {
        PageEvent::Mouse(MouseEvent {
            kind,
            button: MouseButton::Left,
            x: u32::from(col),
            y: u32::from(row),
            pixel: false,
            col,
            row,
            modifiers: Modifiers::NONE,
        })
    };
    let a = p.list_area;
    assert!(event(
        &mut p,
        &w,
        &mut s,
        m(MouseKind::Down, a.x + 2, a.y + ITEM_H * 2 + 1)
    ));
    assert_eq!(selected(&s), ("disk".into(), "disk0".into()));
    // narrow: click a tab in the strip
    render(&mut p, &w, &s, 80, 24);
    let (x0, _, i) = p.strip[1];
    let y = p.strip_area.y;
    assert_eq!(i, 1);
    assert!(event(&mut p, &w, &mut s, m(MouseKind::Down, x0, y)));
    assert_eq!(selected(&s), ("memory".into(), String::new()));
    assert!(event(&mut p, &w, &mut s, m(MouseKind::ScrollDown, x0, y)));
    assert_eq!(selected(&s).0, "disk");
}

#[test]
fn composition_cells_sum() {
    assert_eq!(split_cells(&[1, 1, 2], 8), vec![2, 2, 4]);
    assert_eq!(split_cells(&[1, 1, 1], 10).iter().sum::<u16>(), 10);
    assert_eq!(split_cells(&[0, 0], 5), vec![0, 0]);
}

#[test]
fn throughput_graph_rescales_smoothly_then_settles() {
    // idle, then a 64 MiB/s receive spike: the network graph's axis eases up instead of jumping
    let nets = [("en0", NetKind::Wifi)];
    let spike = |k: u64| {
        let mut s = sample(k, &[], &nets);
        for f in &mut s.net_ifs.value {
            let rx = if k < 3 { 0 } else { 64 << 20 };
            f.rx_bytes = Value::ok(rx);
            f.tx_bytes = Value::ok(0);
        }
        s
    };
    let mut frames = testkit::frames((1..=3).map(spike).collect(), 10 * SEC, SEC).into_iter();
    let (fr1, hist1) = frames.next().unwrap();
    let (fr2, hist2) = frames.next().unwrap();
    let key = "performance.network.";
    let settings = Settings {
        performance_selected_device_kind: "network".into(),
        ..Settings::default()
    };
    let mut app = crate::app::App::new(settings, Caps::default(), Some("performance"));
    let draw = |app: &mut crate::app::App, hist: &History| {
        let mut t = Terminal::new(TestBackend::new(160, 48)).unwrap();
        t.draw(|f| app.draw(f, hist)).unwrap();
    };
    let ts1 = fr1.snapshot.timestamp_ns;
    app.on_frame(fr1);
    app.now_ns = ts1;
    draw(&mut app, &hist1);
    let before = app.scales.shown(key).expect("network graph drawn");
    assert_eq!(Some(before), app.scales.target(key), "first draw snaps");
    let ts2 = fr2.snapshot.timestamp_ns;
    app.on_frame(fr2);
    app.now_ns = ts2;
    draw(&mut app, &hist2);
    let target = app.scales.target(key).unwrap();
    assert!(
        target.max > before.max * 2.0,
        "the spike raises the target: {before:?} → {target:?}"
    );
    let ms = 1_000_000;
    let mut prev = app.scales.shown(key).unwrap().max;
    let mut moving = 0;
    for i in 1..=300 {
        app.now_ns = ts2 + i * 33 * ms;
        draw(&mut app, &hist2);
        let shown = app.scales.shown(key).unwrap().max;
        assert!(
            shown >= prev && shown <= target.max,
            "frame {i}: {prev} → {shown} (target {})",
            target.max
        );
        if shown < target.max {
            moving += 1;
            assert!(app.animating, "frame {i}: easing keeps the app animating");
        }
        prev = shown;
        if !app.animating {
            break;
        }
    }
    assert!(moving > 3, "eased over several frames, not one jump ({moving})");
    assert!(!app.animating, "settles");
    assert_eq!(app.scales.shown(key), Some(target));
}

#[test]
fn the_tab_strip_separators_join_the_page_border() {
    let w = default_world();
    let mut app = crate::app::App::new(Settings::default(), Caps::default(), Some("performance"));
    app.settings.sidebar_visible = false;
    app.on_frame(w.frame.clone());
    // narrow: the strip of tabs under the page's top border (the header's second row, 1)
    let mut t = Terminal::new(TestBackend::new(90, 30)).unwrap();
    let mut rows = Vec::new();
    t.draw(|f| {
        app.draw(f, &w.history);
        let b = f.buffer_mut();
        rows = (0..4)
            .map(|y| (0..90).map(|x| b[(x, y)].symbol().to_string()).collect::<Vec<_>>())
            .collect();
    })
    .unwrap();
    let past_title = rows[1].iter().position(|c| c == "]").unwrap() + 1;
    let seps: Vec<usize> = (past_title..88).filter(|&x| rows[2][x] == "│").collect();
    assert!(!seps.is_empty(), "{:?}", rows[2].concat());
    for x in seps {
        assert_eq!(rows[1][x], "┬", "at {x}: {}", rows[1].concat());
    }
}
