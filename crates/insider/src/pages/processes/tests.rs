use std::sync::Arc;
use std::time::Duration;

use insider_core::engine::ManualClock;
use insider_core::processes::ProcKey;
use insider_core::provider::FakeHandle;
use insider_core::raw::{CpuStatic, ProcessAction, ProcessRecord};
use insider_core::{
    DeriveOptions, Engine, EngineConfig, FakeProvider, Frame as EngineFrame, History, RawSample, State, UpdateSpeed,
    Value,
};
use insider_kitty::{Caps, Event, KeyCode, KeyEvent, Modifiers, MouseButton, MouseEvent, MouseKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::app::{App, action_notice};
use crate::frontend::{Effect, Overlay};
use crate::keymap;
use crate::page::{EventCtx, Navigation, Page, PageEvent, Target};
use crate::settings::Settings;

const WAIT: Duration = Duration::from_secs(10);
const SEC: u64 = 1_000_000_000;

/// Identity key of a record built by [`rec`].
fn pk(pid: u32) -> ProcKey {
    ProcKey {
        pid,
        start_time: u64::from(pid) * 10,
    }
}

fn rec(pid: u32, ppid: u32, name: &str, mem: u64, cpu_ns: u64) -> ProcessRecord {
    crate::testkit::proc_record(pid, ppid, name, mem, cpu_ns)
}

/// a row whose every optional field was refused
fn denied(pid: u32, ppid: u32, name: &str) -> ProcessRecord {
    ProcessRecord {
        user: Value::access_denied(),
        mem: Value::access_denied(),
        threads: Value::access_denied(),
        user_time_ns: Value::access_denied(),
        io_read_bytes: Value::access_denied(),
        io_write_bytes: Value::access_denied(),
        path: Value::access_denied(),
        ..rec(pid, ppid, name, 0, 0)
    }
}

fn sample(records: Vec<ProcessRecord>) -> RawSample {
    RawSample {
        cpu_static: Value::ok(CpuStatic {
            logical_count: Value::ok(1),
            ..CpuStatic::default()
        }),
        processes: Value::ok(records),
        ..RawSample::default()
    }
}

struct Rig {
    engine: Engine,
    handle: FakeHandle,
    clock: ManualClock,
}

impl Rig {
    fn new() -> Self {
        let clock = ManualClock::new(SEC);
        let provider = FakeProvider::new([]);
        let handle = provider.handle();
        let config = EngineConfig {
            speed: UpdateSpeed::Paused,
            clock: Arc::new(clock.clone()),
            derive: DeriveOptions::default(),
            ..EngineConfig::default()
        };
        let engine = Engine::start(Box::new(provider), config).unwrap();
        Rig { engine, handle, clock }
    }

    fn tick(&self, records: Vec<ProcessRecord>) -> EngineFrame {
        self.handle.push(sample(records));
        self.clock.advance(SEC);
        assert!(self.engine.refresh());
        self.engine.recv_timeout(WAIT).expect("frame")
    }
}

fn three(mems: [u64; 3]) -> Vec<ProcessRecord> {
    vec![
        rec(1, 0, "launchd", mems[0], 0),
        rec(20, 1, "Safari", mems[1], 0),
        rec(30, 20, "WebContent", mems[2], 0),
    ]
}

fn flat() -> Settings {
    let mut s = Settings::default();
    set_tree(&mut s, false);
    s
}

fn pids(p: &Processes) -> Vec<u32> {
    p.order().iter().map(|k| k.pid).collect()
}

fn key(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), Modifiers::NONE).with_text(&c.to_string()))
}

fn code(c: KeyCode) -> Event {
    Event::Key(KeyEvent::new(c, Modifiers::NONE))
}

fn click(col: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind: MouseKind::Down,
        button: MouseButton::Left,
        x: u32::from(col),
        y: u32::from(row),
        pixel: false,
        col,
        row,
        modifiers: Modifiers::NONE,
    })
}

fn app_with(frame: EngineFrame, caps: Caps) -> App {
    let mut a = App::new(Settings::default(), caps, Some("processes"));
    a.on_frame(frame);
    a
}

fn render(app: &mut App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    let hist = History::default();
    t.draw(|f| app.draw(f, &hist)).unwrap();
    let buf = t.backend().buffer().clone();
    let mut s = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        s.push('\n');
    }
    s
}

fn find(screen: &str, needle: &str) -> Option<(u16, u16)> {
    screen
        .lines()
        .enumerate()
        .find_map(|(y, l)| l.find(needle).map(|bx| (l[..bx].chars().count() as u16, y as u16)))
}

