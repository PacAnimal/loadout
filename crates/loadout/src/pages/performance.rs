//! Performance page: device list with mini graphs, the selected device's graphs and detail fields.

mod detail;
mod devices;
// draw-at-every-size regression for every page (lives here: pages/mod.rs is not this module's)
#[cfg(test)]
mod fuzz;
#[cfg(test)]
mod tests;

use loadout_core::Frame as EngineFrame;
use loadout_core::history::ids;
use loadout_core::raw::CoreClass;
use loadout_kitty::{KeyCode, MouseEvent, MouseKind};
use loadout_render::format;
use loadout_render::{GraphGeometry, PlotRect, memory_range_for};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::gfx::{GraphView, GraphWidget, RangeKind, series_points};
use crate::keymap::{Action, Binding, Chord, Context};
use crate::odometer::Gauges;
use crate::page::{Ctx, EventCtx, ListNav, Page, PageEvent, Target};
use crate::pages::{cpu_pct, value_text};
use crate::settings::Settings;
use crate::theme::Theme;
use detail::{gauge_key, or_missing, show};
use devices::{Device, Kind};

const SLUG: &str = "performance";
const ACT_GRAPH: &str = "performance.graph";
const ACT_KERNEL: &str = "performance.kernel";
const ACT_COMBINED: &str = "performance.combined";
/// inner width from which the device list is a column; below it is a one-line tab strip
const WIDE_MIN: u16 = 100;
/// rows per device in the list column (3 content rows + 1 gap)
const ITEM_H: u16 = 4;

/// "Change graph to" modes of the CPU graph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GraphMode {
    #[default]
    Overall,
    Logical,
    /// efficiency vs performance (core class); offered on hybrid CPUs only
    Classes,
}

