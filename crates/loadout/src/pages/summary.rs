//! Summary page: one-screen health overview.

use std::collections::HashMap;

use loadout_core::Frame as EngineFrame;
use loadout_core::history::ids;
use loadout_core::processes::{ProcKey, RankGlow, TOP_N};
use loadout_kitty::{KeyCode, MouseButton, MouseKind};
use loadout_render::format;
use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::frontend::Overlay;
use crate::gfx::{GraphView, GraphWidget, MeterWidget, RangeKind};
use crate::keymap::{Action, Binding, Chord, Context};
use crate::odometer::Profile;
use crate::page::{Ctx, EventCtx, ListNav, Page, PageEvent, Target};
use crate::pages::{cpu_pct, mem_pct, value_text};
use crate::settings::ThroughputUnit;
use crate::theme::{Theme, color};

const SLUG: &str = "summary";
const NEXT_PANEL: &str = "summary.next_panel";
const READOUT_KEY: &str = "summary.cpu.readout";
/// inner width from which disk and network tiles move into the top band
const WIDE: u16 = 150;

/// What has keyboard focus on the page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus {
    #[default]
    TopCpu,
    TopMem,
    Cpu,
    Memory,
    Disk,
    Network,
}

const RING: [Focus; 6] = [
    Focus::TopCpu,
    Focus::TopMem,
    Focus::Cpu,
    Focus::Memory,
    Focus::Disk,
    Focus::Network,
];

impl Focus {
    /// Performance device id the card opens
    pub fn device(self) -> &'static str {
        match self {
            Focus::TopCpu | Focus::Cpu => "cpu",
            Focus::TopMem | Focus::Memory => "memory",
            Focus::Disk => "disk",
            Focus::Network => "network",
        }
    }

    fn is_list(self) -> bool {
        matches!(self, Focus::TopCpu | Focus::TopMem)
    }
}

/// Sized readout overlaid after the draw over cells left to the terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SizedReadout {
    col: u16,
    row: u16,
    scale: u8,
    text: String,
    /// from [`Theme::bold_on_base`]
    style: Style,
}

#[derive(Debug, Default)]
pub struct Summary {
    focus: Focus,
    cpu_nav: ListNav,
    mem_nav: ListNav,
    cpu_keys: Vec<ProcKey>,
    mem_keys: Vec<ProcKey>,
    /// card areas of the last draw, for clicks and the focus ring
    cards: Vec<(Focus, Rect)>,
    cpu_glow: RankGlow,
    mem_glow: RankGlow,
    glow_generation: Option<u64>,
    /// a rank glow is still fading after the last draw
    animating: bool,
    readout: Option<SizedReadout>,
    /// widest readout so far, so a shrinking value overwrites the old digits
    readout_chars: usize,
}

impl Summary {
    pub fn focus(&self) -> Focus {
        self.focus
    }

    fn visible(&self, f: Focus) -> bool {
        f.is_list() || self.cards.iter().any(|(c, _)| *c == f)
    }

    fn cycle(&mut self, delta: isize) {
        let ring: Vec<Focus> = RING.iter().copied().filter(|f| self.visible(*f)).collect();
        let i = ring.iter().position(|f| *f == self.focus).unwrap_or(0) as isize;
        let n = ring.len() as isize;
        self.focus = ring[(i + delta).rem_euclid(n) as usize];
    }

    fn list(&mut self, f: Focus) -> Option<(&mut ListNav, &[ProcKey])> {
        match f {
            Focus::TopCpu => Some((&mut self.cpu_nav, &self.cpu_keys)),
            Focus::TopMem => Some((&mut self.mem_nav, &self.mem_keys)),
            _ => None,
        }
    }

    fn move_selection(&mut self, delta: isize) -> bool {
        match self.list(self.focus) {
            Some((nav, keys)) => {
                let len = keys.len();
                nav.move_by(delta, len);
                true
            }
            None => false,
        }
    }

    fn open_process(&mut self, ctx: &mut EventCtx) -> bool {
        let Some((nav, keys)) = self.list(self.focus) else {
            return false;
        };
        match keys.get(nav.selected) {
            Some(key) => {
                ctx.navigate("processes", Some(Target::Process(*key)));
                true
            }
            None => false,
        }
    }

    fn open_device(&self, ctx: &mut EventCtx) -> bool {
        ctx.navigate("performance", Some(Target::Device(self.focus.device().into())));
        true
    }

    fn on_mouse(&mut self, m: &loadout_kitty::MouseEvent, ctx: &mut EventCtx) -> bool {
        if m.kind == MouseKind::Down && m.button == MouseButton::Left {
            for f in [Focus::TopCpu, Focus::TopMem] {
                if let Some((nav, keys)) = self.list(f)
                    && let Some(i) = nav.row_at(m.col, m.row, keys.len())
                {
                    nav.selected = i;
                    self.focus = f;
                    return self.open_process(ctx);
                }
            }
            let hit = self
                .cards
                .iter()
                .find(|(_, r)| r.contains((m.col, m.row).into()))
                .map(|(f, _)| *f);
            if let Some(f) = hit {
                self.focus = f;
                return self.open_device(ctx);
            }
            return false;
        }
        let len = self.cpu_keys.len();
        let a = self.cpu_nav.on_mouse(m, len);
        let len = self.mem_keys.len();
        a | self.mem_nav.on_mouse(m, len)
    }

    /// Feeds both rank glow trackers once per sample.
    fn update_glow(&mut self, frame: Option<&EngineFrame>) {
        let Some(fr) = frame else {
            return;
        };
        if self.glow_generation == Some(fr.snapshot.generation) {
            return;
        }
        self.glow_generation = Some(fr.snapshot.generation);
        let now = fr.snapshot.timestamp_ns;
        let cpu: Vec<ProcKey> = fr.derived.top_cpu.iter().map(|(k, _)| *k).collect();
        let mem: Vec<ProcKey> = fr.derived.top_mem.iter().map(|(k, _)| *k).collect();
        self.cpu_glow.update(&cpu, now);
        self.mem_glow.update(&mem, now);
    }

    fn card<'a>(&self, t: &Theme, title: &str, f: Focus) -> Block<'a> {
        let b = t.block(title);
        if self.focus == f {
            b.border_style(t.highlight())
        } else {
            b
        }
    }

