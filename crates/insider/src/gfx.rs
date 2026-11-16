//! Pixel graphics slots: widgets register images during a draw; afterwards they are rasterised,
//! uploaded under a stable kitty image id per key and placed. Without kitty graphics the same
//! widgets draw ratatui fallbacks (braille graphs, `▮`/`▯` meters).

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};

use insider_core::History;
use insider_core::history::Point;
use insider_kitty::graphics::{self, Delete, Format, ImageManager, Place};
use insider_render::path::throughput_range;
use insider_render::{AxisRange, GraphSpec, MeterSpec, Orientation, RgbaImage, SeriesSpec, TimeMap};
use insider_render::{render_graph, render_meter, timex};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::canvas::{Canvas, Line as CanvasLine};
use ratatui::widgets::{Paragraph, Widget};

use crate::theme::Theme;

/// below cells with a non-default background, so overlays drawn over a graph hide it
pub const IMAGE_Z: i32 = -1_073_741_825;
/// device-independent width of one cell when the terminal does not report pixels
pub const FALLBACK_CELL_DIP: f64 = 8.0;

/// View state of the graph clock shared by every graph in one draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphView {
    pub shown_ns: u64,
    pub ns_per_pixel: u64,
    /// history multiplier m
    pub multiplier: u32,
    pub smooth: bool,
    pub bloom: f32,
    pub dashed_secondary: bool,
    pub color_keyed: bool,
}

impl Default for GraphView {
    fn default() -> Self {
        Self {
            shown_ns: 0,
            ns_per_pixel: 500_000_000 / 16,
            multiplier: 4,
            smooth: true,
            bloom: 0.6,
            dashed_secondary: false,
            color_keyed: false,
        }
    }
}