impl GraphMode {
    pub fn label(self) -> &'static str {
        match self {
            GraphMode::Overall => "Overall",
            GraphMode::Logical => "Logical processors",
            GraphMode::Classes => "Efficiency vs Performance",
        }
    }

    pub fn next(self, hybrid: bool) -> Self {
        match self {
            GraphMode::Overall => GraphMode::Logical,
            GraphMode::Logical if hybrid => GraphMode::Classes,
            _ => GraphMode::Overall,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pane {
    #[default]
    List,
    Detail,
}

#[derive(Debug, Default)]
pub struct Performance {
    pub mode: GraphMode,
    pub kernel: bool,
    pub focus: Pane,
    /// one entry per device; its area is the list in item units (see `list_area`)
    nav: ListNav,
    list_area: Rect,
    strip_area: Rect,
    /// tab strip hit ranges: `(x0, x1, device index)`
    strip: Vec<(u16, u16, usize)>,
    detail_area: Rect,
    detail_scroll: usize,
    detail_max: usize,
    /// target from [`Page::reveal`] (`kind`, `kind:id` or an id); written to the settings on the next event
    pending: Option<String>,
    /// device ids of the last draw, to accept bare-id targets
    seen: Vec<String>,
    /// `kind:id` selected in the last draw
    shown: Option<String>,
}

fn select(devs: &[Device], i: usize, s: &mut Settings) -> bool {
    let Some(d) = devs.get(i) else {
        return false;
    };
    devices::store(s, d.kind, &d.id);
    true
}

fn inside(r: Rect, col: u16, row: u16) -> bool {
    col >= r.x && col < r.right() && row >= r.y && row < r.bottom()
}

impl Performance {
    /// Selected row: a pending reveal of a present kind, else the persisted selection.
    fn current(&self, devs: &[Device], s: &Settings) -> usize {
        self.pending
            .as_deref()
            .and_then(|t| devices::find(devs, t))
            .unwrap_or_else(|| devices::resolve(devs, s))
    }

    fn on_action(&mut self, name: &str, devs: &[Device], sel: usize, ctx: &mut EventCtx) -> bool {
        match name {
            ACT_GRAPH => {
                self.mode = self.mode.next(devices::hybrid(ctx.frame));
                true
            }
            ACT_KERNEL => {
                self.kernel = !self.kernel;
                true
            }
            ACT_COMBINED => {
                let Some(d) = devs.get(sel) else {
                    return false;
                };
                let s = &mut *ctx.settings;
                match d.kind {
                    Kind::Disk => s.combined_disks = !s.combined_disks,
                    Kind::Network => s.combined_network = !s.combined_network,
                    Kind::Cpu | Kind::Memory => return false,
                }
                // the combined row, or the first device of the kind once split
                devices::store(s, d.kind, "");
                true
            }
            _ => false,
        }
    }

    fn scroll_detail(&mut self, delta: isize) -> bool {
        let next = self.detail_scroll.saturating_add_signed(delta).min(self.detail_max);
        let changed = next != self.detail_scroll;
        self.detail_scroll = next;
        changed
    }

    fn on_key(&mut self, code: KeyCode, devs: &[Device], sel: usize, s: &mut Settings) -> bool {
        let last = devs.len().saturating_sub(1);
        let page = usize::from(self.nav.area.height.max(1));
        match (self.focus, code) {
            (_, KeyCode::Enter | KeyCode::Right) => {
                self.focus = Pane::Detail;
                true
            }
            (Pane::Detail, KeyCode::Left | KeyCode::Backspace) => {
                self.focus = Pane::List;
                true
            }
            (Pane::List, KeyCode::Up | KeyCode::Char('k')) => select(devs, sel.saturating_sub(1), s),
            (Pane::List, KeyCode::Down | KeyCode::Char('j')) => select(devs, (sel + 1).min(last), s),
            (Pane::List, KeyCode::Home) => select(devs, 0, s),
            (Pane::List, KeyCode::End) => select(devs, last, s),
            (Pane::List, KeyCode::PageUp) => select(devs, sel.saturating_sub(page), s),
            (Pane::List, KeyCode::PageDown) => select(devs, (sel + page).min(last), s),
            (Pane::Detail, KeyCode::Up | KeyCode::Char('k')) => self.scroll_detail(-1),
            (Pane::Detail, KeyCode::Down | KeyCode::Char('j')) => self.scroll_detail(1),
            (Pane::Detail, KeyCode::PageUp) => self.scroll_detail(-5),
            (Pane::Detail, KeyCode::PageDown) => self.scroll_detail(5),
            (Pane::Detail, KeyCode::Home) => self.scroll_detail(isize::MIN),
            (Pane::Detail, KeyCode::End) => self.scroll_detail(isize::MAX),
            _ => false,
        }
    }

    fn on_mouse(&mut self, m: &MouseEvent, devs: &[Device], sel: usize, s: &mut Settings) -> bool {
        let last = devs.len().saturating_sub(1);
        if inside(self.strip_area, m.col, m.row) {
            return match m.kind {
                MouseKind::Down => {
                    let hit = self.strip.iter().find(|(a, b, _)| m.col >= *a && m.col < *b);
                    match hit {
                        Some(&(_, _, i)) => {
                            self.focus = Pane::List;
                            select(devs, i, s)
                        }
                        None => false,
                    }
                }
                MouseKind::ScrollDown => select(devs, (sel + 1).min(last), s),
                MouseKind::ScrollUp => select(devs, sel.saturating_sub(1), s),
                _ => false,
            };
        }
        if inside(self.list_area, m.col, m.row) {
            // map item rows onto the one-row-per-item model of ListNav
            let mut item = *m;
            item.row = self.list_area.y + (m.row - self.list_area.y) / ITEM_H;
            self.nav.selected = sel;
            if !self.nav.on_mouse(&item, devs.len()) {
                return false;
            }
            if m.kind == MouseKind::Down {
                self.focus = Pane::List;
            }
            if self.nav.selected != sel {
                select(devs, self.nav.selected, s);
            }
            return true;
        }
        if inside(self.detail_area, m.col, m.row) {
            return match m.kind {
                MouseKind::Down => {
                    let changed = self.focus != Pane::Detail;
                    self.focus = Pane::Detail;
                    changed
                }
                MouseKind::ScrollDown => self.scroll_detail(3),
                MouseKind::ScrollUp => self.scroll_detail(-3),
                _ => false,
            };
        }
        false
    }
}

impl Page for Performance {
    fn title(&self) -> &'static str {
        "Performance"
    }

    fn slug(&self) -> &'static str {
        SLUG
    }

    fn bindings(&self) -> Vec<Binding> {
        // `k` is list navigation here, so kernel times sit on `K`
        let b = |c: char, a: &'static str, d: &'static str| {
            Binding::new(&[Chord::ch(c)], Action::Page(a), d, Context::Page(SLUG))
        };
        vec![
            b(
                'g',
                ACT_GRAPH,
                "CPU: change graph to (overall / logical / efficiency vs performance)",
            ),
            b('K', ACT_KERNEL, "CPU: show / hide kernel times"),
            b('c', ACT_COMBINED, "Disk / network: toggle combined view"),
        ]
    }

    fn on_event(&mut self, ev: &PageEvent, ctx: &mut EventCtx) -> bool {
        let devs = devices::list(ctx.frame, ctx.settings);
        let sel = self.current(&devs, ctx.settings);
        if self.pending.take().is_some() {
            select(&devs, sel, ctx.settings);
        }
        match ev {
            PageEvent::Action(a) => self.on_action(a, &devs, sel, ctx),
            PageEvent::Key(k) => self.on_key(k.code, &devs, sel, ctx.settings),
            PageEvent::Mouse(m) => self.on_mouse(m, &devs, sel, ctx.settings),
        }
    }

    fn reveal(&mut self, target: &Target) -> bool {
        let Target::Device(t) = target else {
            return false;
        };
        let ok = match t.split_once(':') {
            Some((kind, _)) => Kind::from_token(kind).is_some(),
            // a bare id must be a device seen in the last draw
            None => Kind::from_token(t).is_some() || (!t.is_empty() && self.seen.iter().any(|id| id == t)),
        };
        if !ok {
            return false;
        }
        self.pending = Some(t.clone());
        self.focus = Pane::List;
        true
    }

    /// `kind:id` of the row selected in the last draw
    fn selected_target(&self, _s: &Settings) -> Option<Target> {
        self.shown.clone().map(Target::Device)
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &mut Ctx) {
        let t = ctx.theme;
        let devs = devices::list(ctx.frame, ctx.settings);
        self.seen = devs.iter().filter(|d| !d.id.is_empty()).map(|d| d.id.clone()).collect();
        let sel = self.current(&devs, ctx.settings);
        self.shown = devs.get(sel).map(|d| format!("{}:{}", d.kind.token(), d.id));
        let block = t.page_block(self.title());
        let inner = block.inner(area);
        f.render_widget(block, area);
        self.strip.clear();
        self.strip_area = Rect::ZERO;
        self.list_area = Rect::ZERO;
        let detail = if inner.width >= WIDE_MIN && inner.height >= ITEM_H * 2 {
            let lw = (inner.width / 5).clamp(24, 34);
            let [list, detail] = Layout::horizontal([Constraint::Length(lw + 2), Constraint::Fill(1)]).areas(inner);
            let sep = Block::new().borders(Borders::RIGHT).border_style(t.border());
            let list_inner = sep.inner(list);
            f.render_widget(sep, list);
            self.draw_list(
                f,
                Rect {
                    width: lw,
                    ..list_inner
                },
                &devs,
                sel,
                ctx,
            );
            detail
        } else {
            let [strip, detail] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(inner);
            self.draw_strip(f, strip, &devs, sel, ctx);
            detail
        };
        self.detail_area = detail;
        if let Some(d) = devs.get(sel) {
            self.draw_device(f, detail, d, ctx);
        }
    }
}