    /// `head`: rows above the graph shared with the memory card ([`shared_head`]), 0 for the card's own.
    fn draw_cpu(&mut self, f: &mut Frame, r: Rect, head: u16, ctx: &mut Ctx) {
        let t = ctx.theme;
        let pct = cpu_pct(ctx.frame);
        let block = self
            .card(t, "CPU", Focus::Cpu)
            .title_top(Line::from(Span::styled(format!(" {} ", value_text(pct)), t.value())).right_aligned());
        let inner = block.inner(r);
        f.render_widget(block, r);
        self.cards.push((Focus::Cpu, r));
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let rh = readout_rows(inner.height);
        // big readout, integer percent, counting.
        let shown = ctx.gauges.follow(READOUT_KEY, pct, &Profile::READOUT);
        let text = shown.map_or_else(|| format::MISSING.to_string(), |v| format::percent_int(v.max(0.0)));
        self.readout_chars = self.readout_chars.max(text.chars().count()).max(4);
        let text = format!("{text:>w$}", w = self.readout_chars);
        let n = text.chars().count() as u16;
        let mut used = 0;
        if rh > 0 {
            let sized = ctx.caps.text_sizing && ctx.focused && n * rh + 2 <= inner.width;
            let rw = if sized { n * rh } else { block_width(&text) };
            if rw < inner.width {
                let area = Rect {
                    x: inner.x + 1,
                    width: rw,
                    height: rh,
                    ..inner
                };
                if sized {
                    leave_to_terminal(f, area);
                    self.readout = Some(SizedReadout {
                        col: area.x,
                        row: area.y,
                        scale: rh as u8,
                        text,
                        style: t.bold_on_base(t.palette.title_top),
                    });
                } else {
                    let lit = t.highlight().fg.unwrap_or(Color::Reset);
                    let ghost = t.ghost().fg.unwrap_or(Color::Reset);
                    let bg = t.panel().bg.unwrap_or(Color::Reset);
                    f.render_widget(Paragraph::new(block_lines(&text, rh < 5, lit, ghost, bg)), area);
                }
                used = rw + 2;
            }
        }
        let used = used.min(inner.width);
        let side = Rect {
            x: inner.x + used,
            width: inner.width - used,
            height: rh.max(1).max(head).min(inner.height),
            ..inner
        };
        self.draw_cpu_meters(f, side, ctx);
        let graph_y = inner.y + side.height;
        let graph_h = inner.bottom().saturating_sub(graph_y);
        if graph_h >= 2 {
            // utilisation the line, kernel time the secondary series filled below its own line
            let view = GraphView {
                filled_secondary: true,
                ..ctx.view
            };
            // unlabelled: the card is titled CPU, and the row goes to the graph
            GraphWidget::new("summary.cpu.graph", "")
                .series(ids::CPU_TOTAL_UTILISATION, "Utilization")
                .series(ids::CPU_TOTAL_KERNEL, "Kernel")
                .render(
                    f,
                    Rect {
                        y: graph_y,
                        height: graph_h,
                        ..inner
                    },
                    ctx.history,
                    &view,
                    ctx.slots,
                    t,
                );
        }
    }

    fn draw_cpu_meters(&self, f: &mut Frame, area: Rect, ctx: &mut Ctx) {
        if area.width < 16 || area.height == 0 {
            return;
        }
        let t = ctx.theme;
        let total = ctx.frame.map(|fr| &fr.derived.cpu.total);
        let mut meters: Vec<(&str, &str, Option<f64>)> = vec![
            ("summary.cpu.meter", "CPU", cpu_pct(ctx.frame)),
            ("summary.cpu.user", "USR", total.and_then(|c| c.user.shown())),
            ("summary.cpu.kernel", "SYS", total.and_then(|c| c.kernel.shown())),
        ];
        if let Some(clk) = ctx.frame.and_then(clock_pct) {
            meters.push(("summary.cpu.clock", "CLK", Some(clk)));
        }
        let mut y = area.y;
        for (key, label, v) in meters {
            if y >= area.bottom() {
                return;
            }
            MeterWidget::new(key, v, label).render(f, Rect { y, height: 1, ..area }, ctx);
            y += 1;
        }
        if y < area.bottom() {
            let count = |v: Option<u64>| v.map_or_else(|| format::MISSING.to_string(), |n| n.to_string());
            let d = ctx.frame.map(|fr| &fr.derived);
            let line = Line::from(vec![
                Span::styled("PROC ", t.label()),
                Span::styled(count(d.and_then(|d| d.process_count.shown())), t.value()),
                Span::styled("  THR ", t.label()),
                Span::styled(count(d.and_then(|d| d.thread_count.shown())), t.value()),
            ]);
            f.render_widget(Paragraph::new(line), Rect { y, height: 1, ..area });
        }
    }

    /// `head`: as [`Summary::draw_cpu`]'s.
    fn draw_memory(&mut self, f: &mut Frame, r: Rect, facts: Vec<(&str, String)>, head: u16, ctx: &mut Ctx) {
        let t = ctx.theme;
        let block = self.card(t, "Memory", Focus::Memory);
        let inner = block.inner(r);
        f.render_widget(block, r);
        self.cards.push((Focus::Memory, r));
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let info_rows = facts.len() as u16 + 1;
        // the graph under the figures, the card's full width: a graph reads by its width; beside them only
        // when the card is too short for both
        let (info, graph) = if inner.height >= info_rows + 3 {
            let info_rows = info_rows.max(head);
            (
                Rect {
                    height: info_rows,
                    ..inner
                },
                Rect {
                    y: inner.y + info_rows,
                    height: inner.height.saturating_sub(info_rows),
                    ..inner
                },
            )
        } else if inner.width >= 50 {
            let w = 28;
            (
                Rect { width: w, ..inner },
                Rect {
                    x: inner.x + w + 1,
                    width: inner.width.saturating_sub(w + 1),
                    ..inner
                },
            )
        } else {
            (inner, Rect::default())
        };
        MeterWidget::new("summary.mem.meter", mem_pct(ctx.frame), "MEM").render(f, Rect { height: 1, ..info }, ctx);
        let lines: Vec<Line> = facts.into_iter().map(|(k, v)| kv_line(k, v, info.width, t)).collect();
        if info.height > 1 {
            f.render_widget(
                Paragraph::new(lines),
                Rect {
                    y: info.y + 1,
                    height: info.height.saturating_sub(1),
                    ..info
                },
            );
        }
        if graph.height >= 2 && graph.width > 0 {
            // unlabelled: the card is titled Memory, and the row goes to the graph
            GraphWidget::new("summary.mem.graph", "")
                .series(ids::MEM_USED_PCT, "In use")
                .render(f, graph, ctx.history, &ctx.view, ctx.slots, t);
        }
    }