/// How a graph's value axis is chosen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RangeKind {
    Percent,
    /// `0 .. max(1, 1.15 × peak)` over the visible series
    Throughput,
    Fixed(f64, f64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct SeriesData {
    pub label: String,
    /// visible window of the history series (plus one older point), copied out of the lock
    pub points: VecDeque<Point>,
    pub range: AxisRange,
    pub dashed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphData {
    pub series: Vec<SeriesData>,
    pub view: GraphView,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MeterData {
    pub value_pct: Option<f64>,
    pub bloom: f32,
}

/// What a slot draws.
#[derive(Clone, Debug, PartialEq)]
pub enum Render {
    Graph(GraphData),
    Meter(MeterData),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImageSlot {
    /// stable across frames; one kitty image id per key
    pub key: String,
    /// cells
    pub area: Rect,
    pub render: Render,
}

fn hash_f64(h: &mut DefaultHasher, v: f64) {
    v.to_bits().hash(h);
}

impl ImageSlot {
    /// Hash of every input that changes the pixels apart from the graph clock: pixel size, theme,
    /// view settings, ranges and the newest point of each series. Scrolling between samples is done with
    /// the placement source rectangle, so `shown_ns` and points sliding out on the left are left out.
    pub fn fingerprint(&self, px: (u32, u32)) -> u64 {
        let mut h = DefaultHasher::new();
        px.hash(&mut h);
        match &self.render {
            Render::Graph(g) => {
                0u8.hash(&mut h);
                let v = &g.view;
                (
                    v.ns_per_pixel,
                    v.multiplier,
                    v.smooth,
                    v.dashed_secondary,
                    v.color_keyed,
                )
                    .hash(&mut h);
                v.bloom.to_bits().hash(&mut h);
                for s in &g.series {
                    s.dashed.hash(&mut h);
                    hash_f64(&mut h, s.range.min);
                    hash_f64(&mut h, s.range.max);
                    match s.points.back() {
                        Some(p) => {
                            (p.timestamp_ns, p.has_value, p.brk).hash(&mut h);
                            hash_f64(&mut h, p.value);
                        }
                        None => u64::MAX.hash(&mut h),
                    }
                }
            }
            Render::Meter(m) => {
                1u8.hash(&mut h);
                m.value_pct.map(f64::to_bits).hash(&mut h);
                m.bloom.to_bits().hash(&mut h);
            }
        }
        h.finish()
    }

    pub fn contains(&self, col: u16, row: u16) -> bool {
        let a = self.area;
        col >= a.x && col < a.x + a.width && row >= a.y && row < a.y + a.height
    }
}

/// Slots registered during one draw, plus what the widgets need to choose image vs fallback.
#[derive(Clone, Debug, Default)]
pub struct Slots {
    pub images: bool,
    /// cell size in device px when known
    pub cell_px: Option<(u16, u16)>,
    pub items: Vec<ImageSlot>,
}

impl Slots {
    pub fn new(images: bool, cell_px: Option<(u16, u16)>) -> Self {
        Self {
            images: images && cell_px.is_some(),
            cell_px,
            items: Vec::new(),
        }
    }

    pub fn push(&mut self, slot: ImageSlot) {
        self.items.retain(|s| s.key != slot.key);
        self.items.push(slot);
    }

    /// Device px per device-independent px.
    pub fn scale(&self) -> f32 {
        self.cell_px.map_or(1.0, |(_, h)| (f32::from(h) / 16.0).max(1.0))
    }

    /// Device-independent width of a cell span; used for graph time geometry in both modes.
    pub fn dip_width(&self, cols: u16) -> f64 {
        match self.cell_px {
            Some((w, _)) => f64::from(cols) * f64::from(w) / f64::from(self.scale()),
            None => f64::from(cols) * FALLBACK_CELL_DIP,
        }
    }

    pub fn hit(&self, col: u16, row: u16) -> Option<&ImageSlot> {
        self.items.iter().rev().find(|s| s.contains(col, row))
    }
}

/// What the previous frame left on screen for one key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub id: u32,
    pub hash: u64,
    pub area: Rect,
}

/// Result of [`diff`]: keys to (re)upload, to (re)place and to delete.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub upload: Vec<String>,
    pub place: Vec<String>,
    pub delete: Vec<String>,
}

/// Compares the slots of this frame (key, hash, area) with what is on screen.
/// Re-uploading an id keeps its placement, so a changed image at the same spot is upload only.
pub fn diff(prev: &HashMap<String, Placed>, next: &[(String, u64, Rect)], replace_all: bool) -> Plan {
    let mut plan = Plan::default();
    let mut seen = HashSet::new();
    for (key, hash, area) in next {
        if !seen.insert(key.as_str()) {
            continue;
        }
        match prev.get(key) {
            None => {
                plan.upload.push(key.clone());
                plan.place.push(key.clone());
            }
            Some(p) => {
                if p.hash != *hash {
                    plan.upload.push(key.clone());
                }
                if replace_all || p.area != *area {
                    plan.place.push(key.clone());
                }
            }
        }
    }
    let mut gone: Vec<String> = prev.keys().filter(|k| !seen.contains(k.as_str())).cloned().collect();
    gone.sort();
    plan.delete = gone;
    plan
}

/// Scroll margin right of the newest sample, device-independent px.
pub const SCROLL_MARGIN_DIP: f64 = 4.0;

/// How an uploaded graph image maps to the graph clock: it was drawn with `shown0` at the plot's
/// right edge and `overscan_px` extra pixels for newer times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scroll {
    pub shown0: u64,
    pub ns_per_pixel: u64,
    pub overscan_px: u32,
    /// plot width in device px (the visible source width)
    pub plot_px: u32,
    pub src_x: u32,
}

impl Scroll {
    /// Source x (device px) for `shown`; `None` when the image does not cover it.
    pub fn offset(&self, shown: u64, scale: f32) -> Option<u32> {
        if shown < self.shown0 || self.ns_per_pixel == 0 {
            return None;
        }
        let dip = (shown - self.shown0) as f64 / self.ns_per_pixel as f64;
        let px = (dip * f64::from(scale)).round();
        (px <= f64::from(self.overscan_px)).then_some(px as u32)
    }
}

/// Overscan (device px) a graph needs: from `shown` to its newest point plus a margin, capped at the
/// plot width (a longer gap re-rasterises once the image runs out).
pub fn overscan_px(g: &GraphData, plot_px: u32, scale: f32) -> u32 {
    let newest = g
        .series
        .iter()
        .filter_map(|s| s.points.back().map(|p| p.timestamp_ns))
        .max()
        .unwrap_or(0);
    let ahead_dip = newest.saturating_sub(g.view.shown_ns) as f64 / g.view.ns_per_pixel.max(1) as f64;
    let px = ((ahead_dip + SCROLL_MARGIN_DIP) * f64::from(scale)).ceil();
    let cap = f64::from(plot_px.max(64));
    px.clamp(0.0, cap) as u32
}

/// Owns the kitty image ids and produces the escape output after each draw.
#[derive(Debug)]
pub struct Gfx {
    manager: ImageManager,
    placed: HashMap<String, Placed>,
    scroll: HashMap<String, Scroll>,
    replace_all: bool,
    theme_hash: u64,
}

impl Gfx {
    pub fn new(manager: ImageManager) -> Self {
        Self {
            manager,
            placed: HashMap::new(),
            scroll: HashMap::new(),
            replace_all: false,
            theme_hash: 0,
        }
    }

    /// After a resize or full clear the terminal dropped placements: place everything again.
    pub fn invalidate_placements(&mut self) {
        self.replace_all = true;
    }

    /// Graph-clock state of an uploaded graph, for tests and diagnostics.
    pub fn scroll(&self, key: &str) -> Option<Scroll> {
        self.scroll.get(key).copied()
    }

    /// Escape output that brings the screen in line with `slots` and `theme`.
    ///
    /// A graph is rasterised once per content change (a new sample, size, theme or view settings),
    /// with an overscan right of the plot reaching the newest point. Between samples the graph clock
    /// only moves the placement's source rectangle, a few dozen bytes per step; the source rectangle
    /// also clips the image to the plot.
    // with compressed history the whole image scrolls
    // linearly between samples, so the compressed region moves slightly too fast until the next
    // sample re-rasterises it at the right place.
    pub fn sync(&mut self, slots: &Slots, theme: &Theme) -> String {
        let mut out = String::new();
        let cell = match (slots.images, slots.cell_px) {
            (true, Some(c)) => c,
            _ => {
                out.push_str(&self.clear());
                return out;
            }
        };
        let theme_hash = {
            let mut h = DefaultHasher::new();
            format!("{:?}", theme.palette).hash(&mut h);
            h.finish()
        };
        let theme_changed = theme_hash != self.theme_hash;
        self.theme_hash = theme_hash;
        let scale = slots.scale();
        let px = |a: Rect| {
            (
                u32::from(a.width) * u32::from(cell.0),
                u32::from(a.height) * u32::from(cell.1),
            )
        };
        let items: Vec<&ImageSlot> = slots
            .items
            .iter()
            .filter(|s| s.area.width > 0 && s.area.height > 0)
            .collect();
        let next: Vec<(String, u64, Rect)> = items
            .iter()
            .map(|s| (s.key.clone(), s.fingerprint(px(s.area)) ^ theme_hash, s.area))
            .collect();
        let plan = diff(&self.placed, &next, self.replace_all || theme_changed);
        self.replace_all = false;
        for key in &plan.delete {
            if let Some(p) = self.placed.remove(key) {
                out.push_str(&self.manager.remove(p.id));
            }
            self.scroll.remove(key);
        }
        let mut upload: HashSet<&str> = plan.upload.iter().map(String::as_str).collect();
        let mut place: HashSet<&str> = plan.place.iter().map(String::as_str).collect();
        for slot in &items {
            let Render::Graph(g) = &slot.render else {
                continue;
            };
            let covered = self.scroll.get(&slot.key).is_some_and(|sc| {
                sc.ns_per_pixel == g.view.ns_per_pixel && sc.offset(g.view.shown_ns, scale).is_some()
            });
            if !covered {
                upload.insert(&slot.key);
            }
        }
        for (slot, (key, hash, area)) in items.iter().zip(&next) {
            if !upload.contains(key.as_str()) {
                continue;
            }
            let (w, h) = px(*area);
            let (img, scroll) = match &slot.render {
                Render::Graph(g) => {
                    let over = overscan_px(g, w, scale);
                    let img = rasterize_graph(g, theme, w + over, h, scale, f64::from(over) / f64::from(scale));
                    let sc = Scroll {
                        shown0: g.view.shown_ns,
                        ns_per_pixel: g.view.ns_per_pixel,
                        overscan_px: over,
                        plot_px: w,
                        src_x: u32::MAX,
                    };
                    (img, Some(sc))
                }
                Render::Meter(m) => (rasterize_meter(m, theme, w, h, scale), None),
            };
            let id = match self.placed.get(key) {
                Some(p) => p.id,
                None => self.manager.alloc(),
            };
            let format = if img.is_opaque() { Format::Rgb } else { Format::Rgba };
            out.push_str(
                &self
                    .manager
                    .upload_as(id, img.width, img.height, &img.data, format, None),
            );
            self.placed.insert(
                key.clone(),
                Placed {
                    id,
                    hash: *hash,
                    area: *area,
                },
            );
            match scroll {
                Some(sc) => self.scroll.insert(key.clone(), sc),
                None => self.scroll.remove(key),
            };
            place.insert(key);
        }
        for (slot, (key, _, area)) in items.iter().zip(&next) {
            let Some(p) = self.placed.get_mut(key) else {
                continue;
            };
            let mut src = (0, 0);
            if let (Render::Graph(g), Some(sc)) = (&slot.render, self.scroll.get_mut(key)) {
                let x = sc.offset(g.view.shown_ns, scale).unwrap_or(sc.overscan_px);
                if x != sc.src_x {
                    sc.src_x = x;
                    place.insert(key);
                }
                src = (x, sc.plot_px);
            }
            if !place.contains(key.as_str()) {
                continue;
            }
            p.area = *area;
            let place = Place {
                placement: 1,
                cols: area.width,
                rows: area.height,
                z: IMAGE_Z,
                no_cursor_move: true,
                src_x: src.0,
                src_w: src.1,
                ..Place::default()
            };
            out.push_str(&format!("\x1b[{};{}H", area.y + 1, area.x + 1));
            out.push_str(&graphics::place(p.id, &place));
        }
        out
    }

    /// Deletes every image this layer owns.
    pub fn clear(&mut self) -> String {
        self.placed.clear();
        self.scroll.clear();
        self.manager.clear()
    }

    /// Shared-memory name still pending for image `id`.
    pub fn pending_shm(&self, id: u32) -> Option<&str> {
        self.manager.pending_shm(id)
    }

    /// Forwards a graphics reply (refused shared-memory objects are unlinked).
    pub fn on_reply(&mut self, reply: &insider_kitty::input::GraphicsReply) -> bool {
        self.manager.on_reply(reply)
    }

    pub fn delete_all() -> String {
        graphics::delete(Delete::All { free: true })
    }
}

fn rasterize_graph(g: &GraphData, theme: &Theme, w: u32, h: u32, scale: f32, overscan: f64) -> RgbaImage {
    let mut spec = GraphSpec::new(g.view.shown_ns, g.view.ns_per_pixel);
    spec.multiplier = g.view.multiplier;
    spec.smooth = g.view.smooth;
    spec.bloom = g.view.bloom;
    spec.overscan = overscan as f32;
    spec.series = g
        .series
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut ss = SeriesSpec::new(&s.points, s.range);
            ss.dashed = s.dashed;
            if g.view.color_keyed {
                ss.color = Some(theme.palette.series[i % theme.palette.series.len()]);
            }
            ss
        })
        .collect();
    render_graph(&spec, &theme.palette, w, h, scale)
}