// ---- values

/// A live rate counting through `gauges` under `key`; byte rate unless `bits` picks a network unit.
fn rate_text(g: &mut Gauges, key: &str, v: &loadout_core::Value<f64>, bits: Option<bool>) -> String {
    or_missing(detail::live_rate(g, key, v, |x| format::rate(x, bits)))
}

fn pct_text(v: &loadout_core::Value<f64>) -> String {
    or_missing(show(v, |x| format::percent(*x)))
}

/// Value rows of a list item (row 2 and row 3).
fn item_lines(d: &Device, fr: Option<&EngineFrame>, s: &Settings, g: &mut Gauges) -> (String, String) {
    let Some(fr) = fr else {
        return (format::MISSING.to_string(), d.subtitle.clone());
    };
    let dv = &fr.derived;
    let bits = Some(detail::bits(s));
    match d.kind {
        Kind::Cpu => {
            let speed = show(&detail::cpu_speed(fr), |h| format::frequency(*h as f64));
            (
                value_text(cpu_pct(Some(fr))),
                speed.unwrap_or_else(|| d.subtitle.clone()),
            )
        }
        Kind::Memory => {
            let m = &dv.memory;
            let used = or_missing(show(&m.used, |b| format::bytes(*b as f64)));
            let pct = m.used_pct.shown().map(format::percent_int).unwrap_or_default();
            let total = m.total.shown().map(|b| format!("of {}", format::bytes(b as f64)));
            (format!("{used} ({pct})"), total.unwrap_or_default())
        }
        Kind::Disk if d.combined() => (
            format!(
                "R {}",
                rate_text(g, &gauge_key(d, "item", "read"), &dv.disk_total.read_rate, None)
            ),
            format!(
                "W {}",
                rate_text(g, &gauge_key(d, "item", "write"), &dv.disk_total.write_rate, None)
            ),
        ),
        Kind::Disk => {
            let active = dv.disks.iter().find(|x| x.id == d.id).map(|x| pct_text(&x.active));
            let sub = if d.subtitle.is_empty() {
                d.tag.clone()
            } else {
                d.subtitle.clone()
            };
            (or_missing(active), sub)
        }
        Kind::Network => {
            let (tx, rx) = if d.combined() {
                (&dv.net_total.tx_rate, &dv.net_total.rx_rate)
            } else {
                match dv.nets.iter().find(|n| n.name == d.id) {
                    Some(n) => (&n.tx_rate, &n.rx_rate),
                    None => return (format::MISSING.to_string(), String::new()),
                }
            };
            (
                format!("S {}", rate_text(g, &gauge_key(d, "item", "send"), tx, bits)),
                format!("R {}", rate_text(g, &gauge_key(d, "item", "receive"), rx, bits)),
            )
        }
    }
}

/// One short value for the tab strip.
fn compact(d: &Device, fr: Option<&EngineFrame>, s: &Settings, g: &mut Gauges) -> String {
    let Some(fr) = fr else {
        return format::MISSING.to_string();
    };
    let dv = &fr.derived;
    match d.kind {
        Kind::Cpu => value_text(cpu_pct(Some(fr))),
        Kind::Memory => or_missing(show(&dv.memory.used_pct, |p| format::percent_int(*p))),
        Kind::Disk if d.combined() => match detail::max_active(fr) {
            Some(a) => format::percent_int(a),
            None => format::MISSING.to_string(),
        },
        Kind::Disk => or_missing(
            dv.disks
                .iter()
                .find(|x| x.id == d.id)
                .and_then(|x| show(&x.active, |p| format::percent_int(*p))),
        ),
        Kind::Network => {
            let (tx, rx) = if d.combined() {
                (dv.net_total.tx_rate.shown(), dv.net_total.rx_rate.shown())
            } else {
                let n = dv.nets.iter().find(|n| n.name == d.id);
                (n.and_then(|n| n.tx_rate.shown()), n.and_then(|n| n.rx_rate.shown()))
            };
            let sum = match (tx, rx) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
            };
            g.rate(&gauge_key(d, "tab", "sum"), sum, |v| {
                format::rate(v, Some(detail::bits(s)))
            })
        }
    }
}