#[test]
fn renders_small_and_large() {
    let rig = Rig::new();
    rig.tick(three([100, 200, 300]));
    let mut recs = three([100 << 20, 200 << 20, 300 << 20]);
    recs.push(denied(40, 1, "secretd"));
    let fr = rig.tick(recs);
    let mut a = app_with(fr, Caps::default());
    let small = render(&mut a, 80, 24);
    assert!(small.contains("PROCESSES"));
    assert!(small.contains("Name"));
    assert!(small.contains("PID"));
    assert!(small.contains("WebContent"));
    assert!(small.contains("300.0 MB"));
    assert!(small.contains("Access de"), "memory column is narrow at 80 cols");
    assert!(!small.contains("Path"), "path does not fit 80 columns");
    let large = render(&mut a, 200, 50);
    for h in [
        "Name",
        "PID",
        "User",
        "Status",
        "CPU %",
        "Memory",
        "Threads",
        "Disk read",
        "Path",
    ] {
        assert!(large.contains(h), "missing header {h}");
    }
    // started_at is not_supported on every row → column hidden
    assert!(!large.contains("Started"));
    assert!(large.contains("/usr/bin/Safari"));
    assert!(large.contains("Running"));
    assert!(large.contains("Tree"));
}

#[test]
fn sorts_every_column_with_non_ok_last() {
    let rig = Rig::new();
    let mk = |t: u64| {
        vec![
            rec(5, 0, "beta", 500, 3 * t),
            rec(3, 0, "Alpha", 300, 9 * t),
            rec(8, 0, "gamma", 800, t),
            denied(2, 0, "denied"),
        ]
    };
    rig.tick(mk(0));
    let fr = rig.tick(mk(SEC / 100));
    let mut s = flat();
    let mut p = Processes::default();
    for col in Col::ALL.into_iter().filter(|c| c.sort().is_some()) {
        for dir in [SortDirection::Ascending, SortDirection::Descending] {
            set_sort(&mut s, col.sort().unwrap(), dir);
            assert_eq!(Col::from_id(&s.process_table_sort_column), Some(col));
            p.build(Some(&fr), &s, "");
            let order = pids(&p);
            assert_eq!(order.len(), 4);
            if col.state(&rows(&fr.snapshot, &fr.derived, false, None)[0]).is_some() {
                assert_eq!(order[3], 2, "{col:?} {dir:?}: non-ok row last, got {order:?}");
            }
        }
    }
    set_sort(&mut s, SortColumn::Memory, SortDirection::Descending);
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![8, 5, 3, 2]);
    set_sort(&mut s, SortColumn::Memory, SortDirection::Ascending);
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![3, 5, 8, 2]);
    set_sort(&mut s, SortColumn::Cpu, SortDirection::Descending);
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![3, 5, 8, 2]);
    set_sort(&mut s, SortColumn::Name, SortDirection::Ascending);
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![3, 5, 2, 8]);
    set_sort(&mut s, SortColumn::Pid, SortDirection::Descending);
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![8, 5, 3, 2]);
}

#[test]
fn sort_keys_and_header_click_persist() {
    let rig = Rig::new();
    let fr = rig.tick(three([1, 2, 3]));
    let mut a = app_with(fr, Caps::default());
    render(&mut a, 200, 50);
    assert_eq!(a.settings.process_table_sort_column, "memory");
    a.on_event(key('s'));
    assert_eq!(a.settings.process_table_sort_column, "threads");
    a.on_event(key('S'));
    a.on_event(key('S'));
    assert_eq!(a.settings.process_table_sort_column, "cpu");
    let screen = render(&mut a, 200, 50);
    let (x, y) = find(&screen, "PID").unwrap();
    a.on_event(click(x, y));
    assert_eq!(a.settings.process_table_sort_column, "pid");
    assert_eq!(
        a.settings.process_table_sort_direction,
        crate::settings::SortDirection::Descending
    );
    render(&mut a, 200, 50);
    a.on_event(click(x, y));
    assert_eq!(
        a.settings.process_table_sort_direction,
        crate::settings::SortDirection::Ascending
    );
    a.on_event(key('R'));
    assert_eq!(
        a.settings.process_table_sort_direction,
        crate::settings::SortDirection::Descending
    );
    let json = a.settings.to_json();
    assert_eq!(json["processTableSortColumn"], "pid");
}

#[test]
fn filter_counts_matches() {
    let rig = Rig::new();
    let fr = rig.tick(three([1, 2, 3]));
    let s = flat();
    let mut p = Processes::default();
    p.build(Some(&fr), &s, "saf");
    assert_eq!(pids(&p), vec![20]);
    assert_eq!(p.match_count(), 1);
    p.build(Some(&fr), &s, "30");
    assert_eq!(pids(&p), vec![30]);
    // flat mode: only the match, no ancestors
    let mut a = App::new(flat(), Caps::default(), Some("processes"));
    a.on_frame(fr);
    a.filters.insert("processes", "web".into());
    let screen = render(&mut a, 120, 30);
    assert!(screen.contains("Matches 1"), "{screen}");
    assert!(screen.contains("WebContent"));
    assert!(!screen.contains("launchd"));
}