fn rasterize_meter(m: &MeterData, theme: &Theme, w: u32, h: u32, scale: f32) -> RgbaImage {
    let spec = MeterSpec {
        value_pct: m.value_pct,
        orientation: Orientation::Horizontal,
        bloom: m.bloom,
        ..MeterSpec::default()
    };
    render_meter(&spec, &theme.palette, w, h, scale)
}

/// Points of `id` inside the visible window.
pub fn series_points(history: &History, id: &str, view: &GraphView, width_dip: f64) -> VecDeque<Point> {
    let Some(series) = history.get(id) else {
        return VecDeque::new();
    };
    let span = timex::visible_span_ns(width_dip, view.ns_per_pixel, view.multiplier);
    // one older point so the line enters from the left edge
    let first = series
        .first_at_or_after(timex::oldest_visible_ns(view.shown_ns, span))
        .saturating_sub(1);
    series.points().range(first..).copied().collect()
}

impl GraphData {
    /// Timestamp at fraction `fx` (0 = left, 1 = right) of a plot `width_dip` wide.
    pub fn timestamp_at(&self, fx: f64, width_dip: f64) -> u64 {
        let live = timex::live_span_ns(width_dip, self.view.ns_per_pixel);
        let map = TimeMap::new(self.view.multiplier);
        let age = map.age((1.0 - fx).clamp(0.0, 1.0));
        (self.view.shown_ns as f64 - age * live).max(0.0) as u64
    }