    /// Disk or network tile: meter relative to the recent peak, rates, history when tall.
    fn draw_tile(&mut self, f: &mut Frame, r: Rect, which: Focus, ctx: &mut Ctx) {
        let t = ctx.theme;
        let bits = ctx.settings.network_throughput_unit == ThroughputUnit::Bits;
        let (title, a, b, scale, labels, series, key) = match which {
            Focus::Disk => {
                let d = ctx.frame.map(|fr| &fr.derived.disk_total);
                (
                    "Disk",
                    d.and_then(|d| d.read_rate.shown()),
                    d.and_then(|d| d.write_rate.shown()),
                    d.map_or(0.0, |d| d.scale),
                    ["R ", "  W "],
                    [ids::DISK_TOTAL_READ_RATE, ids::DISK_TOTAL_WRITE_RATE],
                    "summary.disk",
                )
            }
            _ => {
                let n = ctx.frame.map(|fr| &fr.derived.net_total);
                (
                    "Network",
                    n.and_then(|n| n.rx_rate.shown()),
                    n.and_then(|n| n.tx_rate.shown()),
                    n.map_or(0.0, |n| n.scale),
                    ["↓ ", "  ↑ "],
                    [ids::NET_TOTAL_RX_RATE, ids::NET_TOTAL_TX_RATE],
                    "summary.net",
                )
            }
        };
        let block = self.card(t, title, which);
        let inner = block.inner(r);
        f.render_widget(block, r);
        self.cards.push((which, r));
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let pct = peak_pct(a, b, scale);
        let label = if which == Focus::Disk { "I/O" } else { "NET" };
        MeterWidget::new(format!("{key}.meter"), pct, label).render(f, Rect { height: 1, ..inner }, ctx);
        if inner.height < 2 {
            return;
        }
        let bits = (which != Focus::Disk).then_some(bits);
        let mut rate =
            |side: &str, v: Option<f64>| ctx.gauges.rate(&format!("{key}.{side}"), v, |v| format::rate(v, bits));
        let (ra, rb) = (rate("a", a), rate("b", b));
        let line = Line::from(vec![
            Span::styled(labels[0], t.label()),
            Span::styled(ra, t.value()),
            Span::styled(labels[1], t.label()),
            Span::styled(rb, t.value()),
        ]);
        f.render_widget(
            Paragraph::new(line),
            Rect {
                y: inner.y + 1,
                height: 1,
                ..inner
            },
        );
        if inner.height >= 5 {
            let (la, lb) = if which == Focus::Disk {
                ("Read", "Write")
            } else {
                ("Receive", "Send")
            };
            GraphWidget::new(format!("{key}.graph"), "")
                .series(series[0], la)
                .series(series[1], lb)
                .range(RangeKind::Throughput)
                .render(
                    f,
                    Rect {
                        y: inner.y + 2,
                        height: inner.height.saturating_sub(2),
                        ..inner
                    },
                    ctx.history,
                    &ctx.view,
                    ctx.slots,
                    t,
                );
        }
    }

    /// Top CPU or top memory list.
    fn draw_list(&mut self, f: &mut Frame, r: Rect, which: Focus, names: &HashMap<ProcKey, &str>, ctx: &mut Ctx) {
        let t = ctx.theme;
        let title = if which == Focus::TopCpu {
            "Top CPU"
        } else {
            "Top Memory"
        };
        let block = self.card(t, title, which);
        let inner = block.inner(r);
        f.render_widget(block, r);
        let items: Vec<(ProcKey, f64)> = ctx
            .frame
            .map(|fr| match which {
                Focus::TopCpu => fr.derived.top_cpu.clone(),
                _ => fr.derived.top_mem.clone(),
            })
            .unwrap_or_default();
        let keys: Vec<ProcKey> = items.iter().take(TOP_N).map(|(k, _)| *k).collect();
        let selected_here = self.focus == which && ctx.focused;
        let glow = ctx.settings.highlight_process_updates;
        let now = ctx.now_ns;
        let (nav, tracker) = match which {
            Focus::TopCpu => (&mut self.cpu_nav, &self.cpu_glow),
            _ => (&mut self.mem_nav, &self.mem_glow),
        };
        self.animating |= glow && tracker.active(now);
        nav.layout(keys.len(), inner);
        if inner.width == 0 || inner.height == 0 {
            self.store_keys(which, keys);
            return;
        }
        if keys.is_empty() {
            f.render_widget(Paragraph::new(Span::styled(format::MISSING, t.ghost())), inner);
            self.store_keys(which, keys);
            return;
        }
        let w = usize::from(inner.width);
        let lines: Vec<Line> = items
            .iter()
            .take(TOP_N)
            .enumerate()
            .skip(nav.offset)
            .take(usize::from(inner.height))
            .map(|(i, (key, v))| {
                let value = if which == Focus::TopCpu {
                    format::percent(*v)
                } else {
                    format::bytes(*v)
                };
                let name = names.get(key).copied().unwrap_or("?");
                let rank = format!("{:>2} ", i + 1);
                let name_w = w.saturating_sub(rank.len() + value.chars().count() + 1);
                let name: String = name.chars().take(name_w).collect();
                let pad = w.saturating_sub(rank.len() + name.chars().count() + value.chars().count());
                let selected = selected_here && i == nav.selected;
                let base = if selected { t.selection() } else { t.value() };
                let rank_style = base.fg(color(t.palette.caption));
                // a glow tints the name and rank text towards the highlight colour, never
                // the row background
                let a = if glow && !selected {
                    tracker.alpha(key, now)
                } else {
                    0.0
                };
                let tint = |s: Style, from: loadout_render::Rgba| {
                    if a > 0.0 {
                        s.fg(color(from.lerp(t.palette.title_top, a as f32)))
                    } else {
                        s
                    }
                };
                Line::from(vec![
                    Span::styled(rank, tint(rank_style, t.palette.caption)),
                    Span::styled(name, tint(base, t.palette.title_light)),
                    Span::styled(" ".repeat(pad), base),
                    Span::styled(value, base),
                ])
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
        self.store_keys(which, keys);
    }

    fn store_keys(&mut self, which: Focus, keys: Vec<ProcKey>) {
        match which {
            Focus::TopCpu => self.cpu_keys = keys,
            _ => self.mem_keys = keys,
        }
    }
}

impl Page for Summary {
    fn title(&self) -> &'static str {
        "Summary"
    }

    fn slug(&self) -> &'static str {
        SLUG
    }

    fn bindings(&self) -> Vec<Binding> {
        // page binding wins over the global Tab → next page
        vec![Binding::new(
            &[Chord::key(KeyCode::Tab)],
            Action::Page(NEXT_PANEL),
            "Next Summary panel",
            Context::Page(SLUG),
        )]
    }