/// the cell where `needle` starts on screen
fn cell_of(buf: &ratatui::buffer::Buffer, needle: &str) -> Option<(u16, u16)> {
    let first = needle.chars().next()?;
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            if !buf[(x, y)].symbol().starts_with(first) {
                continue;
            }
            let hit = needle
                .chars()
                .enumerate()
                .all(|(i, c)| x + (i as u16) < buf.area.width && buf[(x + i as u16, y)].symbol().starts_with(c));
            if hit {
                return Some((x, y));
            }
        }
    }
    None
}

#[test]
fn tree_filter_shows_dimmed_ancestors() {
    let rig = Rig::new();
    let fr = rig.tick(three([1, 2, 3]));
    let mut a = app_with(fr, Caps::default());
    assert!(tree_enabled(&a.settings));
    a.filters.insert("processes", "web".into());
    let screen = render(&mut a, 120, 30);
    assert!(screen.contains("Matches 1"), "{screen}");
    assert!(screen.contains("WebContent"));
    assert!(screen.contains("launchd"));
    // select the match so the ancestor rows keep their own style
    a.on_event(code(KeyCode::End));
    let mut t = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let hist = History::default();
    t.draw(|f| a.draw(f, &hist)).unwrap();
    let buf = t.backend().buffer().clone();
    let caption = crate::theme::color(a.theme.palette.caption);
    for ancestor in ["launchd", "Safari"] {
        let pos = cell_of(&buf, ancestor).unwrap_or_else(|| panic!("{ancestor} not drawn"));
        assert_eq!(buf[pos].fg, caption, "{ancestor}");
    }
    let m = cell_of(&buf, "WebContent").expect("match drawn");
    assert_ne!(buf[m].fg, caption);
}

#[test]
fn tree_filter_keeps_ancestors() {
    let rig = Rig::new();
    let fr = rig.tick(three([1, 2, 3]));
    let s = Settings::default();
    assert!(tree_enabled(&s));
    let mut p = Processes::default();
    p.build(Some(&fr), &s, "web");
    assert_eq!(pids(&p), vec![1, 20, 30]);
    assert_eq!(p.match_count(), 1);
    p.build(Some(&fr), &s, "saf");
    assert_eq!(pids(&p), vec![1, 20]);
    p.build(Some(&fr), &s, "nomatch");
    assert!(pids(&p).is_empty());
    let mut a = app_with(fr, Caps::default());
    a.filters.insert("processes", "web".into());
    let screen = render(&mut a, 120, 30);
    assert!(screen.contains("Matches 1"), "{screen}");
    assert!(screen.contains("WebContent"));
    assert!(screen.contains("launchd"));
}

#[test]
fn tree_expand_collapse() {
    let rig = Rig::new();
    let fr = rig.tick(three([3, 2, 1]));
    let mut s = Settings::default();
    let mut p = Processes::default();
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![1, 20, 30]);
    let mut ctx = EventCtx::new(Some(&fr), &mut s, "");
    // Left on a parent collapses it
    assert!(p.on_event(&PageEvent::Action("collapse"), &mut ctx));
    p.build(Some(&fr), ctx.settings, "");
    assert_eq!(pids(&p), vec![1]);
    p.on_event(&PageEvent::Action("expand"), &mut ctx);
    p.build(Some(&fr), ctx.settings, "");
    assert_eq!(pids(&p), vec![1, 20, 30]);
    // Left on a leaf goes to its parent
    p.on_event(&PageEvent::Action("end"), &mut ctx);
    p.on_event(&PageEvent::Action("collapse"), &mut ctx);
    assert_eq!(p.selected().map(|k| k.pid), Some(20));
    p.on_event(&PageEvent::Action("collapse_all"), &mut ctx);
    p.build(Some(&fr), ctx.settings, "");
    assert_eq!(pids(&p), vec![1]);
    p.on_event(&PageEvent::Action("expand_all"), &mut ctx);
    p.build(Some(&fr), ctx.settings, "");
    assert_eq!(pids(&p), vec![1, 20, 30]);
    // T toggles flat view, sorted by memory descending
    p.on_event(&PageEvent::Action("tree"), &mut ctx);
    assert!(!tree_enabled(ctx.settings));
    p.build(Some(&fr), ctx.settings, "");
    assert_eq!(pids(&p), vec![1, 20, 30]);

    // via keys in the app, and the twisty is drawn
    let mut a = app_with(fr, Caps::default());
    let screen = render(&mut a, 120, 30);
    assert!(screen.contains("▾ launchd"));
    a.on_event(code(KeyCode::Left));
    let screen = render(&mut a, 120, 30);
    assert!(screen.contains("▸ launchd"));
    assert!(!screen.contains("Safari"));
    a.on_event(code(KeyCode::Right));
    assert!(render(&mut a, 120, 30).contains("Safari"));
}