    /// Per series: label and the value of the point nearest `ts`.
    pub fn values_at(&self, ts: u64) -> Vec<(String, Option<f64>)> {
        self.series
            .iter()
            .map(|s| {
                let v = s
                    .points
                    .iter()
                    .filter(|p| p.has_value && !p.brk)
                    .min_by_key(|p| p.timestamp_ns.abs_diff(ts))
                    .map(|p| p.value);
                (s.label.clone(), v)
            })
            .collect()
    }
}

/// A line graph of history series. Chooses kitty image or braille fallback itself.
#[derive(Clone, Debug)]
pub struct GraphWidget<'a> {
    pub key: String,
    pub label: String,
    pub series: Vec<(&'a str, String)>,
    pub range: RangeKind,
}

impl<'a> GraphWidget<'a> {
    pub fn new(key: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            series: Vec::new(),
            range: RangeKind::Percent,
        }
    }

    /// Adds a history series id with its legend label.
    pub fn series(mut self, id: &'a str, label: impl Into<String>) -> Self {
        self.series.push((id, label.into()));
        self
    }

    pub fn range(mut self, range: RangeKind) -> Self {
        self.range = range;
        self
    }

    pub fn data(&self, history: &History, view: &GraphView, width_dip: f64) -> GraphData {
        let mut series: Vec<SeriesData> = self
            .series
            .iter()
            .enumerate()
            .map(|(i, (id, label))| SeriesData {
                label: label.clone(),
                points: series_points(history, id, view, width_dip),
                range: AxisRange::PERCENT,
                dashed: i > 0 && view.dashed_secondary,
            })
            .collect();
        let range = match self.range {
            RangeKind::Percent => AxisRange::PERCENT,
            RangeKind::Fixed(a, b) => AxisRange::new(a, b),
            RangeKind::Throughput => {
                let peak = series
                    .iter()
                    .flat_map(|s| s.points.iter())
                    .filter(|p| p.has_value && p.value.is_finite())
                    .map(|p| p.value)
                    .fold(0.0, f64::max);
                throughput_range(peak, 0.0)
            }
        };
        for s in &mut series {
            s.range = range;
        }
        GraphData { series, view: *view }
    }

    pub fn render(
        &self,
        f: &mut Frame,
        area: Rect,
        history: &History,
        view: &GraphView,
        slots: &mut Slots,
        theme: &Theme,
    ) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let data = self.data(history, view, slots.dip_width(area.width));
        if slots.images {
            let buf = f.buffer_mut();
            for y in area.top()..area.bottom() {
                for x in area.left()..area.right() {
                    if let Some(c) = buf.cell_mut((x, y)) {
                        c.reset();
                        c.set_bg(Color::Reset);
                    }
                }
            }
        } else {
            draw_fallback_graph(f, area, &data, slots.dip_width(area.width), theme);
        }
        if !self.label.is_empty() && area.height > 1 {
            let label = Line::from(Span::styled(format!(" {} ", self.label), theme.label()));
            f.render_widget(
                Paragraph::new(label).style(theme.panel()),
                Rect {
                    height: 1,
                    width: (self.label.chars().count() as u16 + 2).min(area.width),
                    ..area
                },
            );
        }
        slots.push(ImageSlot {
            key: self.key.clone(),
            area,
            render: Render::Graph(data),
        });
    }
}