    fn on_event(&mut self, event: &PageEvent, ctx: &mut EventCtx) -> bool {
        match event {
            PageEvent::Action(NEXT_PANEL) => {
                self.cycle(1);
                true
            }
            PageEvent::Action(_) => false,
            PageEvent::Key(k) => match k.code {
                KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
                KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
                KeyCode::Home => self.move_selection(isize::MIN / 2),
                KeyCode::End => self.move_selection(isize::MAX / 2),
                KeyCode::Left => {
                    self.cycle(-1);
                    true
                }
                KeyCode::Right | KeyCode::Tab => {
                    self.cycle(1);
                    true
                }
                KeyCode::Enter if self.focus.is_list() => self.open_process(ctx),
                KeyCode::Enter | KeyCode::Char(' ') => self.open_device(ctx),
                _ => false,
            },
            PageEvent::Mouse(m) => self.on_mouse(m, ctx),
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &mut Ctx) {
        let t = ctx.theme;
        let block = t.page_block(self.title());
        let inner = block.inner(area);
        f.render_widget(block, area);
        self.cards.clear();
        self.readout = None;
        self.animating = false;
        self.update_glow(ctx.frame);
        let a = layout(inner);
        let card_inner = self.card(t, "", Focus::Cpu).inner(a.cpu).height;
        let facts = memory_facts(ctx.frame);
        let head = shared_head(card_inner, a.memory.map(|_| facts.len() as u16 + 1));
        self.draw_cpu(f, a.cpu, head, ctx);
        if let Some(r) = a.memory {
            self.draw_memory(f, r, facts, head, ctx);
        }
        if let Some(r) = a.disk {
            self.draw_tile(f, r, Focus::Disk, ctx);
        }
        if let Some(r) = a.network {
            self.draw_tile(f, r, Focus::Network, ctx);
        }
        let records = ctx.frame.map(|fr| fr.snapshot.process_records()).unwrap_or_default();
        let names: HashMap<ProcKey, &str> = records
            .iter()
            .map(|r| (ProcKey::of(r), r.name.shown_ref().map_or("?", String::as_str)))
            .collect();
        self.draw_list(f, a.top_cpu, Focus::TopCpu, &names, ctx);
        self.draw_list(f, a.top_mem, Focus::TopMem, &names, ctx);
        if !self.visible(self.focus) {
            self.focus = Focus::TopCpu;
        }
    }

    fn reveal(&mut self, target: &Target) -> bool {
        let Target::Device(d) = target else {
            return false;
        };
        match RING.iter().find(|f| !f.is_list() && f.device() == d) {
            Some(f) => {
                self.focus = *f;
                true
            }
            None => false,
        }
    }

    fn animating(&self) -> bool {
        self.animating
    }

    fn overlays(&self) -> Vec<Overlay> {
        self.readout
            .iter()
            .map(|r| Overlay::Text {
                col: r.col,
                row: r.row,
                scale: r.scale,
                text: r.text.clone(),
                style: r.style,
            })
            .collect()
    }
}

/// Panel rectangles for one draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Areas {
    cpu: Rect,
    memory: Option<Rect>,
    disk: Option<Rect>,
    network: Option<Rect>,
    top_cpu: Rect,
    top_mem: Rect,
}

/// Top band (CPU, memory; tiles too when wide), a tile band, then the two top lists.
/// Tiles drop first, then the memory panel, as the body shrinks.
fn layout(inner: Rect) -> Areas {
    let (w, h) = (inner.width, inner.height);
    let wide = w >= WIDE;
    let lists_min = 5;
    let lists_max = TOP_N as u16 + 2;
    let mut tiles_h = if wide { 0 } else { 4 };
    let mut top_h = (h * 2 / 5).clamp(7, 24);
    if h < top_h + tiles_h + lists_min {
        tiles_h = 0;
    }
    top_h = top_h.min(h.saturating_sub(tiles_h + lists_min));
    let lists_h = h.saturating_sub(top_h + tiles_h);
    if lists_h > lists_max {
        top_h += lists_h - lists_max;
    }
    let [top, tiles, lists] = Layout::vertical([
        Constraint::Length(top_h),
        Constraint::Length(tiles_h),
        Constraint::Fill(1),
    ])
    .areas(inner);
    let mut a = Areas::default();
    if wide {
        let [cpu, mem, side] =
            Layout::horizontal([Constraint::Fill(3), Constraint::Fill(2), Constraint::Fill(2)]).areas(top);
        let [disk, net] = Layout::vertical([Constraint::Fill(1), Constraint::Fill(1)]).areas(side);
        (a.cpu, a.memory, a.disk, a.network) = (cpu, Some(mem), Some(disk), Some(net));
    } else if w >= 56 {
        let [cpu, mem] = Layout::horizontal([Constraint::Fill(3), Constraint::Fill(2)]).areas(top);
        (a.cpu, a.memory) = (cpu, Some(mem));
    } else {
        a.cpu = top;
    }
    if tiles_h > 0 {
        let [disk, net] = Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(tiles);
        (a.disk, a.network) = (Some(disk), Some(net));
    }
    [a.top_cpu, a.top_mem] = Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(lists);
    a
}

fn readout_rows(inner_h: u16) -> u16 {
    match inner_h {
        9.. => 5,
        3.. => 3,
        _ => 0,
    }
}

/// Rows above both cards' graphs, so they line up: the taller header; 0 without a memory card or when its
/// figures go beside its graph.
fn shared_head(inner_h: u16, memory_rows: Option<u16>) -> u16 {
    match memory_rows {
        Some(rows) if inner_h >= rows + 3 => rows.max(readout_rows(inner_h)),
        _ => 0,
    }
}

/// The memory card's figures under its meter: label and value.
fn memory_facts(frame: Option<&EngineFrame>) -> Vec<(&'static str, String)> {
    let m = frame.map(|fr| &fr.derived.memory);
    let bytes = |v: Option<u64>| v.map_or_else(|| format::MISSING.to_string(), |b| format::bytes(b as f64));
    let mut facts = vec![
        ("In use", bytes(m.and_then(|m| m.used.shown()))),
        ("Available", bytes(m.and_then(|m| m.available.shown()))),
        ("Total", bytes(m.and_then(|m| m.total.shown()))),
    ];
    if let Some(c) = m.and_then(|m| m.compressed.shown()) {
        facts.push(("Compressed", format::bytes(c as f64)));
    }
    if let Some(total) = m.and_then(|m| m.swap_total.shown()).filter(|t| *t > 0) {
        let used = m.and_then(|m| m.swap_used.shown()).unwrap_or(0);
        facts.push((
            "Swap",
            format!("{} / {}", format::bytes(used as f64), format::bytes(total as f64)),
        ));
    }
    facts
}

/// Max of two rates as % of the meter scale (the recent peak).
fn peak_pct(a: Option<f64>, b: Option<f64>, scale: f64) -> Option<f64> {
    let v = match (a, b) {
        (Some(x), Some(y)) => x.max(y),
        (Some(x), None) | (None, Some(x)) => x,
        (None, None) => return None,
    };
    (scale > 0.0).then(|| (v / scale * 100.0).clamp(0.0, 100.0))
}

/// Current clock between the minimum and maximum clock, %.
fn clock_pct(fr: &EngineFrame) -> Option<f64> {
    let c = fr.snapshot.cpu_clock.shown_ref()?;
    let cur = c.current_hz.shown().filter(|h| *h > 0).or_else(|| {
        let v: Vec<u64> = c
            .per_cpu_hz
            .iter()
            .filter_map(|h| h.shown())
            .filter(|h| *h > 0)
            .collect();
        (!v.is_empty()).then(|| v.iter().sum::<u64>() / v.len() as u64)
    })?;
    let max = c.per_cpu_max_hz.iter().filter_map(|h| h.shown()).max()?;
    let min = c.policy_min_clock_hz.shown().unwrap_or(0);
    (max > min).then(|| (cur.saturating_sub(min) as f64 / (max - min) as f64 * 100.0).clamp(0.0, 100.0))
}