#[test]
fn selection_follows_key_across_ticks() {
    let rig = Rig::new();
    let s = flat();
    let mut p = Processes::default();
    let fr = rig.tick(three([300, 200, 100]));
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![1, 20, 30]);
    let mut s2 = s.clone();
    let mut ctx = EventCtx::new(Some(&fr), &mut s2, "");
    p.on_event(&PageEvent::Action("down"), &mut ctx);
    assert_eq!(p.selected().map(|k| k.pid), Some(20));
    // 20 jumps to the top
    let fr = rig.tick(three([300, 900, 100]));
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![20, 1, 30]);
    assert_eq!(p.selected().map(|k| k.pid), Some(20));
    assert_eq!(p.nav.selected, 0);
    // pid reused with a new start time is a different process: selection stays on the old (exited) key
    let mut recs = three([300, 900, 100]);
    recs[1].start_time = 999;
    let fr = rig.tick(recs);
    p.build(Some(&fr), &s, "");
    let old = ProcKey {
        pid: 20,
        start_time: 200,
    };
    assert_eq!(p.selected(), Some(old));
    assert!(p.order().contains(&ProcKey {
        pid: 20,
        start_time: 999
    }));
    assert!(p.order[p.nav.selected].exited);
}

#[test]
fn navigation_keys_and_wheel() {
    let rig = Rig::new();
    let recs: Vec<ProcessRecord> = (1..=60)
        .map(|i| rec(100 + i, 0, &format!("p{i}"), u64::from(i), 0))
        .collect();
    let fr = rig.tick(recs);
    let mut a = app_with(fr, Caps::default());
    a.settings = flat();
    render(&mut a, 80, 24);
    a.on_event(key('G'));
    let screen = render(&mut a, 80, 24);
    assert!(screen.contains("p1 "));
    a.on_event(key('g'));
    a.on_event(key('j'));
    a.on_event(code(KeyCode::PageDown));
    a.on_event(code(KeyCode::End));
    a.on_event(code(KeyCode::Home));
    let screen = render(&mut a, 80, 24);
    assert!(screen.contains("p60"));
    let (x, y) = find(&screen, "p59").unwrap();
    a.on_event(click(x, y));
    a.on_event(Event::Mouse(MouseEvent {
        kind: MouseKind::ScrollDown,
        button: MouseButton::None,
        x: u32::from(x),
        y: u32::from(y),
        pixel: false,
        col: x,
        row: y,
        modifiers: Modifiers::NONE,
    }));
    let screen = render(&mut a, 80, 24);
    assert!(!screen.contains("p60 "));
}

#[test]
fn sort_change_reseeds_the_glow() {
    let rig = Rig::new();
    let mut s = flat();
    let mut p = Processes::default();
    let many = |n: u32| -> Vec<ProcessRecord> {
        (1..=n)
            .map(|i| rec(i * 10, 0, &format!("p{i}"), u64::from(i) * 1000, 0))
            .collect()
    };
    let fr = rig.tick(many(30));
    p.build(Some(&fr), &s, "");
    let lit = |p: &Processes| {
        (1..=30u32)
            .filter(|&i| {
                p.glow_alpha(
                    &ProcKey {
                        pid: i * 10,
                        start_time: u64::from(i) * 100,
                    },
                    p.now_ns,
                ) > 0.0
            })
            .count()
    };
    let fr = rig.tick(many(30));
    p.build(Some(&fr), &s, "");
    assert_eq!(lit(&p), 0);
    // flip the direction: a wholly new top 10, but nothing glows
    s.process_table_sort_direction = match s.process_table_sort_direction {
        settings::SortDirection::Ascending => settings::SortDirection::Descending,
        settings::SortDirection::Descending => settings::SortDirection::Ascending,
    };
    let fr = rig.tick(many(30));
    p.build(Some(&fr), &s, "");
    assert_eq!(lit(&p), 0, "sort change");
    // another column
    s.process_table_sort_column = "pid".into();
    let fr = rig.tick(many(30));
    p.build(Some(&fr), &s, "");
    assert_eq!(lit(&p), 0, "column change");
    // with the sort unchanged, a newcomer entering the top still glows
    let mut recs = many(30);
    recs.push(rec(5, 0, "p2new", 0, 0));
    let fr = rig.tick(recs);
    p.build(Some(&fr), &s, "");
    assert!(p.glow_alpha(&ProcKey { pid: 5, start_time: 50 }, p.now_ns) > 0.0);
}