/// x1, y1, x2, y2 in canvas units
type Segment = (f64, f64, f64, f64);

fn draw_fallback_graph(f: &mut Frame, area: Rect, data: &GraphData, width_dip: f64, theme: &Theme) {
    let map = TimeMap::new(data.view.multiplier);
    let live = timex::live_span_ns(width_dip, data.view.ns_per_pixel);
    let shown = data.view.shown_ns;
    let range = data
        .series
        .first()
        .map(|s| s.range)
        .filter(|r| r.min.is_finite() && r.max.is_finite() && r.min < r.max)
        .unwrap_or(AxisRange::PERCENT);
    let lines: Vec<(Color, Vec<Segment>)> = data
        .series
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut segs = Vec::new();
            let mut prev: Option<(f64, f64)> = None;
            for p in &s.points {
                if !p.has_value || p.brk || !p.value.is_finite() || shown == 0 {
                    prev = None;
                    continue;
                }
                let x = map.x_for(p.timestamp_ns, shown, live, 0.0, width_dip);
                let (lo, hi) = (s.range.min.min(s.range.max), s.range.min.max(s.range.max));
                let y = if lo.is_finite() && hi.is_finite() {
                    p.value.max(lo).min(hi)
                } else {
                    p.value
                };
                if let Some((px, py)) = prev {
                    segs.push((px, py, x, y));
                }
                prev = Some((x, y));
            }
            (theme.series(i), segs)
        })
        .collect();
    let canvas = Canvas::default()
        .marker(Marker::Braille)
        .background_color(theme.bg())
        .x_bounds([0.0, width_dip])
        .y_bounds([range.min, range.max])
        .paint(move |ctx| {
            for (color, segs) in &lines {
                for &(x1, y1, x2, y2) in segs {
                    ctx.draw(&CanvasLine {
                        x1,
                        y1,
                        x2,
                        y2,
                        color: *color,
                    });
                }
            }
        });
    // the canvas indexes cells directly: never hand it cells outside the buffer
    let area = area.intersection(f.area());
    if !area.is_empty() {
        canvas.render(area, f.buffer_mut());
    }
}