// ---- graphs

type SeriesList = Vec<(String, String)>;

fn widget<'s>(key: String, label: &str, series: &'s [(String, String)], range: RangeKind) -> GraphWidget<'s> {
    series
        .iter()
        .fold(GraphWidget::new(key, label).range(range), |w, (id, l)| {
            w.series(id.as_str(), l.as_str())
        })
}

/// Dynamic memory axis over the visible window.
fn memory_range(ctx: &Ctx, cols: u16) -> RangeKind {
    let w = ctx.slots.dip_width(cols);
    let v = &ctx.view;
    let pts = series_points(ctx.history, ids::MEM_USED_PCT, v, w);
    let geo = GraphGeometry {
        plot: PlotRect::new(0.0, 0.0, w, 1.0),
        shown_ns: v.shown_ns,
        ns_per_pixel: v.ns_per_pixel,
        multiplier: v.multiplier,
        smooth: v.smooth,
        tail_ease_ns: v.tail_ease_ns,
    };
    let total = ctx.frame.and_then(|f| f.derived.memory.total.shown()).map(|b| b as f64);
    let r = memory_range_for(&pts, &geo, total, false);
    RangeKind::Fixed(r.min, r.max)
}

/// Main series of a device, as drawn in its list mini graph.
fn mini_series(d: &Device) -> (SeriesList, RangeKind) {
    match (d.kind, d.combined()) {
        (Kind::Cpu, _) => (
            vec![(ids::CPU_TOTAL_UTILISATION.into(), "Utilization".into())],
            RangeKind::Percent,
        ),
        (Kind::Memory, _) => (vec![(ids::MEM_USED_PCT.into(), "In use %".into())], RangeKind::Percent),
        (Kind::Disk, true) => (
            vec![
                (ids::DISK_TOTAL_READ_RATE.into(), "Read".into()),
                (ids::DISK_TOTAL_WRITE_RATE.into(), "Write".into()),
            ],
            RangeKind::Throughput,
        ),
        (Kind::Disk, false) => (vec![(ids::disk_active(&d.id), "Active".into())], RangeKind::Percent),
        (Kind::Network, true) => (
            vec![
                (ids::NET_TOTAL_TX_RATE.into(), "Send".into()),
                (ids::NET_TOTAL_RX_RATE.into(), "Receive".into()),
            ],
            RangeKind::Throughput,
        ),
        (Kind::Network, false) => (
            vec![
                (ids::net_tx_rate(&d.id), "Send".into()),
                (ids::net_rx_rate(&d.id), "Receive".into()),
            ],
            RangeKind::Throughput,
        ),
    }
}

/// A framed panel: `[ TITLE ]` left, the big current value top-right.
fn panel<'a>(t: &Theme, title: &str, value: &str) -> Block<'a> {
    t.block(title).title_top(
        Line::from(vec![
            Span::styled("[ ", t.border()),
            Span::styled(value.to_string(), t.title()),
            Span::styled(" ]", t.border()),
        ])
        .right_aligned(),
    )
}

/// `(cols, rows)` of a grid for `n` mini graphs: the most square cells (a cell is about 1:2).
fn grid_dims(n: usize, w: u16, h: u16) -> (u16, u16) {
    let mut best = (1, n.max(1) as u16);
    let mut score = -1.0;
    for cols in 1..=n.max(1) {
        let rows = n.div_ceil(cols);
        let cw = f64::from(w) / cols as f64;
        let ch = f64::from(h) / rows as f64;
        if ch < 1.0 || cw < 3.0 {
            continue;
        }
        let s = cw.min(ch * 2.0);
        if s > score {
            score = s;
            best = (cols as u16, rows as u16);
        }
    }
    best
}

fn hint<'a>(t: &Theme, key: &str, text: String) -> Vec<Span<'a>> {
    vec![
        Span::styled(format!("[{key}] "), t.accent()),
        Span::styled(text, t.label()),
        Span::raw("  "),
    ]
}

impl Performance {
    fn view(&self, ctx: &Ctx) -> GraphView {
        GraphView {
            filled_secondary: self.kernel,
            ..ctx.view
        }
    }