#[test]
fn held_climb_survives_a_filter_change() {
    let rig = Rig::new();
    let s = flat();
    let mut p = Processes::default();
    // memory descending: p30 first … p25 at rank 5
    let many = |boost: bool| -> Vec<ProcessRecord> {
        (1..=30u32)
            .map(|i| {
                let mem = if boost && i == 25 {
                    1_000_000
                } else {
                    u64::from(i) * 1000
                };
                rec(i * 10, 0, &format!("p{i}"), mem, 0)
            })
            .collect()
    };
    let p25 = ProcKey {
        pid: 250,
        start_time: 2500,
    };
    let fr = rig.tick(many(false));
    p.build(Some(&fr), &s, "");
    let fr = rig.tick(many(false));
    p.build(Some(&fr), &s, "");
    // typing a filter redraws the same sample: nothing reseeds or re-ranks
    p.build(Some(&fr), &s, "p2");
    // first sample after typing: p25 climbs to the top, not yet held
    let fr = rig.tick(many(true));
    p.build(Some(&fr), &s, "p2");
    assert_eq!(p.glow_alpha(&p25, p.now_ns), 0.0);
    // more typing, then the second sample: the climb held and glows
    p.build(Some(&fr), &s, "p25");
    let fr = rig.tick(many(true));
    p.build(Some(&fr), &s, "p25");
    assert!(p.glow_alpha(&p25, p.now_ns) > 0.0);
}

#[test]
fn rank_glow_and_exited_rows() {
    let rig = Rig::new();
    let s = flat();
    let mut p = Processes::default();
    let fr = rig.tick(three([3, 2, 1]));
    p.build(Some(&fr), &s, "");
    let k = |pid: u32| ProcKey {
        pid,
        start_time: u64::from(pid) * 10,
    };
    assert_eq!(p.glow_alpha(&k(1), p.now_ns), 0.0, "first table does not glow");
    let mut recs = three([3, 2, 1]);
    recs.push(rec(50, 0, "newbie", 0, 0));
    let fr = rig.tick(recs);
    p.build(Some(&fr), &s, "");
    assert!(p.glow_alpha(&k(50), p.now_ns) > 0.0);
    assert_eq!(p.glow_alpha(&k(1), p.now_ns), 0.0);
    // 30 exits: kept as Exited and fading
    let fr = rig.tick(vec![rec(1, 0, "launchd", 3, 0), rec(20, 1, "Safari", 2, 0)]);
    p.build(Some(&fr), &s, "");
    assert!(pids(&p).contains(&30));
    let mut a = app_with(fr, Caps::default());
    assert!(render(&mut a, 120, 30).contains("Exited"));
}

#[test]
fn confirmation_sends_process_action() {
    let rig = Rig::new();
    let fr = rig.tick(three([3, 2, 1]));
    let mut a = app_with(fr, Caps::default());
    a.settings = flat();
    render(&mut a, 120, 30);
    // End task, then cancel with n
    a.on_event(code(KeyCode::Delete));
    let screen = render(&mut a, 120, 30);
    assert!(screen.contains("END 1 PROCESS?"));
    assert!(screen.contains("Unsaved data in the selected processes may be lost."));
    a.on_event(key('n'));
    assert!(a.process_actions.is_empty());
    assert!(!render(&mut a, 120, 30).contains("END 1 PROCESS?"));
    // Esc cancels too
    a.on_event(key('e'));
    a.on_event(code(KeyCode::Esc));
    assert!(a.process_actions.is_empty());
    // y confirms
    a.on_event(key('e'));
    a.on_event(key('y'));
    assert_eq!(a.process_actions, vec![(pk(1), ProcessAction::Terminate)]);
    // force quit with a click on the button
    a.on_event(key('j'));
    a.on_event(key('K'));
    let screen = render(&mut a, 120, 30);
    assert!(screen.contains("FORCE QUIT 1 PROCESS?"));
    let (x, y) = find(&screen, "[ Force quit (y) ]").unwrap();
    a.on_event(click(x + 2, y));
    assert_eq!(a.process_actions[1], (pk(20), ProcessAction::Kill));
    // shift+delete with Enter
    a.on_event(Event::Key(KeyEvent::new(
        KeyCode::Delete,
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    )));
    a.on_event(code(KeyCode::Enter));
    assert_eq!(a.process_actions[2], (pk(20), ProcessAction::Kill));
    // suspend / resume need no confirmation
    a.on_event(key('z'));
    a.on_event(key('Z'));
    assert_eq!(
        a.process_actions[3..],
        [(pk(20), ProcessAction::Suspend), (pk(20), ProcessAction::Resume)]
    );

    // the engine forwards them to the provider; the reply becomes the notice
    rig.handle.push_action_result(Err(State::AccessDenied));
    let (key, action) = a.process_actions[0];
    let reply = rig.engine.process_action(key, action).recv_timeout(WAIT).unwrap();
    // the provider receives the full identity key (pid + start time)
    assert_eq!(rig.handle.action_calls(), vec![(pk(1), ProcessAction::Terminate)]);
    assert_eq!(action_notice(key, action, &reply), "End task 1: Access denied");
    assert_eq!(action_notice(pk(1), ProcessAction::Kill, &Ok(())), "Force quit 1: done");
    // gone or PID reused, as the provider found it right before acting
    assert_eq!(
        action_notice(pk(1), ProcessAction::Kill, &Err(State::Unavailable)),
        REUSED
    );
}