/// A horizontal VFD segment meter.
#[derive(Clone, Debug)]
pub struct MeterWidget {
    pub key: String,
    pub value_pct: Option<f64>,
    pub label: String,
}

impl MeterWidget {
    pub fn new(key: impl Into<String>, value_pct: Option<f64>, label: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value_pct,
            label: label.into(),
        }
    }

    /// `label` on the left, meter in the middle, value on the right of a one-row area.
    pub fn render(&self, f: &mut Frame, area: Rect, bloom: f32, slots: &mut Slots, theme: &Theme) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let label_w = (self.label.chars().count() as u16 + 1).min(area.width / 3);
        let value = self.value_pct.map_or_else(
            || insider_render::format::MISSING.to_string(),
            insider_render::format::percent,
        );
        let value_w = (value.chars().count() as u16 + 1).min(area.width.saturating_sub(label_w));
        let bar = Rect {
            x: area.x + label_w,
            width: area.width.saturating_sub(label_w + value_w),
            ..area
        };
        f.render_widget(
            Paragraph::new(Span::styled(self.label.clone(), theme.label())),
            Rect { width: label_w, ..area },
        );
        f.render_widget(
            Paragraph::new(Span::styled(value, theme.value())).alignment(ratatui::layout::Alignment::Right),
            Rect {
                x: bar.x + bar.width,
                width: value_w,
                ..area
            },
        );
        if bar.width == 0 {
            return;
        }
        if slots.images {
            let buf = f.buffer_mut();
            for x in bar.left()..bar.right() {
                for y in bar.top()..bar.bottom() {
                    if let Some(c) = buf.cell_mut((x, y)) {
                        c.reset();
                        c.set_bg(Color::Reset);
                    }
                }
            }
        } else {
            f.render_widget(Paragraph::new(fallback_meter(self.value_pct, bar.width, theme)), bar);
        }
        slots.push(ImageSlot {
            key: self.key.clone(),
            area: bar,
            render: Render::Meter(MeterData {
                value_pct: self.value_pct,
                bloom,
            }),
        });
    }
}

