//! Pixel graphics slots: widgets register images during a draw; afterwards they are rasterised,
//! uploaded under a stable kitty image id per key and placed. Without kitty graphics the same
//! widgets draw ratatui fallbacks (braille graphs, `▮`/`▯` meters).

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};

use insider_core::History;
use insider_core::history::Point;
use insider_kitty::graphics::{self, Delete, ImageManager, Place};
use insider_render::path::throughput_range;
use insider_render::{AxisRange, GraphSpec, MeterSpec, Orientation, SeriesSpec, TimeMap};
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
    /// Hash of every input that changes the pixels, including the pixel size.
    pub fn fingerprint(&self, px: (u32, u32)) -> u64 {
        let mut h = DefaultHasher::new();
        px.hash(&mut h);
        match &self.render {
            Render::Graph(g) => {
                0u8.hash(&mut h);
                let v = &g.view;
                (
                    v.shown_ns,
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
                    s.points.len().hash(&mut h);
                    for p in &s.points {
                        (p.timestamp_ns, p.has_value, p.brk).hash(&mut h);
                        hash_f64(&mut h, p.value);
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

/// Owns the kitty image ids and produces the escape output after each draw.
#[derive(Debug)]
pub struct Gfx {
    manager: ImageManager,
    placed: HashMap<String, Placed>,
    replace_all: bool,
}

impl Gfx {
    pub fn new(manager: ImageManager) -> Self {
        Self {
            manager,
            placed: HashMap::new(),
            replace_all: false,
        }
    }

    /// After a resize or full clear the terminal dropped placements: place everything again.
    pub fn invalidate_placements(&mut self) {
        self.replace_all = true;
    }

    /// Escape output that brings the screen in line with `slots` and `palette`.
    pub fn sync(&mut self, slots: &Slots, theme: &Theme) -> String {
        let mut out = String::new();
        let cell = match (slots.images, slots.cell_px) {
            (true, Some(c)) => c,
            _ => {
                out.push_str(&self.clear());
                return out;
            }
        };
        let px = |a: Rect| {
            (
                u32::from(a.width) * u32::from(cell.0),
                u32::from(a.height) * u32::from(cell.1),
            )
        };
        let next: Vec<(String, u64, Rect)> = slots
            .items
            .iter()
            .filter(|s| s.area.width > 0 && s.area.height > 0)
            .map(|s| (s.key.clone(), s.fingerprint(px(s.area)), s.area))
            .collect();
        let plan = diff(&self.placed, &next, self.replace_all);
        self.replace_all = false;
        for key in &plan.delete {
            if let Some(p) = self.placed.remove(key) {
                out.push_str(&self.manager.remove(p.id));
            }
        }
        for key in &plan.upload {
            let Some(slot) = slots.items.iter().find(|s| &s.key == key) else {
                continue;
            };
            let (w, h) = px(slot.area);
            let img = rasterize(&slot.render, theme, w, h, slots.scale());
            let id = match self.placed.get(key) {
                Some(p) => p.id,
                None => self.manager.alloc(),
            };
            out.push_str(&self.manager.upload(id, img.width, img.height, &img.data, None));
            let hash = next.iter().find(|n| &n.0 == key).map_or(0, |n| n.1);
            self.placed.insert(
                key.clone(),
                Placed {
                    id,
                    hash,
                    area: slot.area,
                },
            );
        }
        for key in &plan.place {
            let Some(p) = self.placed.get_mut(key) else {
                continue;
            };
            if let Some(slot) = slots.items.iter().find(|s| &s.key == key) {
                p.area = slot.area;
            }
            let place = Place {
                placement: 1,
                cols: p.area.width,
                rows: p.area.height,
                z: IMAGE_Z,
                no_cursor_move: true,
                ..Place::default()
            };
            out.push_str(&format!("\x1b[{};{}H", p.area.y + 1, p.area.x + 1));
            out.push_str(&graphics::place(p.id, &place));
        }
        out
    }

    /// Deletes every image this layer owns.
    pub fn clear(&mut self) -> String {
        self.placed.clear();
        self.manager.clear()
    }

    pub fn delete_all() -> String {
        graphics::delete(Delete::All { free: true })
    }
}

fn rasterize(render: &Render, theme: &Theme, w: u32, h: u32, scale: f32) -> insider_render::RgbaImage {
    match render {
        Render::Graph(g) => {
            let mut spec = GraphSpec::new(g.view.shown_ns, g.view.ns_per_pixel);
            spec.multiplier = g.view.multiplier;
            spec.smooth = g.view.smooth;
            spec.bloom = g.view.bloom;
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
        Render::Meter(m) => {
            let spec = MeterSpec {
                value_pct: m.value_pct,
                orientation: Orientation::Horizontal,
                bloom: m.bloom,
                ..MeterSpec::default()
            };
            render_meter(&spec, &theme.palette, w, h, scale)
        }
    }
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
    let range = data.series.first().map_or(AxisRange::PERCENT, |s| s.range);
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
                let y = p.value.clamp(s.range.min, s.range.max);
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
    canvas.render(area, f.buffer_mut());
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