#[test]
fn exited_rows_refuse_actions() {
    let rig = Rig::new();
    rig.tick(vec![rec(7, 0, "gone", 1, 0)]);
    let fr = rig.tick(vec![]);
    let mut s = flat();
    let mut p = Processes::default();
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![7]);
    let mut ctx = EventCtx::new(Some(&fr), &mut s, "");
    p.on_event(&PageEvent::Action("end_task"), &mut ctx);
    assert!(p.confirm.is_none());
    assert!(ctx.process_actions.is_empty());
    assert_eq!(ctx.notice.as_deref(), Some(REUSED));
}

#[test]
fn hidden_columns_persist() {
    let rig = Rig::new();
    let fr = rig.tick(three([1, 2, 3]));
    let dir = std::env::temp_dir().join(format!("insider-proc-cols-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");
    let mut a = app_with(fr, Caps::default());
    a.settings_path = Some(path.clone());
    assert!(render(&mut a, 200, 50).contains("PID"));
    a.on_event(key('H'));
    assert!(render(&mut a, 200, 50).contains("COLUMNS"));
    a.on_event(code(KeyCode::Down));
    a.on_event(key(' '));
    assert_eq!(a.settings.process_table_hidden_columns, vec!["pid".to_string()]);
    a.on_event(key('H'));
    let screen = render(&mut a, 200, 50);
    assert!(!screen.contains("PID"));
    let loaded = Settings::load(&path);
    assert_eq!(loaded.settings.process_table_hidden_columns, vec!["pid".to_string()]);
    // name cannot be hidden; toggling again shows the column
    a.on_event(key('H'));
    a.on_event(code(KeyCode::Up));
    a.on_event(key(' '));
    a.on_event(code(KeyCode::Down));
    a.on_event(key(' '));
    assert!(a.settings.process_table_hidden_columns.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn navigation_selects_pid() {
    let rig = Rig::new();
    let fr = rig.tick(three([3, 2, 1]));
    let mut a = App::new(Settings::default(), Caps::default(), Some("summary"));
    a.on_frame(fr);
    // the caller does not know the start time; the row is matched by pid
    a.navigate(&Navigation {
        slug: "processes",
        target: Some(Target::Process(ProcKey { pid: 30, start_time: 0 })),
    });
    assert_eq!(a.page().slug(), "processes");
    a.on_event(key('e'));
    a.on_event(key('y'));
    // matched by pid, so the action targets pid 30
    assert_eq!(a.process_actions, vec![(pk(30), ProcessAction::Terminate)]);
}

#[test]
fn copy_and_hyperlinks_follow_caps() {
    let rig = Rig::new();
    let fr = rig.tick(three([3, 2, 1]));
    let mut a = app_with(fr.clone(), Caps::default());
    render(&mut a, 200, 50);
    a.on_event(key('y'));
    assert!(a.effects.is_empty());
    assert!(a.notice.as_deref().unwrap_or("").contains("Clipboard"));
    assert!(a.page().overlays().is_empty());

    let caps = Caps {
        clipboard_osc52: true,
        hyperlinks: true,
        ..Caps::default()
    };
    let mut a = app_with(fr, caps);
    render(&mut a, 200, 50);
    a.on_event(key('y'));
    assert!(matches!(a.effects.as_slice(), [Effect::Clipboard(row)] if !row.is_empty()));
    render(&mut a, 200, 50);
    let links = a.page().overlays();
    assert!(
        links
            .iter()
            .any(|o| matches!(o, Overlay::Link { url, .. } if url.starts_with("file:///usr/bin/launchd"))),
        "{links:?}"
    );
}

#[test]
fn inspector_lists_fields() {
    let rig = Rig::new();
    let fr = rig.tick(three([3 << 20, 2, 1]));
    let mut a = app_with(fr, Caps::default());
    a.on_event(code(KeyCode::Enter));
    let screen = render(&mut a, 200, 50);
    assert!(screen.contains("INSPECTOR"));
    assert!(screen.contains("Parent"));
    assert!(screen.contains("Kernel time"));
    assert!(!screen.contains("Command line"), "not_supported fields are left out");
    a.on_event(code(KeyCode::Esc));
    assert!(!render(&mut a, 200, 50).contains("INSPECTOR"));
}

#[test]
fn bindings_have_no_duplicates_or_global_clashes() {
    let page = Processes::default().bindings();
    assert!(keymap::duplicates(&page).is_empty());
    let globals = keymap::global_bindings();
    let allowed_shadow = [Chord::key(KeyCode::Esc)];
    for b in &page {
        for c in &b.chords {
            let clash = globals.iter().any(|g| g.chords.contains(c));
            assert!(
                !clash || allowed_shadow.contains(c),
                "{} shadows a global key",
                c.label()
            );
        }
    }
}

fn freeze(p: &mut Processes, fr: &EngineFrame, s: &mut Settings) {
    let mut ctx = EventCtx::new(Some(fr), s, "");
    assert!(p.on_event(&PageEvent::Action("freeze"), &mut ctx));
}

/// pid and CPU text of each row in display order
fn cpu_column(p: &mut Processes, fr: &EngineFrame, s: &Settings) -> Vec<(u32, String)> {
    p.build(Some(fr), s, "")
        .iter()
        .map(|r| (r.key().pid, Col::Cpu.text(r)))
        .collect()
}

#[test]
fn frozen_order_holds_while_values_update() {
    let rig = Rig::new();
    let mut s = flat();
    s.process_table_sort_column = "cpu".into();
    let mut p = Processes::default();
    let recs = |a: u64, b: u64, c: u64| {
        vec![
            rec(1, 0, "launchd", 10, a),
            rec(20, 0, "Safari", 10, b),
            rec(30, 0, "WebContent", 10, c),
        ]
    };
    rig.tick(recs(0, 0, 0));
    // 1 s later: 1 at 60 %, 20 at 30 %, 30 at 10 %
    let fr = rig.tick(recs(600_000_000, 300_000_000, 100_000_000));
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![1, 20, 30]);
    freeze(&mut p, &fr, &mut s);
    assert!(p.frozen());
    // the ranking flips: 30 busiest, 1 idle
    let fr = rig.tick(recs(600_000_000, 500_000_000, 1_000_000_000));
    let cpu = cpu_column(&mut p, &fr, &s);
    assert_eq!(
        cpu.iter().map(|c| c.0).collect::<Vec<_>>(),
        vec![1, 20, 30],
        "order held"
    );
    // the values did update (CPU is smoothed, so 20 and 30 swap places by value, not order)
    let num = |t: &str| t.trim_end_matches('%').parse::<f64>().unwrap();
    let pct = |pid: u32| num(&cpu.iter().find(|c| c.0 == pid).unwrap().1);
    assert!(pct(30) > pct(20), "{cpu:?}");
    // unfreezing re-sorts
    freeze(&mut p, &fr, &mut s);
    assert!(!p.frozen());
    let cpu = cpu_column(&mut p, &fr, &s);
    let shown: Vec<f64> = cpu.iter().map(|c| num(&c.1)).collect();
    assert!(shown.windows(2).all(|w| w[0] >= w[1]), "sorted by CPU again: {cpu:?}");
    assert_eq!(cpu.iter().map(|c| c.0).collect::<Vec<_>>(), vec![1, 30, 20]);
}

#[test]
fn frozen_order_appends_new_and_drops_exited() {
    let rig = Rig::new();
    let mut s = flat();
    let mut p = Processes::default();
    let fr = rig.tick(three([300, 200, 100]));
    p.build(Some(&fr), &s, "");
    freeze(&mut p, &fr, &mut s);
    // two newcomers, both bigger than everyone: appended at the end, in sort order between them
    let mut recs = three([100, 200, 300]);
    recs.push(rec(40, 0, "big", 900, 0));
    recs.push(rec(50, 0, "bigger", 1000, 0));
    let fr = rig.tick(recs);
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![1, 20, 30, 50, 40]);
    // 20 exits: it is shown as exited in its place, then drops out once gone, the rest holding
    let recs = vec![
        rec(1, 0, "launchd", 1, 0),
        rec(30, 20, "WebContent", 3, 0),
        rec(40, 0, "big", 900, 0),
        rec(50, 0, "bigger", 1000, 0),
    ];
    let fr = rig.tick(recs.clone());
    p.build(Some(&fr), &s, "");
    let shown = pids(&p);
    assert_eq!(
        shown.iter().filter(|&&pid| pid != 20).copied().collect::<Vec<_>>(),
        vec![1, 30, 50, 40]
    );
    for _ in 0..30 {
        rig.tick(recs.clone());
    }
    let fr = rig.tick(recs);
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![1, 30, 50, 40]);
    assert!(p.frozen());
}