    fn draw_list(&mut self, f: &mut Frame, area: Rect, devs: &[Device], sel: usize, ctx: &mut Ctx) {
        let visible = (area.height / ITEM_H).max(1);
        self.list_area = area;
        self.nav.selected = sel;
        self.nav.layout(
            devs.len(),
            Rect {
                height: visible,
                ..area
            },
        );
        let offset = self.nav.offset;
        for (row, i) in (offset..devs.len()).take(usize::from(visible)).enumerate() {
            let y = area.y + row as u16 * ITEM_H;
            let r = Rect {
                y,
                height: (ITEM_H - 1).min(area.bottom().saturating_sub(y)),
                ..area
            };
            self.draw_item(f, r, &devs[i], i == sel, ctx);
        }
        if offset > 0 {
            let r = Rect { height: 1, ..area };
            f.render_widget(Paragraph::new(Span::styled("▲", ctx.theme.ghost())).right_aligned(), r);
        }
        if offset + usize::from(visible) < devs.len() {
            let r = Rect {
                y: area.bottom().saturating_sub(1),
                height: 1,
                ..area
            };
            f.render_widget(Paragraph::new(Span::styled("▼", ctx.theme.ghost())).right_aligned(), r);
        }
    }

    fn draw_item(&mut self, f: &mut Frame, area: Rect, d: &Device, selected: bool, ctx: &mut Ctx) {
        let t = ctx.theme;
        let gw = (area.width / 3).clamp(6, 12);
        let [mark, graph, _, text] = Layout::horizontal([
            Constraint::Length(1),
            Constraint::Length(gw),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .areas(area);
        if selected {
            let bar = vec![Line::from(Span::styled("▌", t.accent())); usize::from(area.height)];
            f.render_widget(Paragraph::new(bar), mark);
        }
        let (series, range) = mini_series(d);
        let range = if d.kind == Kind::Memory {
            memory_range(ctx, graph.width)
        } else {
            range
        };
        widget(format!("performance.mini.{}", d.key()), "", &series, range).render(
            f,
            graph,
            ctx.history,
            &ctx.view,
            ctx.slots,
            t,
        );
        let title_style = match (selected, self.focus) {
            (true, Pane::List) => t.selection(),
            (true, Pane::Detail) => t.highlight(),
            _ => t.value(),
        };
        let mut title = vec![Span::styled(d.title.clone(), title_style)];
        if !d.tag.is_empty() && d.tag != d.title {
            title.push(Span::styled(format!(" {}", d.tag), t.label()));
        }
        let (a, b) = item_lines(d, ctx.frame, ctx.settings, ctx.gauges);
        let lines = vec![
            Line::from(title),
            Line::from(Span::styled(a, t.value())),
            Line::from(Span::styled(b, t.label())),
        ];
        f.render_widget(Paragraph::new(lines), text);
    }

    fn draw_strip(&mut self, f: &mut Frame, area: Rect, devs: &[Device], sel: usize, ctx: &mut Ctx) {
        let t = ctx.theme;
        self.strip_area = area;
        let tabs: Vec<String> = devs
            .iter()
            .map(|d| {
                let v = compact(d, ctx.frame, ctx.settings, ctx.gauges);
                format!(" {} {v} ", d.title.to_uppercase())
            })
            .collect();
        let widths: Vec<u16> = tabs.iter().map(|s| s.chars().count() as u16).collect();
        // first tab such that the selected one fits
        let mut first = 0;
        while first < sel && widths[first..=sel].iter().map(|w| w + 1).sum::<u16>() + 1 > area.width {
            first += 1;
        }
        let mut spans = Vec::new();
        let mut x = area.x;
        if first > 0 {
            spans.push(Span::styled("‹", t.accent()));
            x += 1;
        }
        for i in first..devs.len() {
            if x + widths[i] > area.right() {
                spans.push(Span::styled("›", t.accent()));
                break;
            }
            let style = match (i == sel, self.focus) {
                (true, Pane::List) => t.selection(),
                (true, Pane::Detail) => t.highlight(),
                _ => t.label(),
            };
            spans.push(Span::styled(tabs[i].clone(), style));
            self.strip.push((x, x + widths[i], i));
            x += widths[i];
            if i + 1 < devs.len() {
                spans.push(Span::styled("│", t.border()));
                x += 1;
            }
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn hints<'a>(&self, d: &Device, ctx: &Ctx) -> Line<'a> {
        let t = ctx.theme;
        let on_off = |b: bool| if b { "on" } else { "off" };
        let mut spans = Vec::new();
        match d.kind {
            Kind::Cpu => {
                let hybrid = devices::hybrid(ctx.frame);
                let mode = self.effective_mode(hybrid);
                spans.extend(hint(t, "g", mode.label().to_string()));
                spans.extend(hint(t, "K", format!("Kernel times {}", on_off(self.kernel))));
            }
            Kind::Disk => spans.extend(hint(
                t,
                "c",
                format!("Combined {}", on_off(ctx.settings.combined_disks)),
            )),
            Kind::Network => spans.extend(hint(
                t,
                "c",
                format!("Combined {}", on_off(ctx.settings.combined_network)),
            )),
            Kind::Memory => {}
        }
        spans.pop();
        Line::from(spans)
    }

    fn effective_mode(&self, hybrid: bool) -> GraphMode {
        if self.mode == GraphMode::Classes && !hybrid {
            GraphMode::Overall
        } else {
            self.mode
        }
    }

    fn draw_device(&mut self, f: &mut Frame, area: Rect, d: &Device, ctx: &mut Ctx) {
        let t = ctx.theme;
        let [head, body] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
        let mut left = vec![Span::styled(format!(" {}", d.title.to_uppercase()), t.highlight())];
        if !d.tag.is_empty() && d.tag != d.title {
            left.push(Span::styled(format!(" {}", d.tag), t.label()));
        }
        if !d.subtitle.is_empty() {
            left.push(Span::styled(format!("  {}", d.subtitle), t.value()));
        }
        let left = Line::from(left);
        let hints = self.hints(d, ctx);
        if left.width() + hints.width() + 2 <= usize::from(head.width) {
            f.render_widget(Paragraph::new(hints).right_aligned(), head);
        }
        f.render_widget(Paragraph::new(left), head);

        let fields = ctx
            .frame
            .map(|fr| detail::fields(d, fr, ctx.settings, ctx.gauges))
            .unwrap_or_default();
        let colw = fields
            .iter()
            .map(|(l, v)| l.chars().count() + v.chars().count() + 3)
            .max()
            .unwrap_or(24)
            .clamp(24, 48) as u16;
        let cols = (body.width.saturating_sub(2) / colw).clamp(1, 4);
        let rows = fields.len().div_ceil(usize::from(cols)).max(1) as u16;
        let extra_h = if d.kind == Kind::Memory && body.height >= 10 {
            2
        } else {
            0
        };
        let max_det = (body.height.saturating_sub(extra_h) / 2).max(3);
        let det_h = (rows + 2).min(max_det);
        let [graphs, extra, det] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(extra_h),
            Constraint::Length(det_h),
        ])
        .areas(body);
        match d.kind {
            Kind::Cpu => self.draw_cpu(f, graphs, ctx),
            Kind::Memory => {
                draw_memory(f, graphs, ctx);
                draw_composition(f, extra, ctx);
            }
            Kind::Disk => draw_disk(f, graphs, d, ctx),
            Kind::Network => draw_net(f, graphs, d, ctx),
        }
        self.draw_fields(f, det, &fields, cols, ctx.theme);
    }

    fn draw_fields(&mut self, f: &mut Frame, area: Rect, fields: &[detail::Field], cols: u16, t: &Theme) {
        let mut block = t.block("Details");
        if self.focus == Pane::Detail {
            block = block.border_style(t.accent());
        }
        let inner = block.inner(area);
        let cols = usize::from(cols);
        let rows = fields.len().div_ceil(cols);
        let visible = usize::from(inner.height);
        self.detail_max = rows.saturating_sub(visible);
        self.detail_scroll = self.detail_scroll.min(self.detail_max);
        if self.detail_scroll + visible < rows {
            block = block.title_bottom(Line::from(Span::styled(" ▼ more ", t.label())).right_aligned());
        }
        f.render_widget(block, area);
        if fields.is_empty() {
            f.render_widget(
                Paragraph::new(Span::styled("Waiting for first sample", t.label())),
                inner,
            );
            return;
        }
        let colw = inner.width / cols as u16;
        let label_w = fields.iter().map(|(l, _)| l.chars().count()).max().unwrap_or(0) + 2;
        for (r, row) in fields.chunks(cols).skip(self.detail_scroll).take(visible).enumerate() {
            for (c, (label, value)) in row.iter().enumerate() {
                let x = inner.x + c as u16 * colw;
                let w = if c + 1 == cols {
                    inner.right().saturating_sub(x)
                } else {
                    colw.saturating_sub(1)
                };
                let line = Line::from(vec![
                    Span::styled(format!("{label:<label_w$}"), t.label()),
                    Span::styled(value.clone(), t.value()),
                ]);
                let cell = Rect::new(x, inner.y + r as u16, w, 1);
                f.render_widget(Paragraph::new(line), cell);
            }
        }
    }

    fn draw_cpu(&mut self, f: &mut Frame, area: Rect, ctx: &mut Ctx) {
        let t = ctx.theme;
        let hybrid = devices::hybrid(ctx.frame);
        let n = ctx.frame.map_or(0, |fr| fr.derived.cpu.per_cpu.len());
        let mode = match self.effective_mode(hybrid) {
            GraphMode::Logical if n == 0 => GraphMode::Overall,
            m => m,
        };
        let block = panel(t, "% Utilization", &value_text(cpu_pct(ctx.frame)));
        let inner = block.inner(area);
        f.render_widget(block, area);
        let view = self.view(ctx);
        match mode {
            GraphMode::Overall => {
                let mut series = vec![(ids::CPU_TOTAL_UTILISATION.to_string(), "Utilization".into())];
                if self.kernel {
                    series.push((ids::CPU_TOTAL_KERNEL.to_string(), "Kernel".into()));
                }
                widget("performance.cpu".into(), "", &series, RangeKind::Percent).render(
                    f,
                    inner,
                    ctx.history,
                    &view,
                    ctx.slots,
                    t,
                );
            }
            GraphMode::Logical => {
                let all: Vec<usize> = (0..n).collect();
                self.cpu_grid(f, inner, &all, &view, ctx);
            }
            GraphMode::Classes => {
                let Some(fr) = ctx.frame else {
                    return;
                };
                let of = |k: CoreClass| -> Vec<usize> {
                    let c = &fr.derived.cpu.classes;
                    (0..n).filter(|&i| c.get(i) == Some(&k)).collect()
                };
                let groups = [
                    ("Performance cores", of(CoreClass::Performance)),
                    ("Efficiency cores", of(CoreClass::Efficiency)),
                ];
                let weights = groups.iter().map(|(_, g)| Constraint::Fill(g.len().max(1) as u16));
                let halves = if inner.width >= 60 {
                    Layout::horizontal(weights).split(inner)
                } else {
                    Layout::vertical(weights).split(inner)
                };
                for ((title, cpus), r) in groups.iter().zip(halves.iter()) {
                    let vals: Vec<f64> = cpus
                        .iter()
                        .filter_map(|&i| fr.derived.cpu.per_cpu[i].utilisation.shown())
                        .collect();
                    let avg = (!vals.is_empty()).then(|| vals.iter().sum::<f64>() / vals.len() as f64);
                    let b = panel(t, &format!("{title} · {}", cpus.len()), &value_text(avg));
                    let gi = b.inner(*r);
                    f.render_widget(b, *r);
                    self.cpu_grid(f, gi, cpus, &view, ctx);
                }
            }
        }
    }

    fn cpu_grid(&self, f: &mut Frame, area: Rect, cpus: &[usize], view: &GraphView, ctx: &mut Ctx) {
        if area.width == 0 || area.height == 0 || cpus.is_empty() {
            return;
        }
        let cap = usize::from(area.width / 3) * usize::from(area.height);
        let cpus = &cpus[..cpus.len().min(cap.max(1))];
        let (cols, rows) = grid_dims(cpus.len(), area.width, area.height);
        let cw = area.width / cols;
        let ch = (area.height / rows).max(1);
        for (k, &i) in cpus.iter().enumerate() {
            let (c, r) = (k as u16 % cols, k as u16 / cols);
            let x = area.x + c * cw;
            let y = area.y + r * ch;
            if y >= area.bottom() {
                break;
            }
            let w = if c + 1 == cols {
                area.right().saturating_sub(x)
            } else {
                cw.saturating_sub(1)
            };
            let h = if r + 1 == rows {
                area.bottom().saturating_sub(y)
            } else {
                ch
            };
            let mut series = vec![(ids::cpu_utilisation(i), "Utilization".into())];
            if self.kernel {
                series.push((ids::cpu_kernel(i), "Kernel".into()));
            }
            let label = i.to_string();
            widget(format!("performance.cpu.{i}"), &label, &series, RangeKind::Percent).render(
                f,
                Rect::new(x, y, w, h),
                ctx.history,
                view,
                ctx.slots,
                ctx.theme,
            );
        }
    }
}

fn draw_memory(f: &mut Frame, area: Rect, ctx: &mut Ctx) {
    let t = ctx.theme;
    let m = ctx.frame.map(|fr| &fr.derived.memory);
    let value = match m {
        Some(m) => {
            let used = or_missing(show(&m.used, |b| format::bytes(*b as f64)));
            match m.total.shown() {
                Some(total) => format!("{used} / {}", format::bytes(total as f64)),
                None => used,
            }
        }
        None => format::MISSING.to_string(),
    };
    let block = panel(t, "Memory usage", &value);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let range = memory_range(ctx, inner.width);
    let series = vec![(ids::MEM_USED_PCT.to_string(), "In use %".into())];
    widget("performance.memory".into(), "", &series, range).render(f, inner, ctx.history, &ctx.view, ctx.slots, t);
}

/// Cells per part, largest remainder; sums to `cells`.
fn split_cells(parts: &[u64], cells: u16) -> Vec<u16> {
    let total: u64 = parts.iter().sum();
    if total == 0 {
        return vec![0; parts.len()];
    }
    let exact: Vec<f64> = parts
        .iter()
        .map(|&p| p as f64 * f64::from(cells) / total as f64)
        .collect();
    let mut out: Vec<u16> = exact.iter().map(|e| e.floor() as u16).collect();
    let mut left = cells.saturating_sub(out.iter().sum());
    let mut order: Vec<usize> = (0..parts.len()).collect();
    order.sort_by(|&a, &b| (exact[b] - exact[b].floor()).total_cmp(&(exact[a] - exact[a].floor())));
    for i in order {
        if left == 0 {
            break;
        }
        out[i] += 1;
        left -= 1;
    }
    out
}

/// used / wired / compressed / cached / free along the theme ramp.
fn draw_composition(f: &mut Frame, area: Rect, ctx: &Ctx) {
    let t = ctx.theme;
    let Some(m) = ctx.frame.map(|fr| &fr.derived.memory) else {
        return;
    };
    let Some(total) = m.total.shown().filter(|&v| v > 0) else {
        return;
    };
    if area.height == 0 || area.width < 4 {
        return;
    }
    let wired = m.wired.shown().unwrap_or(0);
    let compressed = m.compressed.shown().unwrap_or(0);
    let used = m.used.shown().unwrap_or(0);
    let in_use = used.saturating_sub(wired.saturating_add(compressed));
    let not_used = total.saturating_sub(used);
    let cached = m.cached.shown().unwrap_or(0).min(not_used);
    let parts = [
        ("In use", in_use, true),
        ("Wired", wired, m.wired.state != loadout_core::State::NotSupported),
        (
            "Compressed",
            compressed,
            m.compressed.state != loadout_core::State::NotSupported,
        ),
        ("Cached", cached, m.cached.state != loadout_core::State::NotSupported),
        ("Free", not_used - cached, true),
    ];
    let bar_w = area.width.saturating_sub(2);
    let cells = split_cells(&parts.map(|p| p.1), bar_w);
    let colour = |i: usize| -> Style {
        if i + 1 == parts.len() {
            t.ghost()
        } else {
            Style::new().fg(t.ramp(parts.len() - 2 - i, parts.len() - 1))
        }
    };
    let mut bar = vec![Span::styled("▕", t.border())];
    for (i, n) in cells.iter().enumerate() {
        let glyph = if i + 1 == parts.len() { "░" } else { "█" };
        bar.push(Span::styled(glyph.repeat(usize::from(*n)), colour(i)));
    }
    bar.push(Span::styled("▏", t.border()));
    let mut legend = vec![Span::raw(" ")];
    for (i, (label, bytes, shown)) in parts.iter().enumerate() {
        if !shown {
            continue;
        }
        legend.push(Span::styled("■ ", colour(i)));
        legend.push(Span::styled(format!("{label} "), t.label()));
        legend.push(Span::styled(format!("{}  ", format::bytes(*bytes as f64)), t.value()));
    }
    f.render_widget(Paragraph::new(vec![Line::from(bar), Line::from(legend)]), area);
}

fn draw_disk(f: &mut Frame, area: Rect, d: &Device, ctx: &mut Ctx) {
    let t = ctx.theme;
    let Some(fr) = ctx.frame else {
        return;
    };
    let dv = &fr.derived;
    let (active_series, active, read, write): (SeriesList, String, _, _) = if d.combined() {
        let series = dv
            .disks
            .iter()
            .enumerate()
            .map(|(i, x)| (ids::disk_active(&x.id), format!("Disk {i}")))
            .collect();
        let active = detail::max_active(fr).map_or_else(|| format::MISSING.to_string(), format::percent);
        (series, active, &dv.disk_total.read_rate, &dv.disk_total.write_rate)
    } else {
        let Some(x) = dv.disks.iter().find(|x| x.id == d.id) else {
            return;
        };
        (
            vec![(ids::disk_active(&x.id), "Active".into())],
            pct_text(&x.active),
            &x.read_rate,
            &x.write_rate,
        )
    };
    let rw_series: SeriesList = if d.combined() {
        vec![
            (ids::DISK_TOTAL_READ_RATE.into(), "Read".into()),
            (ids::DISK_TOTAL_WRITE_RATE.into(), "Write".into()),
        ]
    } else {
        vec![
            (ids::disk_read_rate(&d.id), "Read".into()),
            (ids::disk_write_rate(&d.id), "Write".into()),
        ]
    };
    let g = &mut *ctx.gauges;
    let rw = format!(
        "R {} · W {}",
        rate_text(g, &gauge_key(d, "panel", "read"), read, None),
        rate_text(g, &gauge_key(d, "panel", "write"), write, None)
    );
    let halves = if area.height < 8 && area.width >= 60 {
        Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).split(area)
    } else {
        Layout::vertical([Constraint::Fill(1), Constraint::Fill(1)]).split(area)
    };
    let key = d.key();
    let a = panel(t, "Active time", &active);
    let ai = a.inner(halves[0]);
    f.render_widget(a, halves[0]);
    widget(
        format!("performance.{key}.active"),
        "",
        &active_series,
        RangeKind::Percent,
    )
    .render(f, ai, ctx.history, &ctx.view, ctx.slots, t);
    let b = panel(t, "Transfer rate", &rw);
    let bi = b.inner(halves[1]);
    f.render_widget(b, halves[1]);
    widget(format!("performance.{key}.rw"), "", &rw_series, RangeKind::Throughput).render(
        f,
        bi,
        ctx.history,
        &ctx.view,
        ctx.slots,
        t,
    );
}

fn draw_net(f: &mut Frame, area: Rect, d: &Device, ctx: &mut Ctx) {
    let t = ctx.theme;
    let bits = Some(detail::bits(ctx.settings));
    let value = ctx.frame.and_then(|fr| {
        let dv = &fr.derived;
        let (tx, rx) = if d.combined() {
            (&dv.net_total.tx_rate, &dv.net_total.rx_rate)
        } else {
            let n = dv.nets.iter().find(|n| n.name == d.id)?;
            (&n.tx_rate, &n.rx_rate)
        };
        let g = &mut *ctx.gauges;
        Some(format!(
            "S {} · R {}",
            rate_text(g, &gauge_key(d, "panel", "send"), tx, bits),
            rate_text(g, &gauge_key(d, "panel", "receive"), rx, bits)
        ))
    });
    let block = panel(t, "Throughput", &or_missing(value));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let (series, range) = mini_series(d);
    widget(format!("performance.{}", d.key()), "", &series, range).render(
        f,
        inner,
        ctx.history,
        &ctx.view,
        ctx.slots,
        t,
    );
}