fn kv_line(label: &str, value: String, width: u16, t: &Theme) -> Line<'static> {
    let pad = usize::from(width).saturating_sub(label.chars().count() + value.chars().count());
    Line::from(vec![
        Span::styled(label.to_string(), t.label()),
        Span::raw(" ".repeat(pad.max(1))),
        Span::styled(value, t.value()),
    ])
}

/// Blanks `area` and marks it skipped so OSC 66 text written later stays.
fn leave_to_terminal(f: &mut Frame, area: Rect) {
    let buf = f.buffer_mut();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(c) = buf.cell_mut((x, y)) {
                c.set_symbol(" ").set_diff_option(CellDiffOption::Skip);
            }
        }
    }
}

/// 3×5 block font: one row per byte, bit 2 = left column. Unknown characters are blank.
pub fn glyph(c: char) -> [u8; 5] {
    match c {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b001, 0b001, 0b001],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        '%' => [0b101, 0b001, 0b010, 0b100, 0b101],
        '.' => [0b000, 0b000, 0b000, 0b000, 0b010],
        '-' | '\u{2014}' => [0b000, 0b000, 0b111, 0b000, 0b000],
        _ => [0; 5],
    }
}

/// Columns the block font needs: 3 per glyph, 1 between glyphs.
pub fn block_width(text: &str) -> u16 {
    (text.chars().count() as u16 * 4).saturating_sub(1)
}

/// Pixel grid of `text`: `Some(lit)` inside a glyph, `None` in the gaps between glyphs.
pub fn block_pixels(text: &str) -> Vec<Vec<Option<bool>>> {
    let glyphs: Vec<[u8; 5]> = text.chars().map(glyph).collect();
    (0..5)
        .map(|y| {
            let mut row = Vec::new();
            for (i, g) in glyphs.iter().enumerate() {
                if i > 0 {
                    row.push(None);
                }
                for x in 0..3 {
                    row.push(Some(g[y] & (0b100 >> x) != 0));
                }
            }
            row
        })
        .collect()
}

