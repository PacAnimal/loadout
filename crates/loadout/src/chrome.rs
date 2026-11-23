//! Window chrome: header, sidebar, status bar and the layout split between them.

use loadout_core::{Frame as EngineFrame, State, UpdateSpeed};
use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use ratatui::layout::{Alignment, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::odometer::{Gauges, Profile};
use crate::theme::Theme;

pub const HEADER_HEIGHT: u16 = 2;
pub const STATUS_HEIGHT: u16 = 1;
pub const SIDEBAR_DEFAULT: u16 = 18;
pub const SIDEBAR_MIN: u16 = 10;
pub const SIDEBAR_MAX: u16 = 40;
pub const BODY_MIN_WIDTH: u16 = 20;
pub const WORDMARK: &str = "LOADOUT";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Areas {
    pub header: Rect,
    pub sidebar: Rect,
    pub body: Rect,
    pub status: Rect,
}

/// Columns from the screen's left edge that the wordmark takes on the header's second row: a sized wordmark is two
/// rows high.
pub fn wordmark_end(sized: bool) -> u16 {
    if sized {
        1 + WORDMARK.chars().count() as u16 * 2
    } else {
        0
    }
}

/// Splits the screen. The sidebar narrows so the body keeps `BODY_MIN_WIDTH`; tiny screens drop it. The page's box
/// is the frame between them: its left border is the sidebar's last column and its top border the header's
/// second row (where the wordmark, ending at `mark_end`, leaves it free). It has no right border: its top and bottom
/// borders run out of the screen's right edge, and its bottom border out of the left one too ([`draw_base_line`]).
pub fn split(screen: Rect, sidebar: Option<u16>, status: bool, mark_end: u16) -> Areas {
    let header_h = HEADER_HEIGHT.min(screen.height);
    let status_h = if status && screen.height > header_h + STATUS_HEIGHT {
        STATUS_HEIGHT
    } else {
        0
    };
    let mid_h = screen.height.saturating_sub(header_h + status_h);
    let header = Rect {
        height: header_h,
        ..screen
    };
    let mid_y = screen.y + header_h;
    let status = Rect {
        y: mid_y + mid_h,
        height: status_h,
        ..screen
    };
    let side_w = sidebar
        .map(|w| {
            w.clamp(SIDEBAR_MIN, SIDEBAR_MAX)
                .min(screen.width.saturating_sub(BODY_MIN_WIDTH))
        })
        .filter(|w| *w >= SIDEBAR_MIN)
        .unwrap_or(0);
    let sidebar = Rect {
        x: screen.x,
        y: mid_y,
        width: side_w,
        height: mid_h,
    };
    let box_x = screen.x + side_w.saturating_sub(1);
    let raised = header_h == HEADER_HEIGHT && mid_h > 0 && box_x >= screen.x + mark_end;
    let body = Rect {
        x: box_x,
        y: mid_y - u16::from(raised),
        width: screen.right().saturating_sub(box_x),
        height: mid_h + u16::from(raised),
    };
    Areas {
        header,
        sidebar,
        body,
        status,
    }
}

/// `d:hh:mm:ss`, days unpadded.
pub fn format_uptime(secs: u64) -> String {
    let d = secs / 86_400;
    let h = secs / 3600 % 24;
    let m = secs / 60 % 60;
    let s = secs % 60;
    format!("{d}:{h:02}:{m:02}:{s:02}")
}

/// "Native providers healthy" or "N provider(s) degraded / unavailable".
pub fn health_summary(frame: Option<&EngineFrame>) -> (String, bool) {
    let Some(f) = frame else {
        return ("Waiting for first sample".into(), false);
    };
    let bad = f
        .snapshot
        .health
        .iter()
        .filter(|h| !matches!(h.state, State::Ok | State::NotSupported | State::NotApplicable))
        .count();
    if bad == 0 {
        ("Native providers healthy".into(), false)
    } else {
        let s = if bad == 1 { "" } else { "s" };
        (format!("{bad} provider{s} degraded / unavailable"), true)
    }
}

/// Sidebar row index under a cell.
pub fn sidebar_hit(sidebar: Rect, col: u16, row: u16, pages: usize) -> Option<usize> {
    if sidebar.width == 0 || col < sidebar.x || col >= sidebar.x + sidebar.width || row < sidebar.y {
        return None;
    }
    // row 0 of the sidebar is the heading, pages start one row below
    let i = usize::from(row - sidebar.y).checked_sub(1)?;
    (i < pages).then_some(i)
}

/// The column of the sidebar's right border (drag handle).
pub fn sidebar_handle(sidebar: Rect) -> Option<u16> {
    (sidebar.width > 0).then(|| sidebar.x + sidebar.width - 1)
}

pub fn draw_sidebar(f: &mut Frame, area: Rect, titles: &[&str], current: usize, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let block = Block::new().style(theme.panel());
    f.render_widget(block, area);
    let inner = Rect {
        width: area.width.saturating_sub(1),
        ..area
    };
    let mut lines = vec![Line::from(Span::styled(" PAGES", theme.label()))];
    for (i, t) in titles.iter().enumerate() {
        let w = usize::from(inner.width).saturating_sub(3);
        let digit = if i < 9 { format!("{}", i + 1) } else { " ".into() };
        if i == current {
            lines.push(Line::from(vec![
                Span::styled("▶", theme.selection().patch(theme.accent())),
                Span::styled(format!("{digit} {t:<w$}"), theme.selection()),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::styled(" ", theme.panel()),
                Span::styled(digit, theme.ghost()),
                Span::styled(format!(" {t}"), theme.value()),
            ]));
        }
    }
    // its last column is the page box's left border
    f.render_widget(Paragraph::new(lines), inner);
}

/// The page box's bottom border (`page_box`'s last row) run out to both screen edges: the line over the status bar.
/// Where it meets the box's left side and the status bar's separators the junction pass joins them (`┴`, `┬`, `┼`).
pub fn draw_base_line(f: &mut Frame, page_box: Rect, screen: Rect, theme: &Theme) {
    if page_box.height == 0 {
        return;
    }
    let y = page_box.bottom() - 1;
    for (from, to) in [(screen.x, page_box.x), (page_box.right(), screen.right())] {
        if to > from {
            let line = "─".repeat(usize::from(to - from));
            let row = Rect::new(from, y, to - from, 1);
            f.render_widget(Paragraph::new(Span::styled(line, theme.border())), row);
        }
    }
}

/// Draws the header: the wordmark, then host, OS and (`uptime`) the uptime on the right. Its second row is the page
/// box's top border ([`split`]). Returns the area reserved for the OSC 66 wordmark when `sized` is true.
pub fn draw_header(
    f: &mut Frame,
    area: Rect,
    frame: Option<&EngineFrame>,
    sized: bool,
    uptime: bool,
    theme: &Theme,
) -> Option<Rect> {
    if area.height == 0 {
        return None;
    }
    f.render_widget(Block::new().style(theme.panel()), area);
    let mark_w = WORDMARK.chars().count() as u16 * if sized { 2 } else { 1 };
    let mark = Rect {
        x: area.x + 1,
        y: area.y,
        width: mark_w.min(area.width.saturating_sub(1)),
        height: if sized { area.height.min(2) } else { 1 },
    };
    let reserved = if sized && mark.width == mark_w && mark.height == 2 {
        // cells under the sized text are left to the terminal
        let buf = f.buffer_mut();
        for y in mark.top()..mark.bottom() {
            for x in mark.left()..mark.right() {
                if let Some(c) = buf.cell_mut((x, y)) {
                    c.set_symbol(" ").set_diff_option(CellDiffOption::Skip);
                }
            }
        }
        Some(mark)
    } else {
        f.render_widget(Paragraph::new(Span::styled(WORDMARK, theme.highlight())), mark);
        None
    };
    let sys = frame.and_then(|f| f.snapshot.system.shown_ref());
    let host = sys
        .and_then(|s| s.hostname.shown_ref().cloned())
        .unwrap_or_else(|| loadout_render::format::MISSING.into());
    let os = sys
        .map(|s| {
            let name = s.os_name.shown_ref().cloned().unwrap_or_default();
            let ver = s.os_version.shown_ref().cloned().unwrap_or_default();
            format!("{name} {ver}").trim().to_string()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| loadout_render::format::MISSING.into());
    let mut info = vec![
        Span::styled("HOST ", theme.label()),
        Span::styled(host, theme.value()),
        Span::styled("   OS ", theme.label()),
        Span::styled(os, theme.value()),
    ];
    if uptime {
        let up = frame
            .and_then(|f| f.derived.uptime_s.shown())
            .map_or_else(|| loadout_render::format::MISSING.into(), format_uptime);
        info.extend([
            Span::styled("   UPTIME ", theme.label()),
            Span::styled(up, theme.highlight()),
        ]);
    }
    info.push(Span::raw(" "));
    let info = Line::from(info);
    let right = Rect {
        x: area.x + mark_w + 2,
        width: area.width.saturating_sub(mark_w + 2),
        height: 1,
        ..area
    };
    f.render_widget(Paragraph::new(info).alignment(Alignment::Right), right);
    reserved
}

pub struct StatusInfo<'a> {
    pub frame: Option<&'a EngineFrame>,
    pub speed: UpdateSpeed,
    pub paused: bool,
    pub uptime_visible: bool,
}

/// Status bar fields; processes, CPU and memory count through
/// `gauges`.
pub fn status_spans<'a>(info: &StatusInfo, gauges: &mut Gauges, theme: &Theme) -> Vec<Span<'a>> {
    let missing = || loadout_render::format::MISSING.to_string();
    let d = info.frame.map(|f| &f.derived);
    // whole quanta on a whole count: a display off the count is ≥ 1 away, past the band, so the
    // readout always lands on the count itself
    let procs = gauges
        .follow(
            "status.processes",
            d.and_then(|d| d.process_count.get()).map(|n| n as f64),
            &Profile::READOUT,
        )
        .map_or_else(missing, |n| format!("{n:.0}"));
    let pct = |key: &str, v: Option<f64>, gauges: &mut Gauges| {
        crate::pages::value_text(gauges.follow(key, v, &Profile::METER))
    };
    let cpu = pct("status.cpu", crate::pages::cpu_pct(info.frame), gauges);
    let mem = pct("status.memory", crate::pages::mem_pct(info.frame), gauges);
    let up = d.and_then(|d| d.uptime_s.shown()).map_or_else(missing, format_uptime);
    let generation = info.frame.map_or(0, |f| f.snapshot.generation);
    let (health, degraded) = health_summary(info.frame);
    let sep = || Span::styled(" │ ", theme.border());
    let mut v = vec![
        Span::styled(" Processes ", theme.label()),
        Span::styled(procs, theme.value()),
        sep(),
        Span::styled("CPU ", theme.label()),
        Span::styled(cpu, theme.value()),
        sep(),
        Span::styled("Memory ", theme.label()),
        Span::styled(mem, theme.value()),
    ];
    if info.uptime_visible {
        v.extend([
            sep(),
            Span::styled("Up time ", theme.label()),
            Span::styled(up, theme.value()),
        ]);
    }
    v.extend([
        sep(),
        Span::styled(health, if degraded { theme.warning() } else { theme.value() }),
        sep(),
        Span::styled(format!("Generation {generation}"), theme.value()),
        sep(),
        Span::styled(info.speed.label().to_string(), theme.accent()),
    ]);
    if info.paused {
        v.extend([sep(), Span::styled("❚❚ PAUSED", theme.warning())]);
    }
    // the last field closed off from the empty rest of the bar
    v.push(Span::styled(" │", theme.border()));
    v
}

pub fn draw_status(f: &mut Frame, area: Rect, info: &StatusInfo, gauges: &mut Gauges, theme: &Theme) {
    if area.height == 0 {
        return;
    }
    f.render_widget(
        Paragraph::new(Line::from(status_spans(info, gauges, theme))).style(theme.panel()),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uptime_format() {
        assert_eq!(format_uptime(0), "0:00:00:00");
        assert_eq!(format_uptime(59), "0:00:00:59");
        assert_eq!(format_uptime(3_661), "0:01:01:01");
        assert_eq!(format_uptime(86_399), "0:23:59:59");
        assert_eq!(format_uptime(86_400 * 12 + 3_600 * 5 + 7), "12:05:00:07");
    }

    #[test]
    fn layout_split() {
        let s = Rect::new(0, 0, 100, 30);
        let a = split(s, Some(18), true, 0);
        assert_eq!(a.header, Rect::new(0, 0, 100, 2));
        assert_eq!(a.sidebar, Rect::new(0, 2, 18, 27));
        // the page box: left border on the sidebar's last column, top border on the header's second row, out to the
        // right edge
        assert_eq!(a.body, Rect::new(17, 1, 83, 28));
        assert_eq!(a.status, Rect::new(0, 29, 100, 1));
        let b = split(s, None, false, 0);
        assert_eq!(b.sidebar.width, 0);
        assert_eq!(b.body, Rect::new(0, 1, 100, 29));
        assert_eq!(b.status.height, 0);
        // a sized wordmark takes the header's second row: a box that would reach under it starts a row lower
        let mark = wordmark_end(true);
        assert_eq!(mark, 15);
        assert_eq!(split(s, Some(18), true, mark).body, Rect::new(17, 1, 83, 28));
        assert_eq!(split(s, Some(10), true, mark).body, Rect::new(9, 2, 91, 27));
        assert_eq!(split(s, None, true, mark).body, Rect::new(0, 2, 100, 27));
        // clamp and narrow screens
        assert_eq!(split(s, Some(200), true, 0).sidebar.width, SIDEBAR_MAX);
        assert_eq!(split(s, Some(1), true, 0).sidebar.width, SIDEBAR_MIN);
        assert_eq!(split(Rect::new(0, 0, 25, 10), Some(18), true, 0).sidebar.width, 0);
        assert_eq!(split(Rect::new(0, 0, 35, 10), Some(18), true, 0).sidebar.width, 15);
        let tiny = split(Rect::new(0, 0, 10, 2), Some(18), true, 0);
        assert_eq!(tiny.body.height, 0);
        assert_eq!(tiny.status.height, 0);
    }

    #[test]
    fn sidebar_hits() {
        let side = Rect::new(0, 2, 18, 20);
        assert_eq!(sidebar_hit(side, 3, 2, 4), None);
        assert_eq!(sidebar_hit(side, 3, 3, 4), Some(0));
        assert_eq!(sidebar_hit(side, 3, 6, 4), Some(3));
        assert_eq!(sidebar_hit(side, 3, 7, 4), None);
        assert_eq!(sidebar_hit(side, 18, 3, 4), None);
        assert_eq!(sidebar_handle(side), Some(17));
    }

    #[test]
    fn health_without_frame() {
        assert_eq!(health_summary(None).0, "Waiting for first sample");
    }

    fn status_frame(procs: u64, cpu: f64, mem: f64) -> EngineFrame {
        use std::sync::Arc;

        use loadout_core::{DeriveOptions, Deriver, Snapshot, Value};
        let snapshot = Arc::new(Snapshot::default());
        let mut d = Deriver::new(DeriveOptions::default()).update(&snapshot);
        d.process_count = Value::ok(procs);
        d.cpu.total.utilisation = Value::ok(cpu);
        d.memory.used_pct = Value::ok(mem);
        EngineFrame {
            snapshot,
            derived: Arc::new(d),
        }
    }

    // (processes, cpu, memory) texts of the status bar
    fn status_texts(frame: Option<&EngineFrame>, gauges: &mut Gauges) -> (String, String, String) {
        let info = StatusInfo {
            frame,
            speed: UpdateSpeed::default(),
            paused: false,
            uptime_visible: true,
        };
        let spans = status_spans(&info, gauges, &Theme::default());
        let text = |i: usize| spans[i].content.to_string();
        (text(1), text(4), text(7))
    }

    #[test]
    fn status_shows_readings_on_first_sight() {
        let fr = status_frame(312, 42.5, 63.4);
        let mut g = Gauges::new();
        g.begin_frame(0);
        let (p, c, m) = status_texts(Some(&fr), &mut g);
        g.end_frame();
        assert_eq!((p.as_str(), c.as_str(), m.as_str()), ("312", "42.5%", "63.4%"));
        assert!(!g.is_moving());
        let (p, c, m) = status_texts(None, &mut Gauges::new());
        let missing = loadout_render::format::MISSING;
        assert_eq!((p.as_str(), c.as_str(), m.as_str()), (missing, missing, missing));
    }

    #[test]
    fn status_counts_like_a_speedometer() {
        let mut g = Gauges::new();
        let mut t = 0;
        g.begin_frame(t);
        status_texts(Some(&status_frame(300, 10.0, 50.0)), &mut g);
        g.end_frame();
        // the next sample jumps; redrawn at 30 fps until settled
        let next = status_frame(320, 37.3, 50.0);
        let (mut procs, mut cpus) = (Vec::new(), Vec::new());
        for _ in 0..1000 {
            t += 33_000_000;
            g.begin_frame(t);
            let (p, c, m) = status_texts(Some(&next), &mut g);
            g.end_frame();
            assert!(p.parse::<u64>().is_ok(), "integer count: {p}");
            assert_eq!(m, "50.0%");
            procs.push(p);
            cpus.push(c);
            if !g.is_moving() {
                break;
            }
        }
        assert!(!g.is_moving());
        assert_eq!(procs.last().unwrap(), "320", "settles exactly");
        assert_eq!(cpus.last().unwrap(), "37.3%", "settles exactly");
        assert!(procs.iter().any(|p| p != "300" && p != "320"), "{procs:?}");
        assert!(cpus.iter().any(|c| c != "10.0%" && c != "37.3%"), "{cpus:?}");
        let counts: Vec<u64> = procs.iter().map(|p| p.parse().unwrap()).collect();
        assert!(counts.windows(2).all(|w| w[1] >= w[0]), "monotone: {counts:?}");
        assert!(counts.iter().all(|&n| n <= 320), "no overshoot: {counts:?}");
    }
}