#[test]
fn sorting_or_tree_toggle_unfreezes() {
    let rig = Rig::new();
    let fr = rig.tick(three([300, 200, 100]));
    for action in ["sort_next", "sort_prev", "sort_reverse", "tree"] {
        let mut s = flat();
        let mut p = Processes::default();
        p.build(Some(&fr), &s, "");
        freeze(&mut p, &fr, &mut s);
        let mut ctx = EventCtx::new(Some(&fr), &mut s, "");
        p.on_event(&PageEvent::Action(action), &mut ctx);
        assert!(!p.frozen(), "{action}");
    }
    // and it re-sorts: frozen at memory order, reversed sort shows ascending memory
    let mut s = flat();
    let mut p = Processes::default();
    p.build(Some(&fr), &s, "");
    freeze(&mut p, &fr, &mut s);
    let mut ctx = EventCtx::new(Some(&fr), &mut s, "");
    p.on_event(&PageEvent::Action("sort_reverse"), &mut ctx);
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![30, 20, 1]);
    // a header click too
    let mut a = app_with(fr, Caps::default());
    a.settings.process_tree_enabled = false;
    render(&mut a, 200, 50);
    a.on_event(key('f'));
    let screen = render(&mut a, 200, 50);
    let (x, y) = find(&screen, "PID").unwrap();
    a.on_event(click(x, y));
    assert!(!render(&mut a, 200, 50).contains("ORDER FROZEN"));
}