/// Big digits in VFD style: lit pixels in `lit`, unlit glyph pixels as dim ghosts.
/// `half` packs two pixel rows per cell (3 rows tall) instead of one (5 rows).
pub fn block_lines(text: &str, half: bool, lit: Color, ghost: Color, bg: Color) -> Vec<Line<'static>> {
    let px = block_pixels(text);
    let tone = |p: Option<bool>| p.map(|on| if on { lit } else { ghost });
    if !half {
        return px
            .iter()
            .map(|row| {
                Line::from(
                    row.iter()
                        .map(|p| match tone(*p) {
                            Some(c) => Span::styled("█", Style::new().fg(c)),
                            None => Span::raw(" "),
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
    }
    (0..3)
        .map(|r| {
            let top = &px[r * 2];
            let bottom = px.get(r * 2 + 1);
            Line::from(
                (0..top.len())
                    .map(|x| {
                        let up = tone(top[x]);
                        let down = bottom.and_then(|b| tone(b[x]));
                        match (up, down) {
                            (None, None) => Span::styled(" ", Style::new().bg(bg)),
                            (Some(u), Some(d)) if u == d => Span::styled("█", Style::new().fg(u).bg(bg)),
                            (Some(u), Some(d)) => Span::styled("▀", Style::new().fg(u).bg(d)),
                            (Some(u), None) => Span::styled("▀", Style::new().fg(u).bg(bg)),
                            (None, Some(d)) => Span::styled("▄", Style::new().fg(d).bg(bg)),
                        }
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use loadout_core::arith::NS_PER_SEC;
    use loadout_core::raw::{CpuStatic, CpuTime, CpuTimes, Memory, NetIfRecord, ProcStatus, ProcessRecord, SystemInfo};
    use loadout_core::{History, RawSample, Value};
    use loadout_kitty::{Caps, Event, KeyEvent, Modifiers, MouseEvent};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::app::App;
    use crate::gfx::Slots;
    use crate::page::Navigation;
    use crate::settings::Settings;

    const GIB: u64 = 1 << 30;

    fn proc(pid: u32, name: &str, user_ns: u64, mem: u64) -> ProcessRecord {
        ProcessRecord {
            pid,
            start_time: u64::from(pid),
            name: Value::ok(name.into()),
            user_time_ns: Value::ok(user_ns),
            kernel_time_ns: Value::ok(0),
            mem: Value::ok(mem),
            status: ProcStatus::Running,
            ..ProcessRecord::default()
        }
    }

    fn sample(step: u64) -> RawSample {
        sample_at(step, 42 * step, 0)
    }

    // cumulative cpu busy `busy` of 100 per step; `rx` cumulative bytes received on en0
    fn sample_at(step: u64, busy: u64, rx: u64) -> RawSample {
        let cpu = Value::ok(CpuTime {
            busy,
            kernel: 10 * step,
            total: 100 * step,
        });
        RawSample {
            net_ifs: Value::ok(vec![NetIfRecord {
                name: "en0".into(),
                rx_bytes: Value::ok(rx),
                tx_bytes: Value::ok(0),
                ..NetIfRecord::default()
            }]),
            cpu_times: Value::ok(CpuTimes {
                per_cpu: vec![cpu.clone(), cpu],
                aggregate: Value::not_supported(),
            }),
            cpu_static: Value::ok(CpuStatic {
                logical_count: Value::ok(2),
                ..CpuStatic::default()
            }),
            memory: Value::ok(Memory {
                total: Value::ok(16 * GIB),
                available: Value::ok(4 * GIB),
                ..Memory::default()
            }),
            processes: Value::ok(vec![
                proc(101, "firefox", NS_PER_SEC * step, 2 * GIB),
                proc(202, "kernel_task", 400_000_000 * step, GIB),
                proc(303, "zsh", 10_000_000 * step, 3 * GIB),
            ]),
            system: Value::ok(SystemInfo {
                uptime_s: Value::ok(93_784),
                ..SystemInfo::default()
            }),
            ..RawSample::default()
        }
    }

    /// two ticks of a FakeProvider through the real engine, one second apart
    fn frame() -> (EngineFrame, History) {
        frames(vec![sample(1), sample(2)]).pop().unwrap()
    }

    /// one engine frame (with the history at that point) per sample after the first, one second apart
    fn frames(samples: Vec<RawSample>) -> Vec<(EngineFrame, History)> {
        crate::testkit::frames(samples, NS_PER_SEC, NS_PER_SEC)
    }

    /// CPU 42 % and nothing received, then CPU 90 % and 1 MiB/s received
    fn cpu_jump() -> Vec<(EngineFrame, History)> {
        frames(vec![sample(1), sample(2), sample_at(3, 84 + 90, 1 << 20)])
    }

    fn screen(t: &Terminal<TestBackend>) -> String {
        let buf = t.backend().buffer();
        let mut s = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    fn app_render(app: &mut App, hist: &History, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw(f, hist)).unwrap();
        screen(&t)
    }

    fn app_with_frame() -> (App, History) {
        let (fr, hist) = frame();
        let mut app = App::new(Settings::default(), Caps::default(), None);
        app.on_frame(fr);
        (app, hist)
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, Modifiers::NONE))
    }

    #[test]
    fn app_draw_reports_gauges_moving() {
        // the real app and page: a changed reading animates the next draws, then the app goes idle
        let mut frames = cpu_jump().into_iter();
        let (fr1, _) = frames.next().unwrap();
        let (fr2, hist) = frames.next().unwrap();
        let mut app = App::new(Settings::default(), Caps::default(), None);
        assert_eq!(app.page().slug(), "summary");
        let ms = 1_000_000;
        let ts1 = fr1.snapshot.timestamp_ns;
        app.on_frame(fr1);
        app.now_ns = ts1;
        app_render(&mut app, &hist, 120, 40);
        assert!(!app.animating, "first sight is settled");
        app.now_ns = ts1 + 33 * ms;
        app_render(&mut app, &hist, 120, 40);
        assert!(!app.animating, "nothing changed");
        // the next sample: 42 % → 90 %, after redraws up to it as the loop does
        let ts2 = fr2.snapshot.timestamp_ns;
        app.now_ns = ts2 - 33 * ms;
        app_render(&mut app, &hist, 120, 40);
        assert!(!app.animating);
        app.on_frame(fr2);
        let mut now = ts2;
        app.now_ns = now;
        app_render(&mut app, &hist, 120, 40);
        assert!(app.animating, "a changed reading animates");
        let mut frames = 0;
        while app.animating {
            now += 33 * ms;
            app.now_ns = now;
            app_render(&mut app, &hist, 120, 40);
            frames += 1;
            assert!(frames < 300, "settles");
        }
        assert!(frames > 3, "it counted over several draws");
        assert!(app_render(&mut app, &hist, 120, 40).contains("90.0%"));
        assert!(!app.animating);
    }

    #[test]
    fn renders_small() {
        let (mut app, hist) = app_with_frame();
        let s = app_render(&mut app, &hist, 80, 24);
        assert!(s.contains("[ SUMMARY ]"), "{s}");
        assert!(s.contains("42.0%"), "{s}");
        assert!(s.contains("75.0%"), "{s}");
        assert!(s.contains("12.0 GB"), "{s}");
        assert!(s.contains("16.0 GB"), "{s}");
        assert!(s.contains("firefox"), "{s}");
        assert!(s.contains("zsh"), "{s}");
        assert!(s.contains("TOP CPU"), "{s}");
        assert!(s.contains("TOP MEMORY"), "{s}");
        assert!(s.contains("1:02:03:04"), "{s}");
        assert!(s.contains('█') || s.contains('▀'), "{s}");
    }

    #[test]
    fn renders_wide() {
        let (mut app, hist) = app_with_frame();
        let s = app_render(&mut app, &hist, 200, 60);
        for want in [
            "42.0%",
            "75.0%",
            "12.0 GB",
            "4.0 GB",
            "16.0 GB",
            "firefox",
            "kernel_task",
            "zsh",
            "50.0%",
            "[ DISK ]",
            "[ NETWORK ]",
            "UPTIME",
            "USR",
            "SYS",
        ] {
            assert!(s.contains(want), "{want}\n{s}");
        }
        // full-height digits at this size: 5 rows of block pixels
        assert!(s.lines().filter(|l| l.contains('█')).count() >= 5, "{s}");
    }

    #[test]
    fn kernel_time_is_filled_below_its_line() {
        let (mut app, hist) = app_with_frame();
        app_render(&mut app, &hist, 200, 60);
        let slot = app
            .slots
            .items
            .iter()
            .find(|s| s.key == "summary.cpu.graph")
            .expect("the CPU graph");
        let crate::gfx::Render::Graph(g) = &slot.render else {
            panic!("a graph")
        };
        assert_eq!(
            (g.series[0].filled, g.series[1].filled),
            (false, true),
            "utilisation a line, kernel filled"
        );
    }

    #[test]
    fn the_memory_graph_runs_under_the_figures_at_full_width() {
        let (mut app, hist) = app_with_frame();
        app_render(&mut app, &hist, 200, 60);
        let at = |key: &str| app.slots.items.iter().find(|s| s.key == key).map(|s| s.area);
        let meter = at("summary.mem.meter").expect("the MEM meter");
        let graph = at("summary.mem.graph").expect("the memory graph");
        // the meter spans the card's inner width less its label; the graph starts at the card's left edge
        assert!(graph.y > meter.y + 3, "under the figures: {graph:?} below {meter:?}");
        assert!(
            graph.x <= meter.x && graph.right() >= meter.right(),
            "full width: {graph:?} vs {meter:?}"
        );
    }

    #[test]
    fn the_cpu_and_memory_graphs_share_their_rows() {
        // six memory rows (Compressed, Swap) over the readout's five, then four under it
        for lean in [false, true] {
            let (mut fr, hist) = frame();
            if lean {
                let m = &mut std::sync::Arc::make_mut(&mut fr.derived).memory;
                m.compressed = Value::not_supported();
                m.swap_total = Value::not_supported();
            }
            let mut app = App::new(Settings::default(), Caps::default(), None);
            app.on_frame(fr);
            for (w, h) in [(100, 32), (120, 40), (200, 60)] {
                app_render(&mut app, &hist, w, h);
                let at = |key: &str| app.slots.items.iter().find(|s| s.key == key).map(|s| s.area);
                let (cpu, mem) = (at("summary.cpu.graph").unwrap(), at("summary.mem.graph").unwrap());
                assert_eq!((cpu.y, cpu.height), (mem.y, mem.height), "{w}x{h}, lean {lean}");
            }
        }
    }

    #[test]
    fn tiny_body_does_not_panic() {
        let (mut app, hist) = app_with_frame();
        for (w, h) in [(40, 10), (60, 14), (30, 6), (120, 40), (300, 90)] {
            app_render(&mut app, &hist, w, h);
        }
    }

    #[test]
    fn layout_collapses() {
        let small = layout(Rect::new(0, 0, 60, 19));
        assert!(small.memory.is_some());
        assert_eq!(small.disk.map(|r| r.height), Some(4));
        let tiny = layout(Rect::new(0, 0, 50, 12));
        assert!(tiny.memory.is_none());
        assert!(tiny.disk.is_none());
        let wide = layout(Rect::new(0, 0, 180, 55));
        assert_eq!(wide.disk.map(|r| r.y), Some(0));
        assert_eq!(wide.top_cpu.height, TOP_N as u16 + 2);
    }

    fn page_with_frame(w: u16, h: u16, caps: &Caps) -> (Summary, EngineFrame, Terminal<TestBackend>) {
        page_with_theme(w, h, caps, &Theme::default())
    }

    fn page_with_theme(w: u16, h: u16, caps: &Caps, theme: &Theme) -> (Summary, EngineFrame, Terminal<TestBackend>) {
        let (fr, hist) = frame();
        let mut page = Summary::default();
        let settings = Settings::default();
        let mut slots = Slots::new(false, None);
        let mut gauges = crate::odometer::Gauges::new();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            let mut ctx = Ctx {
                frame: Some(&fr),
                history: &hist,
                theme,
                slots: &mut slots,
                settings: &settings,
                caps,
                view: GraphView::default(),
                bloom: 0.6,
                filter: "",
                focused: true,
                now_ns: 0,
                gauges: &mut gauges,
                window_blur: None,
            };
            page.draw(f, f.area(), &mut ctx);
        })
        .unwrap();
        (page, fr, t)
    }

    fn event(page: &mut Summary, fr: &EngineFrame, ev: PageEvent) -> Option<Navigation> {
        let mut settings = Settings::default();
        let mut ctx = EventCtx::new(Some(fr), &mut settings, "");
        page.on_event(&ev, &mut ctx);
        ctx.navigation
    }

    fn pk(pid: u32) -> ProcKey {
        ProcKey {
            pid,
            start_time: u64::from(pid),
        }
    }

    #[test]
    fn keyboard_navigation() {
        let (mut p, fr, _) = page_with_frame(100, 40, &Caps::default());
        assert_eq!(p.focus(), Focus::TopCpu);
        let nav = event(
            &mut p,
            &fr,
            PageEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::NONE)),
        );
        assert_eq!(
            nav,
            Some(Navigation {
                slug: "processes",
                target: Some(Target::Process(pk(101))),
            })
        );
        event(
            &mut p,
            &fr,
            PageEvent::Key(KeyEvent::new(KeyCode::Char('j'), Modifiers::NONE)),
        );
        let nav = event(
            &mut p,
            &fr,
            PageEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::NONE)),
        );
        assert_eq!(nav.and_then(|n| n.target), Some(Target::Process(pk(202))));
        // Tab (page action) → memory list, sorted by memory: zsh first
        event(&mut p, &fr, PageEvent::Action(NEXT_PANEL));
        assert_eq!(p.focus(), Focus::TopMem);
        let nav = event(
            &mut p,
            &fr,
            PageEvent::Key(KeyEvent::new(KeyCode::Enter, Modifiers::NONE)),
        );
        assert_eq!(nav.and_then(|n| n.target), Some(Target::Process(pk(303))));
        event(
            &mut p,
            &fr,
            PageEvent::Key(KeyEvent::new(KeyCode::Left, Modifiers::NONE)),
        );
        assert_eq!(p.focus(), Focus::TopCpu);
        event(
            &mut p,
            &fr,
            PageEvent::Key(KeyEvent::new(KeyCode::Left, Modifiers::NONE)),
        );
        assert_eq!(p.focus(), Focus::Network);
        let nav = event(
            &mut p,
            &fr,
            PageEvent::Key(KeyEvent::new(KeyCode::Char(' '), Modifiers::NONE)),
        );
        assert_eq!(
            nav,
            Some(Navigation {
                slug: "performance",
                target: Some(Target::Device("network".into())),
            })
        );
        assert!(!p.move_selection(1));
    }

    #[test]
    fn mouse_navigation() {
        let (mut p, fr, _) = page_with_frame(100, 40, &Caps::default());
        let click = |col, row| {
            PageEvent::Mouse(MouseEvent {
                kind: MouseKind::Down,
                button: MouseButton::Left,
                x: u32::from(col),
                y: u32::from(row),
                pixel: false,
                col,
                row,
                modifiers: Modifiers::NONE,
            })
        };
        let a = p.mem_nav.area;
        let nav = event(&mut p, &fr, click(a.x + 2, a.y + 1));
        assert_eq!(nav.and_then(|n| n.target), Some(Target::Process(pk(101))));
        assert_eq!(p.focus(), Focus::TopMem);
        let disk = p.cards.iter().find(|(f, _)| *f == Focus::Disk).unwrap().1;
        let nav = event(&mut p, &fr, click(disk.x + 1, disk.y + 1));
        assert_eq!(nav.and_then(|n| n.target), Some(Target::Device("disk".into())));
        assert_eq!(event(&mut p, &fr, click(0, 0)), None);
    }

    #[test]
    fn app_follows_navigation() {
        let (mut app, hist) = app_with_frame();
        app_render(&mut app, &hist, 120, 40);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.current, 2);
        app.go_page(0);
        app.on_event(key(KeyCode::Char(' ')));
        assert_eq!(app.current, 1);
        app.go_page(0);
        // Tab stays on the page and moves the focus
        app.on_event(key(KeyCode::Tab));
        assert_eq!(app.current, 0);
    }

    #[test]
    fn enter_reveals_process_on_processes_page() {
        let (mut app, hist) = app_with_frame();
        app_render(&mut app, &hist, 120, 40);
        // top cpu list, second row: kernel_task
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.page().slug(), "processes");
        app_render(&mut app, &hist, 120, 40);
        assert_eq!(
            app.page().selected_target(&app.settings),
            Some(Target::Process(pk(202)))
        );
    }

    #[test]
    fn readout_counts_and_keeps_the_loop_awake() {
        use crate::odometer::Gauges;
        let mut g = Gauges::new();
        let ms = 1_000_000u64;
        let at = |g: &mut Gauges, t: u64, v: Option<f64>| {
            g.begin_frame(t);
            let shown = g.follow(READOUT_KEY, v, &Profile::READOUT);
            g.end_frame();
            shown
        };
        // the first value shows at once
        assert_eq!(at(&mut g, 0, Some(42.0)), Some(42.0));
        assert!(!g.is_moving());
        // a jump counts through the integers between, one redraw every 33 ms
        let mut seen = vec![42];
        let mut t = 0;
        loop {
            t += 33 * ms;
            seen.push(at(&mut g, t, Some(50.0)).unwrap() as u32);
            if !g.is_moving() {
                break;
            }
            assert!(t < 5_000 * ms);
        }
        seen.dedup();
        assert_eq!(seen, (42..=50).collect::<Vec<u32>>());
        assert_eq!(at(&mut g, t, None), None);
    }

    #[test]
    fn meters_and_rates_count_on_redraw() {
        use crate::odometer::Gauges;
        let mut frames = cpu_jump().into_iter();
        let (fr1, _) = frames.next().unwrap();
        let (fr2, hist) = frames.next().unwrap();
        let theme = Theme::default();
        let settings = Settings::default();
        let caps = Caps::default();
        let mut page = Summary::default();
        let mut gauges = Gauges::new();
        let mut t = Terminal::new(TestBackend::new(180, 50)).unwrap();
        let mut draw = |page: &mut Summary, gauges: &mut Gauges, fr: &EngineFrame, now_ns: u64| {
            let mut slots = Slots::new(false, None);
            gauges.begin_frame(now_ns);
            t.draw(|f| {
                let mut ctx = Ctx {
                    frame: Some(fr),
                    history: &hist,
                    theme: &theme,
                    slots: &mut slots,
                    settings: &settings,
                    caps: &caps,
                    view: GraphView::default(),
                    bloom: 0.6,
                    filter: "",
                    focused: true,
                    now_ns,
                    gauges,
                    window_blur: None,
                };
                page.draw(f, f.area(), &mut ctx);
            })
            .unwrap();
            gauges.end_frame();
            screen(&t)
        };
        // the CPU meter row (label, then the ▮▯ bar) and its percent label, as drawn
        let cpu_label = |s: &str| -> f64 {
            let line = s
                .lines()
                .find(|l| l.contains("CPU ▮") || l.contains("CPU ▯"))
                .expect("cpu meter");
            // `CPU <bar> 42.0%│…`: the label sits against the card border
            let at = line.find("CPU ").unwrap();
            let pct = line[at..].split_whitespace().nth(2).expect("cpu percent");
            let pct = pct.split('│').next().unwrap();
            assert!(pct.ends_with('%'), "{pct:?} in {line:?}");
            pct.trim_end_matches('%').parse().unwrap()
        };
        let rx = |s: &str| -> String {
            let line = s.lines().find(|l| l.contains('↓')).expect("net rates");
            let at = line.find('↓').unwrap();
            line[at..]
                .trim_start_matches('↓')
                .trim()
                .split("  ")
                .next()
                .unwrap()
                .trim()
                .to_string()
        };
        let first = draw(&mut page, &mut gauges, &fr1, 0);
        // first sight: everything at its reading, nothing to animate
        assert!(!gauges.is_moving());
        assert_eq!(cpu_label(&first), 42.0);
        assert_eq!(rx(&first), "0 B/sec");
        // a redraw of the same frame keeps everything settled
        assert_eq!(draw(&mut page, &mut gauges, &fr1, 33_000_000), first);
        assert!(!gauges.is_moving());
        // a new sample: 90 % and 1 MiB/s; the next redraws show values on the way
        let mut t_ns = 33_000_000;
        let mut cpus = vec![42.0];
        let mut rates = vec![rx(&first)];
        loop {
            t_ns += 33_000_000;
            let s = draw(&mut page, &mut gauges, &fr2, t_ns);
            cpus.push(cpu_label(&s));
            rates.push(rx(&s));
            if !gauges.is_moving() {
                break;
            }
            assert!(t_ns < 10_000_000_000, "settles");
        }
        assert_eq!(*cpus.last().unwrap(), 90.0, "{cpus:?}");
        assert_eq!(rates.last().unwrap(), "1.00 MB/sec", "{rates:?}");
        assert!(
            cpus.iter().any(|v| *v > 42.0 && *v < 90.0),
            "intermediate cpu: {cpus:?}"
        );
        assert!(
            rates.iter().any(|r| r != "0 B/sec" && r != "1.00 MB/sec"),
            "intermediate rate: {rates:?}"
        );
        assert!(cpus.windows(2).all(|w| w[1] >= w[0]), "counts up: {cpus:?}");
    }

    #[test]
    fn sized_readout_uses_osc66() {
        let caps = Caps {
            text_sizing: true,
            ..Caps::default()
        };
        let (p, _, t) = page_with_frame(120, 40, &caps);
        let text = |o: &[Overlay]| match o {
            [Overlay::Text { scale, text, style, .. }] => (*scale, text.clone(), *style),
            other => panic!("{other:?}"),
        };
        let (scale, readout, style) = text(&p.overlays());
        assert!(scale == 5 && readout.starts_with(" 42%"), "{scale} {readout:?}");
        assert!(!screen(&t).contains('█'));
        // default bg on the translucent path, the explicit panel bg without osc 11
        assert_eq!(style.bg, None);
        let (p, _, _) = page_with_theme(120, 40, &caps, &Theme::default().with_explicit_bg(true));
        let (scale, readout, style) = text(&p.overlays());
        assert!(scale == 5 && readout.starts_with(" 42%"), "{scale} {readout:?}");
        assert_eq!(style.bg, Some(Color::Rgb(28, 8, 3)));
        let (p, _, _) = page_with_frame(120, 40, &Caps::default());
        assert!(p.overlays().is_empty());
    }

    #[test]
    fn block_font() {
        assert_eq!(glyph('1'), [0b010, 0b110, 0b010, 0b010, 0b111]);
        assert_eq!(glyph('x'), [0; 5]);
        assert_eq!(glyph('—'), glyph('-'));
        assert_eq!(block_width("42%"), 11);
        assert_eq!(block_width(""), 0);
        let px = block_pixels("1.");
        assert_eq!(px.len(), 5);
        assert_eq!(px[0].len(), 7);
        assert_eq!(px[0][..3], [Some(false), Some(true), Some(false)]);
        assert_eq!(px[0][3], None);
        assert_eq!(px[4][4..], [Some(false), Some(true), Some(false)]);
        for c in "0123456789%.".chars() {
            assert!(glyph(c).iter().any(|r| *r != 0), "{c}");
            assert!(glyph(c).iter().all(|r| *r < 8), "{c}");
        }
        let (lit, ghost, bg) = (Color::Red, Color::Blue, Color::Black);
        let full = block_lines("8", false, lit, ghost, bg);
        assert_eq!(full.len(), 5);
        let text: Vec<String> = full.iter().map(|l| l.to_string()).collect();
        assert!(text.iter().all(|r| r == "███"));
        assert_eq!(full[1].spans[1].style.fg, Some(ghost));
        let half = block_lines("8", true, lit, ghost, bg);
        assert_eq!(half.len(), 3);
        // rows 0/1 of 8: 111 / 101 → middle cell is lit over ghost
        assert_eq!(half[0].spans[1].content, "▀");
        assert_eq!(half[0].spans[1].style.fg, Some(lit));
        assert_eq!(half[0].spans[1].style.bg, Some(ghost));
        // last row: pixel row 4 over nothing
        assert_eq!(half[2].spans[0].content, "▀");
        assert_eq!(half[2].spans[0].style.bg, Some(bg));
    }

    #[test]
    fn helpers() {
        assert_eq!(peak_pct(Some(50.0), Some(25.0), 100.0), Some(50.0));
        assert_eq!(peak_pct(None, Some(500.0), 100.0), Some(100.0));
        assert_eq!(peak_pct(None, None, 100.0), None);
        let mut p = Summary::default();
        assert!(p.reveal(&Target::Device("disk".into())));
        assert_eq!(p.focus(), Focus::Disk);
        assert!(!p.reveal(&Target::Process(pk(1))));
    }

    #[test]
    fn shared_head_takes_the_taller_header() {
        // the taller header wins: memory's six rows over the readout's five, the readout's over four figures
        assert_eq!(shared_head(14, Some(6)), 6);
        assert_eq!(shared_head(14, Some(4)), 5);
        // the readout shrinks with the card; memory's figures beside its graph share nothing
        assert_eq!(shared_head(8, Some(4)), 4);
        assert_eq!(shared_head(8, Some(6)), 0);
        assert_eq!(shared_head(14, None), 0);
    }
}