/// `▮` lit along the palette ramp, `▯` unlit.
pub fn fallback_meter(value_pct: Option<f64>, cells: u16, theme: &Theme) -> Line<'static> {
    let n = usize::from(cells);
    let lit = insider_render::lit_count(value_pct, n);
    let spans: Vec<Span> = (0..n)
        .map(|i| {
            if i < lit {
                Span::styled("▮", Style::new().fg(theme.ramp(i, n)))
            } else {
                Span::styled("▯", theme.ghost())
            }
        })
        .collect();
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: u16) -> Rect {
        Rect::new(x, 0, 10, 2)
    }

    fn placed(id: u32, hash: u64, area: Rect) -> Placed {
        Placed { id, hash, area }
    }

    #[test]
    fn diff_new_changed_moved_gone() {
        let mut prev = HashMap::new();
        prev.insert("same".to_string(), placed(1, 10, r(0)));
        prev.insert("changed".to_string(), placed(2, 20, r(0)));
        prev.insert("moved".to_string(), placed(3, 30, r(0)));
        prev.insert("gone".to_string(), placed(4, 40, r(0)));
        let next = vec![
            ("same".to_string(), 10, r(0)),
            ("changed".to_string(), 21, r(0)),
            ("moved".to_string(), 30, r(5)),
            ("new".to_string(), 50, r(0)),
        ];
        let plan = diff(&prev, &next, false);
        assert_eq!(plan.upload, vec!["changed".to_string(), "new".to_string()]);
        assert_eq!(plan.place, vec!["moved".to_string(), "new".to_string()]);
        assert_eq!(plan.delete, vec!["gone".to_string()]);
    }

    #[test]
    fn diff_replace_all_places_everything() {
        let mut prev = HashMap::new();
        prev.insert("a".to_string(), placed(1, 10, r(0)));
        let plan = diff(&prev, &[("a".to_string(), 10, r(0))], true);
        assert!(plan.upload.is_empty());
        assert_eq!(plan.place, vec!["a".to_string()]);
    }

    #[test]
    fn fingerprint_tracks_inputs() {
        let slot = |v: f64| ImageSlot {
            key: "m".into(),
            area: r(0),
            render: Render::Meter(MeterData {
                value_pct: Some(v),
                bloom: 0.6,
            }),
        };
        assert_eq!(slot(1.0).fingerprint((80, 32)), slot(1.0).fingerprint((80, 32)));
        assert_ne!(slot(1.0).fingerprint((80, 32)), slot(2.0).fingerprint((80, 32)));
        assert_ne!(slot(1.0).fingerprint((80, 32)), slot(1.0).fingerprint((90, 32)));
    }

    #[test]
    fn gfx_sync_uploads_once_and_deletes() {
        let theme = Theme::default();
        let mut gfx = Gfx::new(ImageManager::new(insider_kitty::graphics::Medium::Direct));
        let mut slots = Slots::new(true, Some((8, 16)));
        slots.push(ImageSlot {
            key: "m".into(),
            area: Rect::new(2, 3, 4, 1),
            render: Render::Meter(MeterData {
                value_pct: Some(50.0),
                bloom: 0.0,
            }),
        });
        let first = gfx.sync(&slots, &theme);
        assert!(first.contains("a=t"));
        assert!(first.contains("\x1b[4;3H"));
        assert!(first.contains("a=p"));
        assert_eq!(gfx.sync(&slots, &theme), "");
        slots.items.clear();
        let gone = gfx.sync(&slots, &theme);
        assert!(gone.contains("a=d"));
    }

    #[test]
    fn hover_inverse_map() {
        let view = GraphView {
            shown_ns: 100_000_000_000,
            ns_per_pixel: 1_000_000,
            multiplier: 4,
            ..GraphView::default()
        };
        let g = GraphData {
            series: vec![SeriesData {
                label: "cpu".into(),
                points: VecDeque::from([
                    Point::value(99_900_000_000, 10.0),
                    Point::value(99_950_000_000, 20.0),
                    Point::value(100_000_000_000, 30.0),
                ]),
                range: AxisRange::PERCENT,
                dashed: false,
            }],
            view,
        };
        // linear map: right edge = shown, left edge = shown − 100 px × 1 ms
        assert_eq!(g.timestamp_at(1.0, 100.0), 100_000_000_000);
        assert_eq!(g.timestamp_at(0.0, 100.0), 99_900_000_000);
        assert_eq!(g.timestamp_at(0.5, 100.0), 99_950_000_000);
        assert_eq!(g.values_at(99_949_000_000), vec![("cpu".to_string(), Some(20.0))]);
    }

    #[test]
    fn series_points_window() {
        let mut h = History::new(u64::MAX);
        for i in 1..=10u64 {
            h.record(i * 1_000, [("a", insider_core::Value::ok(i as f64))]);
        }
        let view = GraphView {
            shown_ns: 10_000,
            ns_per_pixel: 100,
            multiplier: 4,
            ..GraphView::default()
        };
        // 30 px × 100 ns = 3000 ns visible → points 7..=10 plus one older
        let p = series_points(&h, "a", &view, 30.0);
        let ts: Vec<u64> = p.iter().map(|p| p.timestamp_ns).collect();
        assert_eq!(ts, vec![6_000, 7_000, 8_000, 9_000, 10_000]);
        assert!(series_points(&h, "missing", &view, 30.0).is_empty());
    }

    #[test]
    fn graph_scrolls_by_source_rect_between_samples() {
        const NPP: u64 = 1_000_000;
        let theme = Theme::default();
        let mut gfx = Gfx::new(ImageManager::new(insider_kitty::graphics::Medium::Direct));
        let graph = |shown: u64, newest: u64| {
            let points: VecDeque<Point> = (0..=newest / (16 * NPP))
                .map(|k| Point::value(k * 16 * NPP, (k % 7) as f64 * 10.0))
                .collect();
            GraphData {
                series: vec![SeriesData {
                    label: "cpu".into(),
                    points,
                    range: AxisRange::PERCENT,
                    dashed: false,
                }],
                view: GraphView {
                    shown_ns: shown,
                    ns_per_pixel: NPP,
                    ..GraphView::default()
                },
            }
        };
        let frame = |g: GraphData| {
            let mut slots = Slots::new(true, Some((8, 16)));
            for (i, key) in ["a", "b"].iter().enumerate() {
                slots.push(ImageSlot {
                    key: (*key).into(),
                    area: Rect::new(0, 4 * i as u16, 40, 4),
                    render: Render::Graph(g.clone()),
                });
            }
            slots
        };
        let uploads = |s: &str| s.matches("a=t,").count();
        // newest sample at 1600 ms, the clock 16 px behind it
        let first = gfx.sync(&frame(graph(1584 * NPP, 1600 * NPP)), &theme);
        assert_eq!(uploads(&first), 2);
        assert!(first.contains("f=24"), "opaque graphs go as rgb");
        assert!(first.contains("o=z"), "direct uploads are compressed");
        let sc = gfx.scroll("a").unwrap();
        assert_eq!(sc.src_x, 0);
        assert!(sc.overscan_px >= 16);
        // 16 one-pixel clock steps up to the newest sample: placements only
        let mut last_x = 0;
        for step in 1..=16u64 {
            let out = gfx.sync(&frame(graph((1584 + step) * NPP, 1600 * NPP)), &theme);
            assert_eq!(uploads(&out), 0, "step {step}");
            assert!(out.len() < 200 * 2, "step {step}: {} bytes", out.len());
            assert_eq!(out.matches("a=p,").count(), 2);
            let x = gfx.scroll("a").unwrap().src_x;
            assert_eq!(x, step as u32);
            assert!(out.contains(&format!(",x={x},w=320,")), "{out:?}");
            assert!(x > last_x);
            last_x = x;
        }
        // the clock not moving costs nothing
        assert_eq!(gfx.sync(&frame(graph(1600 * NPP, 1600 * NPP)), &theme), "");
        // a new sample: exactly one upload per graph, source rect back at 0
        let out = gfx.sync(&frame(graph(1601 * NPP, 1616 * NPP)), &theme);
        assert_eq!(uploads(&out), 2);
        assert_eq!(gfx.scroll("b").unwrap().src_x, 0);
        assert!(!out.contains(",x="));
    }

    #[test]
    fn graph_reuploads_when_clock_outruns_overscan() {
        const NPP: u64 = 1_000_000;
        let theme = Theme::default();
        let mut gfx = Gfx::new(ImageManager::new(insider_kitty::graphics::Medium::Direct));
        let slots = |shown: u64| {
            let mut s = Slots::new(true, Some((8, 16)));
            s.push(ImageSlot {
                key: "g".into(),
                area: Rect::new(0, 0, 10, 2),
                render: Render::Graph(GraphData {
                    series: vec![],
                    view: GraphView {
                        shown_ns: shown,
                        ns_per_pixel: NPP,
                        ..GraphView::default()
                    },
                }),
            });
            s
        };
        gfx.sync(&slots(1000 * NPP), &theme);
        let over = gfx.scroll("g").unwrap().overscan_px;
        let within = gfx.sync(&slots(1000 * NPP + u64::from(over) * NPP), &theme);
        assert_eq!(within.matches("a=t,").count(), 0);
        let past = gfx.sync(&slots(1000 * NPP + u64::from(over + 1) * NPP), &theme);
        assert_eq!(past.matches("a=t,").count(), 1);
    }

    #[test]
    fn fallback_graph_survives_bad_ranges() {
        let theme = Theme::default();
        let g = GraphData {
            series: vec![SeriesData {
                label: "x".into(),
                points: VecDeque::from([Point::value(1, 5.0), Point::value(2, f64::NAN), Point::value(3, 7.0)]),
                range: AxisRange {
                    min: f64::NAN,
                    max: 1.0,
                },
                dashed: false,
            }],
            view: GraphView {
                shown_ns: 3,
                ns_per_pixel: 1,
                ..GraphView::default()
            },
        };
        let inverted = GraphData {
            series: vec![SeriesData {
                range: AxisRange { min: 10.0, max: 0.0 },
                ..g.series[0].clone()
            }],
            ..g.clone()
        };
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 5)).unwrap();
        for data in [g, inverted] {
            t.draw(|f| draw_fallback_graph(f, f.area(), &data, 20.0, &theme))
                .unwrap();
        }
    }

    #[test]
    fn fallback_graph_outside_the_buffer_is_clipped() {
        let theme = Theme::default();
        let g = GraphData {
            series: vec![SeriesData {
                label: "x".into(),
                points: VecDeque::from([Point::value(1, 5.0), Point::value(3, 70.0)]),
                range: AxisRange::PERCENT,
                dashed: false,
            }],
            view: GraphView {
                shown_ns: 3,
                ns_per_pixel: 1,
                ..GraphView::default()
            },
        };
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 5)).unwrap();
        // reaches past the bottom and right edges, and one entirely outside
        for area in [Rect::new(2, 3, 30, 6), Rect::new(25, 9, 4, 4)] {
            t.draw(|f| draw_fallback_graph(f, area, &g, 30.0, &theme)).unwrap();
        }
    }

    #[test]
    fn fallback_meter_cells() {
        let line = fallback_meter(Some(50.0), 10, &Theme::default());
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "▮▮▮▮▮▯▯▯▯▯");
        let none: String = fallback_meter(None, 3, &Theme::default())
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(none, "▯▯▯");
    }
}