#[test]
fn frozen_tree_keeps_sibling_order() {
    let rig = Rig::new();
    let mut s = Settings::default();
    assert!(tree_enabled(&s));
    let mut p = Processes::default();
    let fam = |a: u64, b: u64, c: u64, extra: bool| {
        let mut v = vec![
            rec(1, 0, "launchd", 1, 0),
            rec(20, 1, "a", a, 0),
            rec(30, 1, "b", b, 0),
            rec(31, 30, "b-child", 1, 0),
            rec(40, 1, "c", c, 0),
        ];
        if extra {
            v.push(rec(50, 1, "d", 9999, 0));
            v.push(rec(32, 30, "b-child2", 9999, 0));
        }
        v
    };
    let fr = rig.tick(fam(300, 200, 100, false));
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![1, 20, 30, 31, 40]);
    freeze(&mut p, &fr, &mut s);
    // siblings reverse their memory ranking and two newcomers arrive: siblings hold, children stay
    // under their parents, a new child goes last among its siblings
    let fr = rig.tick(fam(100, 200, 300, true));
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![1, 20, 30, 31, 32, 40, 50]);
    // collapse / expand still work
    let mut ctx = EventCtx::new(Some(&fr), &mut s, "");
    p.on_event(&PageEvent::Action("collapse_all"), &mut ctx);
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![1]);
    let mut ctx = EventCtx::new(Some(&fr), &mut s, "");
    p.on_event(&PageEvent::Action("expand_all"), &mut ctx);
    p.build(Some(&fr), &s, "");
    assert_eq!(pids(&p), vec![1, 20, 30, 31, 32, 40, 50]);
    assert!(p.frozen());
}

#[test]
fn freeze_is_shown_and_never_saved() {
    let rig = Rig::new();
    let fr = rig.tick(three([300, 200, 100]));
    let mut a = app_with(fr, Caps::default());
    let before = a.settings.to_json();
    let screen = render(&mut a, 200, 50);
    assert!(!screen.contains("ORDER FROZEN"));
    assert!(screen.contains("Memory ▼"));
    a.on_event(key('f'));
    let screen = render(&mut a, 200, 50);
    assert!(screen.contains("ORDER FROZEN"), "{screen}");
    assert!(screen.contains("Memory ■"), "the sort arrow shows the freeze");
    assert_eq!(a.settings.to_json(), before, "nothing of the freeze is in the settings");
    a.on_event(key('f'));
    let screen = render(&mut a, 200, 50);
    assert!(!screen.contains("ORDER FROZEN"));
    assert!(screen.contains("Memory ▼"));
}

#[test]
fn a_frozen_table_does_not_glow_for_moves() {
    let rig = Rig::new();
    let mut s = flat();
    let mut p = Processes::default();
    let many = |rev: bool| -> Vec<ProcessRecord> {
        (1..=30u32)
            .map(|i| {
                let m = if rev { 31 - i } else { i };
                rec(i * 10, 0, &format!("p{i}"), u64::from(m) * 1000, 0)
            })
            .collect()
    };
    let fr = rig.tick(many(false));
    p.build(Some(&fr), &s, "");
    let fr = rig.tick(many(false));
    p.build(Some(&fr), &s, "");
    freeze(&mut p, &fr, &mut s);
    p.build(Some(&fr), &s, "");
    // the ranking turns upside down: unfrozen, rows from the bottom would enter the top and glow
    for _ in 0..2 {
        let fr = rig.tick(many(true));
        p.build(Some(&fr), &s, "");
    }
    let lit = (1..=30u32)
        .filter(|&i| p.glow_alpha(&pk(i * 10), p.now_ns) > 0.0)
        .count();
    assert_eq!(lit, 0, "nothing moved, nothing glows");
}
