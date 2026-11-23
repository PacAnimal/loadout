//! Pixel graphics slots: widgets register images during a draw; afterwards they are rasterised,
//! uploaded under a stable kitty image id per key and placed. Without kitty graphics the same
//! widgets draw ratatui fallbacks (braille graphs, `▮`/`▯` meters).

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use loadout_core::History;
use loadout_core::history::Point;
use loadout_kitty::graphics::{self, Delete, Format, ImageManager, Medium, Place};
use loadout_render::path::{series_tail_weight, tail_steps, throughput_range};
use loadout_render::{AxisRange, GraphSpec, MeterSpec, Orientation, RgbaImage, SeriesSpec, TimeMap};
use loadout_render::{render_graph, render_meter, timex};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::canvas::{Canvas, Line as CanvasLine};
use ratatui::widgets::{Paragraph, Widget};

use crate::odometer::Profile;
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
    /// time over which a new sample's bend settles (loadout_render::path::tail_weight); 0: at once
    pub tail_ease_ns: u64,
    pub bloom: f32,
    /// secondary series drawn filled down to the floor, in the ramp's deeper colour
    pub filled_secondary: bool,
    pub color_keyed: bool,
}

impl Default for GraphView {
    fn default() -> Self {
        Self {
            shown_ns: 0,
            ns_per_pixel: 500_000_000 / 16,
            multiplier: 4,
            smooth: true,
            tail_ease_ns: 0,
            bloom: 0.6,
            filled_secondary: false,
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
    /// filled down to the floor ([`GraphView::filled_secondary`])
    pub filled: bool,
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
    pub fn fingerprint(&self, px: (u32, u32), scale: f32) -> u64 {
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
                    v.filled_secondary,
                    v.color_keyed,
                )
                    .hash(&mut h);
                v.bloom.to_bits().hash(&mut h);
                for s in &g.series {
                    s.filled.hash(&mut h);
                    hash_f64(&mut h, s.range.min);
                    hash_f64(&mut h, s.range.max);
                    // a settling bend redraws while it moves, as often as it moves by half a pixel
                    if v.tail_ease_ns > 0 && v.smooth {
                        let tail = series_tail_weight(&s.points, v.shown_ns, v.tail_ease_ns);
                        let px_per_ns = f64::from(scale) / v.ns_per_pixel.max(1) as f64;
                        let steps = tail_steps(&s.points, s.range, f64::from(px.1), px_per_ns);
                        if steps > 1 {
                            ((tail * f64::from(steps)).round() as u32).hash(&mut h);
                        }
                    }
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
                // only what the image shows: a sub-segment move of a counting meter uploads nothing
                meter_lit(m, px, scale).hash(&mut h);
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
    /// eased value axes; the app moves its persistent set in for a draw and back out after
    pub scales: GraphScales,
    /// shortest time between two shown images of a scrolling graph ([`scroll_step_due`]); `None`:
    /// every visible step (settings `graphScrollMode`)
    pub step_interval: Option<Duration>,
}

/// Time constant of the value-axis ease.
pub const SCALE_TAU_S: f64 = 0.5;
/// An axis end within this share of the target span snaps to it.
const SCALE_SNAP: f64 = 0.001;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Scale {
    shown: AxisRange,
    target: AxisRange,
    touched: bool,
}

/// Shown value axis per graph key, chasing the target range (`throughput_range`, the memory window)
/// with `1 - e^(-dt/τ)` on the engine clock instead of jumping when the peak changes. A graph's
/// first draw snaps, so nothing grows in from zero.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphScales {
    items: HashMap<String, Scale>,
    last_ns: Option<u64>,
    dt: f64,
}

impl GraphScales {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a draw at engine time `now_ns`.
    pub fn begin_frame(&mut self, now_ns: u64) {
        self.dt = self.last_ns.map_or(0.0, |l| now_ns.saturating_sub(l) as f64 / 1e9);
        self.last_ns = Some(now_ns);
        for s in self.items.values_mut() {
            s.touched = false;
        }
    }

    /// Forgets graphs not drawn this frame; they snap when they come back.
    pub fn end_frame(&mut self) {
        self.items.retain(|_, s| s.touched);
    }

    /// The axis to draw for `key` this frame, given the `target` and the plot height in px
    /// (device px for images, braille dots for the fallback). A non-finite target is drawn as is
    /// but never tracked, so it cannot keep the app animating.
    pub fn follow(&mut self, key: &str, target: AxisRange, plot_px: f64) -> AxisRange {
        if !(target.min.is_finite() && target.max.is_finite()) {
            self.items.remove(key);
            return target;
        }
        let dt = self.dt;
        let Some(s) = self.items.get_mut(key) else {
            self.items.insert(
                key.to_string(),
                Scale {
                    shown: target,
                    target,
                    touched: true,
                },
            );
            return target;
        };
        let k = 1.0 - (-dt / SCALE_TAU_S).exp();
        let span = (target.max - target.min).abs().max(f64::MIN_POSITIVE);
        // under half a pixel of the plot is invisible, and every eased step re-rasterises
        let half_px = if plot_px > 0.0 { span / plot_px / 2.0 } else { 0.0 };
        let tol = (SCALE_SNAP * span).max(half_px);
        let ease = |shown: f64, to: f64| {
            let next = shown + (to - shown) * k;
            if (to - next).abs() <= tol || !next.is_finite() {
                to
            } else {
                next
            }
        };
        s.shown = AxisRange::new(ease(s.shown.min, target.min), ease(s.shown.max, target.max));
        s.target = target;
        s.touched = true;
        s.shown
    }

    /// Some axis has not reached its target yet.
    pub fn is_moving(&self) -> bool {
        self.items.values().any(|s| s.shown != s.target)
    }

    /// The axis drawn for `key` in the last frame.
    pub fn shown(&self, key: &str) -> Option<AxisRange> {
        self.items.get(key).map(|s| s.shown)
    }

    /// The target axis `key` chases.
    pub fn target(&self, key: &str) -> Option<AxisRange> {
        self.items.get(key).map(|s| s.target)
    }
}

impl Slots {
    pub fn new(images: bool, cell_px: Option<(u16, u16)>) -> Self {
        Self {
            images: images && cell_px.is_some(),
            cell_px,
            items: Vec::new(),
            scales: GraphScales::default(),
            step_interval: None,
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
/// How a graph raster maps to the graph clock: it was drawn with `shown0` at the plot's right edge and
/// `overscan_px` extra pixels for newer times, and is warped ([`source_columns`]) to follow the clock.
#[derive(Clone, Debug, PartialEq)]
pub struct Scroll {
    pub shown0: u64,
    pub ns_per_pixel: u64,
    pub overscan_px: u32,
    /// plot width in device px (the visible source width)
    pub plot_px: u32,
    /// clock steps (device px) the raster follows before it must be redrawn: the overscan, since no
    /// column's source moves further right than the clock
    pub reach: u32,
}

impl Scroll {
    /// Clock steps (device px) since `shown0`, fractional; `None` when the image does not cover `shown`.
    pub fn offset(&self, shown: u64, scale: f32) -> Option<f64> {
        if shown < self.shown0 || self.ns_per_pixel == 0 {
            return None;
        }
        let dip = (shown - self.shown0) as f64 / self.ns_per_pixel as f64;
        let px = dip * f64::from(scale);
        (px <= f64::from(self.reach)).then_some(px)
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

/// Hash of the palette; part of every slot hash, so a theme change re-rasterises.
pub fn theme_hash(theme: &Theme) -> u64 {
    let mut h = DefaultHasher::new();
    format!("{:?}", theme.palette).hash(&mut h);
    h.finish()
}

/// Device px of a cell rect.
pub fn slot_px(area: Rect, cell: (u16, u16)) -> (u32, u32) {
    (
        u32::from(area.width) * u32::from(cell.0),
        u32::from(area.height) * u32::from(cell.1),
    )
}

/// Slots worth an image: non-empty areas.
pub fn visible_slots(slots: &Slots) -> Vec<&ImageSlot> {
    slots
        .items
        .iter()
        .filter(|s| s.area.width > 0 && s.area.height > 0)
        .collect()
}

/// The image of a graph still covers the graph clock: same scale and `shown` within its reach.
pub fn scroll_covers(scroll: Option<&Scroll>, slot: &ImageSlot, scale: f32) -> bool {
    match &slot.render {
        Render::Graph(g) => scroll
            .is_some_and(|sc| sc.ns_per_pixel == g.view.ns_per_pixel && sc.offset(g.view.shown_ns, scale).is_some()),
        Render::Meter(_) => true,
    }
}

/// Rasterises one slot at `w`×`h` device px. A graph gets its overscan and the [`Scroll`] that
/// maps it to the graph clock; a meter is drawn at its size.
pub fn rasterize_slot(slot: &ImageSlot, theme: &Theme, (w, h): (u32, u32), scale: f32) -> (RgbaImage, Option<Scroll>) {
    match &slot.render {
        Render::Graph(g) => {
            let over = overscan_px(g, w, scale);
            let img = rasterize_graph(g, theme, w + over, h, scale, f64::from(over) / f64::from(scale));
            let sc = Scroll {
                shown0: g.view.shown_ns,
                ns_per_pixel: g.view.ns_per_pixel,
                overscan_px: over,
                plot_px: w,
                reach: over,
            };
            (img, Some(sc))
        }
        Render::Meter(m) => (rasterize_meter(m, theme, w, h, scale), None),
    }
}

/// How a warped graph follows the clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    /// whole device pixels, the nearest to the clock: the terminal,
    /// where every step is an upload
    Whole,
    /// exactly, between pixels too: the GUI, which presents at vsync and blends the warp in
    /// linear light, so strokes keep their brightness and no step beats against the frame rate
    Exact,
}

/// Clock steps of a graph image at the current `shown`; the reach once it ran out.
pub fn scroll_steps(sc: &Scroll, g: &GraphData, scale: f32, motion: Motion) -> f64 {
    let steps = sc.offset(g.view.shown_ns, scale).unwrap_or(f64::from(sc.reach));
    match motion {
        Motion::Whole => steps.round(),
        Motion::Exact => steps,
    }
}

/// Fractional source x (device px) of every destination column of a slot, for a front end that
/// samples the raster itself. A graph follows the clock exactly: column x shows the raster at
/// `x + source_shift(x, steps)` of its time map, so compressed history has no seams, as if the
/// geometry were recomputed per paint. A meter is 1:1.
pub fn source_columns(
    slot: &ImageSlot,
    img: &RgbaImage,
    scroll: Option<&Scroll>,
    scale: f32,
    motion: Motion,
) -> Vec<f32> {
    match (&slot.render, scroll) {
        (Render::Graph(g), Some(sc)) => {
            let steps = scroll_steps(sc, g, scale, motion);
            let map = TimeMap::new(g.view.multiplier);
            let w = f64::from(sc.plot_px);
            (0..sc.plot_px)
                .map(|x| {
                    let x = f64::from(x);
                    (x + map.source_shift(x + 0.5, w, steps)) as f32
                })
                .collect()
        }
        _ => (0..img.width).map(|x| x as f32).collect(),
    }
}

/// Pixel of `img` at fractional column `sx` of row `y`: the two neighbouring columns mixed linearly
/// in linear light (premultiplied alpha, so a transparent neighbour adds no colour). `None` outside
/// the image.
#[cfg(test)]
pub fn sample_column(img: &RgbaImage, sx: f32, y: u32) -> Option<[u8; 4]> {
    if !(sx.is_finite() && sx >= 0.0) {
        return None;
    }
    let x0 = sx.floor() as u32;
    // the 8-bit weight a [`ColumnMap`] keeps
    let t = ((sx - x0 as f32) * 256.0).round() / 256.0;
    let a = img.pixel(x0, y)?;
    if t < 1.0 / 512.0 {
        return Some(a);
    }
    let b = img.pixel(x0 + 1, y).unwrap_or(a);
    let (wa, wb) = (f32::from(a[3]) * (1.0 - t), f32::from(b[3]) * t);
    let alpha = wa + wb;
    if alpha <= 0.0 {
        return Some([0, 0, 0, 0]);
    }
    let lin = |v: u8| srgb_to_linear(f64::from(v) / 255.0) as f32;
    let c = |i: usize| {
        let l = (lin(a[i]) * wa + lin(b[i]) * wb) / alpha;
        (linear_to_srgb(f64::from(l)) * 255.0).round() as u8
    };
    Some([c(0), c(1), c(2), alpha.round().min(255.0) as u8])
}

#[derive(Debug)]
struct Cached {
    /// identity of this raster among the cache's ([`SlotImage::raster`])
    id: u64,
    hash: u64,
    image: RgbaImage,
    /// `image` as packed pixels, what the warp reads
    px: Vec<u32>,
    scroll: Option<Scroll>,
    /// source columns of the image last shown, and their map
    shown: Option<(Vec<f32>, ColumnMap)>,
    /// when that image was first shown ([`scroll_step_due`])
    shown_at: Option<Instant>,
}

/// Where each destination column of a warp reads: source column `x0` and the 8-bit weight of `x0 + 1`
/// (0 = exactly `x0`). Built once per clock step from [`source_columns`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnMap {
    pub x0: Vec<u32>,
    pub w1: Vec<u8>,
    /// runs of destination columns `[start, end)` that read consecutive source columns at one weight
    /// (the linear part of the time map): a whole-column run is a copy
    pub runs: Vec<(u32, u32)>,
}

impl ColumnMap {
    /// Columns past the image (or not finite) read as transparent: `x0 == u32::MAX`.
    pub fn new(src: &[f32], width: u32) -> Self {
        let mut x0 = Vec::with_capacity(src.len());
        let mut w1 = Vec::with_capacity(src.len());
        for &sx in src {
            if !(sx.is_finite() && sx >= 0.0) || sx.floor() as u32 >= width {
                x0.push(u32::MAX);
                w1.push(0);
                continue;
            }
            let i = sx.floor();
            let mut w = ((sx - i) * 256.0).round() as u32;
            let mut base = i as u32;
            // a weight that rounds to a whole column reads that column
            if w >= 256 {
                w = 0;
                base += 1;
            }
            if w > 0 && base + 1 >= width {
                w = 0;
            }
            if base >= width {
                x0.push(u32::MAX);
                w1.push(0);
                continue;
            }
            x0.push(base);
            w1.push(w.min(255) as u8);
        }
        let runs = Self::find_runs(&x0, &w1);
        Self { x0, w1, runs }
    }

    // stretches of at least 16 columns whose source steps by one column at a constant weight
    fn find_runs(x0: &[u32], w1: &[u8]) -> Vec<(u32, u32)> {
        let mut runs = Vec::new();
        let mut start = 0;
        for x in 1..=x0.len() {
            let continues = x < x0.len()
                && x0[x] != u32::MAX
                && x0[x - 1] != u32::MAX
                && x0[x] == x0[x - 1] + 1
                && w1[x] == w1[x - 1];
            if !continues {
                if x - start >= 16 {
                    runs.push((start as u32, x as u32));
                }
                start = x;
            }
        }
        runs
    }

    pub fn width(&self) -> u32 {
        self.x0.len() as u32
    }
}

/// rgba bytes as packed little-endian pixels (`a << 24 | b << 16 | g << 8 | r`), what a warp reads.
pub fn pack_pixels(img: &RgbaImage) -> Vec<u32> {
    img.data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| u32::from_le_bytes(*p))
        .collect()
}

/// Linear-light values the column warp mixes in: 0..`LINEAR_MAX`.
pub const LINEAR_MAX: usize = 4096;

/// sRGB byte → linear light (0..[`LINEAR_MAX`]) and back, as integer tables, so the CPU warp and the
/// GPU shader (which reads the same tables) mix identically.
pub struct LinearLut {
    pub to_linear: [u16; 256],
    pub to_srgb: [u8; LINEAR_MAX],
}

pub fn linear_lut() -> &'static LinearLut {
    static LUT: std::sync::LazyLock<LinearLut> = std::sync::LazyLock::new(|| {
        let top = (LINEAR_MAX - 1) as f64;
        LinearLut {
            to_linear: std::array::from_fn(|i| (srgb_to_linear(i as f64 / 255.0) * top).round() as u16),
            to_srgb: std::array::from_fn(|l| (linear_to_srgb(l as f64 / top) * 255.0).round() as u8),
        }
    });
    &LUT
}

fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(l: f64) -> f64 {
    if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

/// Packed pixel `a` blended toward `b` by `w`/256 in straight alpha and linear light, as
/// [`sample_column`] does, so a stroke split across two columns keeps its brightness; colours are
/// weighted by alpha where the alphas differ (stroke edges).
#[inline]
fn blend_packed(a: u32, b: u32, w: u32) -> u32 {
    if w == 0 || a == b {
        return a;
    }
    let (aa, ab) = (a >> 24, b >> 24);
    let (wa, wb, alpha) = if aa == ab {
        (256 - w, w, aa)
    } else {
        let (wa, wb) = (aa * (256 - w), ab * w);
        (wa, wb, ((wa + wb + 128) >> 8).min(255))
    };
    let sum = wa + wb;
    if sum == 0 {
        return 0;
    }
    let lut = linear_lut();
    let lin = |p: u32, s: u32| u32::from(lut.to_linear[((p >> s) & 0xff) as usize]);
    let ch = |s: u32| u32::from(lut.to_srgb[((lin(a, s) * wa + lin(b, s) * wb + sum / 2) / sum) as usize]);
    ch(0) | (ch(8) << 8) | (ch(16) << 16) | (alpha << 24)
}

/// Packed pixels of a `width`-wide raster warped by `map` into rgba bytes `out` (resized), row-major.
/// Returns whether every pixel is opaque (send as rgb).
pub fn warp_packed_into(px: &[u32], width: u32, map: &ColumnMap, out: &mut Vec<u8>) -> bool {
    let w = map.x0.len();
    let rows = if width == 0 { 0 } else { px.len() / width as usize };
    out.resize(w * rows * 4, 0);
    let mut alpha = 0xffu32;
    let mut prev: Option<&[u32]> = None;
    for (y, row) in px.chunks_exact(width.max(1) as usize).enumerate() {
        // most rows of a graph (ground, horizontal grid) repeat the one above: copy its warp
        if prev == Some(row) {
            out.copy_within((y - 1) * w * 4..y * w * 4, y * w * 4);
            continue;
        }
        prev = Some(row);
        let dst = &mut out[y * w * 4..(y + 1) * w * 4];
        alpha &= warp_row(row, map, dst.as_chunks_mut::<4>().0);
    }
    alpha == 0xff
}

/// One row warped by `map` into `dst`; returns the AND of the alphas written.
fn warp_row(row: &[u32], map: &ColumnMap, dst: &mut [[u8; 4]]) -> u32 {
    let mut alpha = 0xffu32;
    let mut x = 0usize;
    let columns = |dst: &mut [[u8; 4]], from: usize, to: usize, alpha: &mut u32| {
        for ((d, &x0), &w1) in dst[from..to].iter_mut().zip(&map.x0[from..to]).zip(&map.w1[from..to]) {
            let p = match x0 {
                u32::MAX => 0,
                _ => {
                    let i = x0 as usize;
                    blend_packed(row[i], if w1 == 0 { 0 } else { row[i + 1] }, u32::from(w1))
                }
            };
            *alpha &= p >> 24;
            *d = p.to_le_bytes();
        }
    };
    for &(start, end) in &map.runs {
        let (start, end) = (start as usize, end as usize);
        columns(dst, x, start, &mut alpha);
        let s0 = map.x0[start] as usize;
        let src = &row[s0..s0 + (end - start)];
        let w1 = u32::from(map.w1[start]);
        if w1 == 0 {
            for (d, &p) in dst[start..end].iter_mut().zip(src) {
                alpha &= p >> 24;
                *d = p.to_le_bytes();
            }
        } else {
            let next = &row[s0 + 1..s0 + 1 + (end - start)];
            for ((d, &a), &b) in dst[start..end].iter_mut().zip(src).zip(next) {
                let p = blend_packed(a, b, w1);
                alpha &= p >> 24;
                *d = p.to_le_bytes();
            }
        }
        x = end;
    }
    columns(dst, x, dst.len(), &mut alpha);
    alpha
}

/// The warp of a whole straight-rgba `img` by `map`, as an image.
#[cfg(test)]
pub fn warp_fast(img: &RgbaImage, map: &ColumnMap) -> RgbaImage {
    let mut data = Vec::new();
    warp_packed_into(&pack_pixels(img), img.width, map, &mut data);
    RgbaImage {
        width: map.width(),
        height: img.height,
        data,
    }
}

/// Largest distance (px) any column's source moved between two warps of the same raster; infinite
/// when they differ in width.
pub fn max_source_move(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return f32::INFINITY;
    }
    a.iter().zip(b).map(|(p, q)| (p - q).abs()).fold(0.0, f32::max)
}

/// A step whose sources all moved less than this since the last shown image is not shown: the
/// difference is not visible (the clock may tick twice per pixel step
pub const MIN_VISIBLE_MOVE_PX: f32 = 0.25;

/// `img` resampled so column x shows source column `src[x]` ([`source_columns`]): what both front
/// ends show of a graph between rasters. The float reference for [`warp_packed_into`].
#[cfg(test)]
pub fn warp_image(img: &RgbaImage, src: &[f32]) -> RgbaImage {
    let (w, h) = (src.len() as u32, img.height);
    let mut data = vec![0; w as usize * h as usize * 4];
    for y in 0..h {
        for (x, &sx) in src.iter().enumerate() {
            if let Some(p) = sample_column(img, sx, y) {
                let i = (y as usize * w as usize + x) * 4;
                data[i..i + 4].copy_from_slice(&p);
            }
        }
    }
    RgbaImage {
        width: w,
        height: h,
        data,
    }
}

/// One slot image ready to draw: the slot's cell rect, the raster as packed pixels
/// ([`pack_pixels`]) and where each destination column reads it ([`ColumnMap`]).
#[derive(Clone, Copy, Debug)]
pub struct SlotImage<'a> {
    pub area: Rect,
    /// identity of the raster `px` holds: a new raster gets a new one, so a renderer that keeps the
    /// raster in a texture knows when to upload it again
    pub raster: u64,
    /// raster width in px; `px.len() / width` rows
    pub width: u32,
    pub px: &'a [u32],
    pub map: &'a ColumnMap,
}

impl SlotImage<'_> {
    pub fn height(&self) -> u32 {
        if self.width == 0 {
            0
        } else {
            (self.px.len() / self.width as usize) as u32
        }
    }

    /// Straight rgba at device (x, y) from the slot's left top edge; `None` where nothing is shown.
    pub fn sample(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        let x0 = *self.map.x0.get(x as usize)?;
        if x0 == u32::MAX || y >= self.height() {
            return None;
        }
        let row = &self.px[y as usize * self.width as usize..(y as usize + 1) * self.width as usize];
        let w1 = u32::from(self.map.w1[x as usize]);
        let b = if w1 == 0 { 0 } else { row[x0 as usize + 1] };
        Some(blend_packed(row[x0 as usize], b, w1).to_le_bytes())
    }

    /// Draws the image over `canvas` (`0x00RRGGBB`, `stride` px per row) with its top left at `origin`
    /// device px, alpha over what is there; at most `cols` × `rows` px, clipped to the canvas.
    pub fn draw_over(&self, canvas: &mut [u32], stride: usize, origin: (i64, i64), (cols, rows): (u32, u32)) {
        let rows = rows.min(self.height()) as usize;
        let width = self.width as usize;
        let skip = (-origin.0).max(0) as usize;
        let x_start = origin.0.max(0) as usize;
        if x_start >= stride {
            return;
        }
        let n = (cols as usize)
            .min(self.map.x0.len())
            .saturating_sub(skip)
            .min(stride - x_start);
        let mut prev: Option<&[u32]> = None;
        let mut warped = vec![[0u8; 4]; self.map.x0.len()];
        for y in 0..rows {
            let cy = origin.1 + y as i64;
            if cy < 0 {
                continue;
            }
            let base = cy as usize * stride + x_start;
            let Some(dst) = canvas.get_mut(base..base + n) else {
                break;
            };
            let row = &self.px[y * width..(y + 1) * width];
            // the warped row, reused while rows repeat (ground, horizontal grid)
            if prev != Some(row) {
                prev = Some(row);
                warp_row(row, self.map, warped.as_mut_slice());
            }
            for (d, p) in dst.iter_mut().zip(&warped[skip..skip + n]) {
                *d = over(*d, u32::from_le_bytes(*p));
            }
        }
    }
}

/// Straight packed pixel `p` alpha over canvas pixel `d` (`0x00RRGGBB`), two channels per multiply,
/// branch-free so it vectorises; exact for opaque and transparent `p`, within 1 elsewhere.
#[inline]
fn over(d: u32, p: u32) -> u32 {
    let a = p >> 24;
    // weights out of 256: a + (a >> 7) maps 255 to 256 so an opaque pixel replaces exactly
    let wa = a + (a >> 7);
    let wd = 256 - wa;
    // canvas red/blue into the pixel's order (red low, blue at bit 16)
    let d_rb = ((d >> 16) & 0xff) | ((d & 0xff) << 16);
    let rb = (((p & 0x00ff_00ff) * wa + d_rb * wd + 0x0080_0080) >> 8) & 0x00ff_00ff;
    let g = ((((p >> 8) & 0xff) * wa + ((d >> 8) & 0xff) * wd + 0x80) >> 8) & 0xff;
    ((rb & 0xff) << 16) | (g << 8) | (rb >> 16)
}

/// A straight image and its source columns as an owned [`SlotImage`] source, for tests.
#[cfg(test)]
#[derive(Clone, Debug)]
pub struct OwnedSlotImage {
    pub area: Rect,
    pub width: u32,
    pub px: Vec<u32>,
    pub map: ColumnMap,
}

#[cfg(test)]
impl OwnedSlotImage {
    pub fn new(area: Rect, image: &RgbaImage, src: &[f32]) -> Self {
        Self {
            area,
            width: image.width,
            px: pack_pixels(image),
            map: ColumnMap::new(src, image.width),
        }
    }

    pub fn as_slot(&self) -> SlotImage<'_> {
        SlotImage {
            area: self.area,
            raster: self.px.as_ptr() as u64 ^ self.px.len() as u64,
            width: self.width,
            px: &self.px,
            map: &self.map,
        }
    }
}

/// Rasterised slot images for a front end that blits pixels itself (the GUI). Same rasters, cache
/// keys and scroll offsets as [`Gfx`], without the kitty protocol.
#[derive(Debug, Default)]
pub struct Rasters {
    cache: HashMap<String, Cached>,
    /// slots of the last sync, in order, and whether each showed a new image
    order: Vec<(Rect, String, bool)>,
    /// some graph holds a visible step for the scroll cap: paint again soon
    behind: bool,
    /// ignore [`Slots::step_interval`]: a renderer that warps on the GPU shows every visible step
    uncapped: bool,
    /// the last raster id handed out
    next_id: u64,
}

impl Rasters {
    pub fn new() -> Self {
        Self::default()
    }

    /// Shows every visible step, whatever the scroll cap ([`Slots::step_interval`]): for the GPU
    /// renderer, whose per-frame warp costs almost no CPU.
    pub fn set_uncapped(&mut self, uncapped: bool) {
        self.uncapped = uncapped;
    }

    /// [`Rasters::sync_at`] now.
    pub fn sync(&mut self, slots: &Slots, theme: &Theme, cell: (u16, u16)) -> bool {
        self.sync_at(slots, theme, cell, Instant::now())
    }

    /// Brings the cache in line with `slots` at `cell` device px per cell at time `now`. A graph keeps
    /// the image it showed until some column's source moved by [`MIN_VISIBLE_MOVE_PX`], and while
    /// [`Slots::step_interval`] has not passed since it was shown ([`scroll_step_due`]); returns
    /// whether anything shown changed (a new raster, a visible move, a slot added or gone).
    pub fn sync_at(&mut self, slots: &Slots, theme: &Theme, cell: (u16, u16), now: Instant) -> bool {
        self.behind = false;
        let before: Vec<(Rect, String)> = self.order.drain(..).map(|(a, k, _)| (a, k)).collect();
        if !slots.images {
            self.cache.clear();
            return !before.is_empty();
        }
        let th = theme_hash(theme);
        let scale = slots.scale();
        let items = visible_slots(slots);
        self.cache.retain(|k, _| items.iter().any(|s| &s.key == k));
        for slot in items {
            let px = slot_px(slot.area, cell);
            let hash = slot.fingerprint(px, scale) ^ th;
            let fresh = self
                .cache
                .get(&slot.key)
                .is_some_and(|c| c.hash == hash && scroll_covers(c.scroll.as_ref(), slot, scale));
            if !fresh {
                let (image, scroll) = rasterize_slot(slot, theme, px, scale);
                let px = pack_pixels(&image);
                self.next_id += 1;
                self.cache.insert(
                    slot.key.clone(),
                    Cached {
                        id: self.next_id,
                        hash,
                        image,
                        px,
                        scroll,
                        shown: None,
                        shown_at: None,
                    },
                );
            }
            if let Some(c) = self.cache.get_mut(&slot.key) {
                let src = source_columns(slot, &c.image, c.scroll.as_ref(), scale, Motion::Exact);
                let moved = c
                    .shown
                    .as_ref()
                    .is_none_or(|(old, _)| max_source_move(old, &src) >= MIN_VISIBLE_MOVE_PX);
                let cap = if self.uncapped { None } else { slots.step_interval };
                let held = moved && c.shown.is_some() && !scroll_step_due(now, c.shown_at, cap);
                self.behind |= held;
                let moved = moved && !held;
                if moved {
                    let map = ColumnMap::new(&src, c.image.width);
                    c.shown = Some((src, map));
                    c.shown_at = Some(now);
                }
                self.order.push((slot.area, slot.key.clone(), moved));
            }
        }
        let now: Vec<(Rect, String)> = self.order.iter().map(|(a, k, _)| (*a, k.clone())).collect();
        now != before || self.order.iter().any(|(_, _, moved)| *moved)
    }

    /// Some graph trails the clock because the scroll cap held its last visible step: paint again at
    /// the animation frame even if nothing else changed, so the step shows once the cap allows.
    pub fn needs_sync(&self) -> bool {
        self.behind
    }

    /// Images of the last [`Rasters::sync`], in slot order.
    pub fn images(&self) -> Vec<SlotImage<'_>> {
        self.order
            .iter()
            .filter_map(|(area, key, _)| {
                let c = self.cache.get(key)?;
                let (_, map) = c.shown.as_ref()?;
                Some(SlotImage {
                    area: *area,
                    raster: c.id,
                    width: c.image.width,
                    px: &c.px,
                    map,
                })
            })
            .collect()
    }
}

/// Most shared-memory objects of one image the terminal may have unread: warped uploads pause there.
pub const MAX_SHM_BACKLOG: usize = 2;
/// How long uploads of one image may stay paused on its backlog before the unread objects are given
/// up and the current image is sent: an object the terminal refused without opening is never read, and
/// nothing newer would arrive to prove it skipped.
pub const SHM_STALL: Duration = Duration::from_millis(500);

/// The shared-memory backlog of one warped graph, as [`shm_backlog`] finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backlog {
    /// room for another object
    Free,
    /// full for less than [`SHM_STALL`]: uploads wait
    Wait,
    /// full for [`SHM_STALL`]: every unread object was unlinked, the newest included, so the current
    /// image must be sent now (whether or not the clock moved) or the graph would stay blank
    Abandoned,
}

/// The backlog of graph `key` (image `id`) at `now`. Full since `stalled[key]` for [`SHM_STALL`], it is
/// abandoned: the objects of one id never exceed the bound and a graph can never stall for good. Only
/// for a graph that sends its current image right after an `Abandoned` answer.
fn shm_backlog(
    manager: &mut ImageManager,
    stalled: &mut HashMap<String, Instant>,
    key: &str,
    id: u32,
    now: Instant,
) -> Backlog {
    if manager.outstanding_shm(id) < MAX_SHM_BACKLOG {
        stalled.remove(key);
        return Backlog::Free;
    }
    let since = *stalled.entry(key.to_string()).or_insert(now);
    if now.saturating_duration_since(since) < SHM_STALL {
        return Backlog::Wait;
    }
    manager.abandon_shm(id);
    stalled.remove(key);
    Backlog::Abandoned
}

/// A graph raster kept to warp each clock step: packed pixels, the source columns of the image last
/// sent (`None`: none yet) and a buffer the warp writes into.
#[derive(Debug)]
struct Warp {
    width: u32,
    px: Vec<u32>,
    shown: Option<Vec<f32>>,
    /// when the shown image went out ([`scroll_step_due`])
    shown_at: Option<Instant>,
    buf: Vec<u8>,
}

impl Warp {
    fn new(raster: &RgbaImage) -> Self {
        Self {
            width: raster.width,
            px: pack_pixels(raster),
            shown: None,
            shown_at: None,
            buf: Vec::new(),
        }
    }

    /// The image at source columns `src`, warped into the buffer; whether it is opaque.
    fn warp(&mut self, src: &[f32]) -> bool {
        warp_packed_into(&self.px, self.width, &ColumnMap::new(src, self.width), &mut self.buf)
    }

    fn height(&self) -> u32 {
        if self.width == 0 {
            0
        } else {
            (self.px.len() / self.width as usize) as u32
        }
    }
}

/// A direct upload per clock step waits this many times the last one's encode and write time.
pub const DIRECT_COST_FACTOR: u32 = 4;
/// Longest wait between direct per-step uploads, however slow the last one was.
pub const DIRECT_MAX_INTERVAL: Duration = Duration::from_millis(250);

/// Shortest time between two direct (base64) uploads of warped graphs after one that took `cost`
/// to encode and write: [`DIRECT_COST_FACTOR`] × cost, at least the animation frame and at most
/// [`DIRECT_MAX_INTERVAL`], so a slow link or encode can't swamp the terminal.
pub fn direct_interval(cost: Duration) -> Duration {
    (cost * DIRECT_COST_FACTOR).clamp(crate::app::ANIMATION_FRAME, DIRECT_MAX_INTERVAL)
}

/// A scrolling graph whose image was last shown at `last` may show a new clock step at `now`: always
/// without a cap (`interval` `None`) or a shown image, else once `interval` has passed. A held step is
/// not lost: the graph trails the clock and the latest step goes out at the next sync past the
/// interval, still an exact warp. A new raster (a new sample) is not held.
pub fn scroll_step_due(now: Instant, last: Option<Instant>, interval: Option<Duration>) -> bool {
    match (last, interval) {
        (Some(t), Some(i)) => now.saturating_duration_since(t) >= i,
        _ => true,
    }
}

/// A direct per-step upload may go out at `now` after the last one at `last` that cost `cost`.
pub fn direct_step_due(now: Instant, last: Option<Instant>, cost: Duration) -> bool {
    last.is_none_or(|t| now.saturating_duration_since(t) >= direct_interval(cost))
}

/// When direct uploads last went out and what they cost; times come from the caller. One budget for
/// all graphs: the measured cost is the whole write, so every graph of a due sync goes out together.
#[derive(Debug, Default)]
struct DirectBudget {
    now: Option<Instant>,
    last: Option<Instant>,
    cost: Duration,
    /// per-step direct uploads may go out in the current sync
    due: bool,
    /// a direct graph upload went out in the current sync; its cost arrives with `after_write`
    sent: bool,
}

impl DirectBudget {
    fn begin(&mut self, now: Instant) {
        self.now = Some(now);
        self.due = direct_step_due(now, self.last, self.cost);
    }
}

/// Warps `warp` to source columns `src` and sends it as image `id`: over shared memory when `shm`, else
/// (or when that fails) direct if `direct_ok`. `None` when nothing went out; on success the columns
/// are the ones shown.
fn send_warped(
    manager: &mut ImageManager,
    budget: &mut DirectBudget,
    id: u32,
    warp: &mut Warp,
    src: Vec<f32>,
    (shm, direct_ok): (bool, bool),
) -> Option<String> {
    let opaque = warp.warp(&src);
    let (w, h) = (src.len() as u32, warp.height());
    let format = if opaque { Format::Rgb } else { Format::Rgba };
    let esc = match shm.then(|| manager.upload_shm(id, w, h, &warp.buf, format, None)) {
        Some(Ok(esc)) => esc,
        _ if direct_ok => {
            budget.sent = true;
            budget.last = budget.now;
            manager.upload_direct(id, w, h, &warp.buf, format, None)
        }
        _ => return None,
    };
    warp.shown = Some(src);
    Some(esc)
}

/// Placement 1 of an image covering `area` exactly.
fn whole_place(area: Rect) -> Place {
    Place {
        placement: 1,
        cols: area.width,
        rows: area.height,
        z: IMAGE_Z,
        no_cursor_move: true,
        ..Place::default()
    }
}

/// Owns the kitty image ids and produces the escape output after each draw.
#[derive(Debug)]
pub struct Gfx {
    manager: ImageManager,
    placed: HashMap<String, Placed>,
    scroll: HashMap<String, Scroll>,
    /// graph rasters kept to warp each clock step
    warp: HashMap<String, Warp>,
    /// warped graphs whose shown image trails the clock: uploads paused for a shared-memory backlog
    /// or the direct rate limit
    behind: HashSet<String>,
    /// when each graph's shared-memory backlog filled ([`SHM_STALL`])
    stalled: HashMap<String, Instant>,
    direct: DirectBudget,
    replace_all: bool,
    theme_hash: u64,
}

impl Gfx {
    pub fn new(manager: ImageManager) -> Self {
        Self {
            manager,
            placed: HashMap::new(),
            scroll: HashMap::new(),
            warp: HashMap::new(),
            behind: HashSet::new(),
            stalled: HashMap::new(),
            direct: DirectBudget::default(),
            replace_all: false,
            theme_hash: 0,
        }
    }

    /// After a resize or full clear the terminal dropped placements: place everything again.
    pub fn invalidate_placements(&mut self) {
        self.replace_all = true;
    }

    /// Clock steps of the image last shown for a graph: the source shift of its rightmost (1:1) column.
    #[cfg(test)]
    fn shown_steps(&self, key: &str) -> Option<f32> {
        let src = self.warp.get(key)?.shown.as_ref()?;
        let x = src.len().checked_sub(1)?;
        Some((src[x] - x as f32).round())
    }

    /// The image last uploaded for a warped graph.
    #[cfg(test)]
    fn warped(&self, key: &str, _slot: &ImageSlot, _scale: f32) -> Option<RgbaImage> {
        let w = self.warp.get(key)?;
        let width = w.shown.as_ref()?.len() as u32;
        Some(RgbaImage {
            width,
            height: w.height(),
            data: w.buf.clone(),
        })
    }

    /// Some warped graph trails the clock because its uploads paused (shared-memory backlog, direct
    /// rate limit): sync again soon (at the animation frame) even if nothing else changed, so it
    /// catches up. Kitty only: the GUI paints from [`Rasters`] and never uploads, so it never trails.
    pub fn needs_sync(&self) -> bool {
        !self.behind.is_empty()
    }

    /// Graph-clock state of an uploaded graph, for tests and diagnostics.
    pub fn scroll(&self, key: &str) -> Option<&Scroll> {
        self.scroll.get(key)
    }

    /// The time the escape output of the last sync took to encode and write, measured by the caller:
    /// it paces the next direct per-step uploads ([`direct_interval`]).
    pub fn after_write(&mut self, cost: Duration) {
        if std::mem::take(&mut self.direct.sent) {
            self.direct.cost = cost;
        }
    }

    /// [`Gfx::sync_at`] now.
    pub fn sync(&mut self, slots: &Slots, theme: &Theme) -> String {
        self.sync_at(slots, theme, Instant::now())
    }

    /// Escape output that brings the screen in line with `slots` and `theme` at time `now`.
    ///
    /// A graph is rasterised once per content change (a new sample, size, theme or view settings),
    /// with an overscan right of the plot reaching the newest point. Each graph is one placement of
    /// one image the size of its plot: the raster warped to the graph clock with the same column
    /// resample as the GUI ([`ColumnMap`], [`warp_packed_into`]), so compressed history
    ///  drifts slower than the 1:1 quarter without seams. Between
    /// rasters a new warped image goes out under the same id when the clock visibly moved: over shared
    /// memory every step (while the terminal keeps up, [`MAX_SHM_BACKLOG`], [`SHM_STALL`]), direct at
    /// most every [`direct_interval`]. Re-sent data deletes the image's placement in kitty, so every
    /// upload is placed again.
    pub fn sync_at(&mut self, slots: &Slots, theme: &Theme, now: Instant) -> String {
        let mut out = String::new();
        self.direct.begin(now);
        let cell = match (slots.images, slots.cell_px) {
            (true, Some(c)) => c,
            _ => {
                out.push_str(&self.clear());
                return out;
            }
        };
        let shm = self.manager.medium() == Medium::SharedMemory;
        let theme_hash = theme_hash(theme);
        let theme_changed = theme_hash != self.theme_hash;
        self.theme_hash = theme_hash;
        let scale = slots.scale();
        let px = |a: Rect| slot_px(a, cell);
        let items = visible_slots(slots);
        let next: Vec<(String, u64, Rect)> = items
            .iter()
            .map(|s| (s.key.clone(), s.fingerprint(px(s.area), scale) ^ theme_hash, s.area))
            .collect();
        let plan = diff(&self.placed, &next, self.replace_all || theme_changed);
        self.replace_all = false;
        for key in &plan.delete {
            if let Some(p) = self.placed.remove(key) {
                out.push_str(&self.manager.remove(p.id));
            }
            self.scroll.remove(key);
            self.warp.remove(key);
            self.behind.remove(key);
            self.stalled.remove(key);
        }
        let mut upload: HashSet<&str> = plan.upload.iter().map(String::as_str).collect();
        let mut place: HashSet<&str> = plan.place.iter().map(String::as_str).collect();
        for slot in &items {
            if !scroll_covers(self.scroll.get(&slot.key), slot, scale) {
                upload.insert(&slot.key);
            }
        }
        for (slot, (key, hash, area)) in items.iter().zip(&next) {
            if !upload.contains(key.as_str()) {
                continue;
            }
            let (raster, scroll) = rasterize_slot(slot, theme, px(*area), scale);
            let id = match self.placed.get(key) {
                Some(p) => p.id,
                None => self.manager.alloc(),
            };
            match (&slot.render, &scroll) {
                (Render::Graph(_), Some(sc)) => {
                    // a terminal that stopped reading gets no new object: the raster is kept and a
                    // later sync uploads it. Otherwise a new raster always goes out
                    let backlog =
                        shm && shm_backlog(&mut self.manager, &mut self.stalled, key, id, now) == Backlog::Wait;
                    let mut warp = Warp::new(&raster);
                    let sent = (!backlog)
                        .then(|| {
                            let src = source_columns(slot, &raster, Some(sc), scale, Motion::Whole);
                            send_warped(&mut self.manager, &mut self.direct, id, &mut warp, src, (shm, true))
                        })
                        .flatten();
                    match sent {
                        Some(esc) => {
                            out.push_str(&esc);
                            self.behind.remove(key);
                            warp.shown_at = Some(now);
                        }
                        None => {
                            self.behind.insert(key.clone());
                        }
                    }
                    self.warp.insert(key.clone(), warp);
                }
                _ => {
                    self.behind.remove(key);
                    self.warp.remove(key);
                    let format = if raster.is_opaque() { Format::Rgb } else { Format::Rgba };
                    out.push_str(
                        &self
                            .manager
                            .upload_as(id, raster.width, raster.height, &raster.data, format, None),
                    );
                }
            }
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
            let mut all = place.contains(key.as_str());
            if all {
                p.area = *area;
            }
            let id = p.id;
            if let (Render::Graph(_), Some(sc), Some(warp)) =
                (&slot.render, self.scroll.get(key), self.warp.get_mut(key))
            {
                let src = source_columns(slot, &RgbaImage::default(), Some(sc), scale, Motion::Whole);
                // only a visible change goes out: some column's source moved by a quarter pixel
                let moved = warp
                    .shown
                    .as_ref()
                    .is_none_or(|old| max_source_move(old, &src) >= MIN_VISIBLE_MOVE_PX);
                // a visible step too soon after the last shown image waits ([`scroll_step_due`]); it
                // trails the clock, so a later sync sends the step current then
                let held = moved && !scroll_step_due(now, warp.shown_at, slots.step_interval);
                let moved = moved && !held;
                // the backlog is checked only where an upload follows: an abandoned backlog (its newest
                // object unlinked too) is answered by sending the current image at once, past the
                // direct rate limit should shared memory fail. A graph that did not move keeps its
                // objects, and a meter's backlog is never abandoned: neither has a newer image to send
                let backlog = if shm && moved {
                    shm_backlog(&mut self.manager, &mut self.stalled, key, id, now)
                } else {
                    Backlog::Free
                };
                if moved {
                    // same id, new data. A terminal that falls behind (shared memory) or a direct upload
                    // too soon after the last one waits; a later sync catches up
                    let due = self.direct.due || backlog == Backlog::Abandoned;
                    let sent = (backlog != Backlog::Wait && (shm || due))
                        .then(|| send_warped(&mut self.manager, &mut self.direct, id, warp, src, (shm, due)))
                        .flatten();
                    match sent {
                        Some(esc) => {
                            out.push_str(&esc);
                            self.behind.remove(key);
                            warp.shown_at = Some(now);
                            // kitty deletes an image's placements when data is re-sent under its id
                            // (graphics protocol § Display images on screen: "re-transmitting image
                            // data for a specific id ... all its placements must be deleted"): place
                            // it again
                            all = true;
                        }
                        None => {
                            self.behind.insert(key.clone());
                        }
                    }
                } else if held {
                    self.behind.insert(key.clone());
                } else {
                    self.behind.remove(key);
                }
            }
            if all {
                out.push_str(&format!("\x1b[{};{}H", area.y + 1, area.x + 1));
                out.push_str(&graphics::place(id, &whole_place(*area)));
            }
        }
        out
    }

    /// Deletes every image this layer owns.
    pub fn clear(&mut self) -> String {
        self.warp.clear();
        self.behind.clear();
        self.stalled.clear();
        self.placed.clear();
        self.scroll.clear();
        self.manager.clear()
    }

    /// Shared-memory name still pending for image `id`.
    pub fn pending_shm(&self, id: u32) -> Option<&str> {
        self.manager.pending_shm(id)
    }

    /// Forwards a graphics reply; a refused shared-memory object is released once a newer one is read.
    pub fn on_reply(&mut self, reply: &loadout_kitty::input::GraphicsReply) -> bool {
        self.manager.on_reply(reply)
    }

    pub fn delete_all() -> String {
        graphics::delete(Delete::All { free: true })
    }
}

/// Opacity of a filled secondary series' area.
const SECONDARY_AREA: f32 = 0.3;

fn graph_spec<'a>(g: &'a GraphData, theme: &Theme, overscan: f64) -> GraphSpec<'a> {
    let mut spec = GraphSpec::new(g.view.shown_ns, g.view.ns_per_pixel);
    spec.multiplier = g.view.multiplier;
    spec.smooth = g.view.smooth;
    spec.tail_ease_ns = g.view.tail_ease_ns;
    spec.bloom = g.view.bloom;
    spec.overscan = overscan as f32;
    spec.series = g
        .series
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut ss = SeriesSpec::new(&s.points, s.range);
            if s.filled {
                // a deeper tone of the ramp than the main line, its area under it
                ss.color = Some(theme.palette.ramp[2]);
                ss.area = Some(SECONDARY_AREA);
            }
            if g.view.color_keyed {
                ss.color = Some(theme.palette.series[i % theme.palette.series.len()]);
            }
            ss
        })
        .collect();
    spec
}

fn rasterize_graph(g: &GraphData, theme: &Theme, w: u32, h: u32, scale: f32, overscan: f64) -> RgbaImage {
    render_graph(&graph_spec(g, theme, overscan), &theme.palette, w, h, scale)
}

fn meter_spec(m: &MeterData) -> MeterSpec<'static> {
    MeterSpec {
        value_pct: m.value_pct,
        orientation: Orientation::Horizontal,
        bloom: m.bloom,
        ..MeterSpec::default()
    }
}

/// Lit segments of a meter image of `px` device px.
fn meter_lit(m: &MeterData, px: (u32, u32), scale: f32) -> usize {
    let spec = meter_spec(m);
    let n = loadout_render::raster::meter_layout(&spec, px.0, px.1, scale).count;
    loadout_render::lit_count(m.value_pct, n)
}

fn rasterize_meter(m: &MeterData, theme: &Theme, w: u32, h: u32, scale: f32) -> RgbaImage {
    render_meter(&meter_spec(m), &theme.palette, w, h, scale)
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
                filled: i > 0 && view.filled_secondary,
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
        let (label_row, area) = graph_label_split(area, !self.label.is_empty());
        if let Some(row) = label_row {
            // the label is a caption on its own row above the graph, not a box over the image
            f.render_widget(Paragraph::new(Span::styled(self.label.clone(), theme.label())), row);
        }
        let mut data = self.data(history, view, slots.dip_width(area.width));
        if let Some(target) = data.series.first().map(|s| s.range) {
            let plot_px = match slots.cell_px.filter(|_| slots.images) {
                Some((_, ch)) => f64::from(area.height) * f64::from(ch),
                None => f64::from(area.height) * 4.0,
            };
            let shown = slots.scales.follow(&self.key, target, plot_px);
            for s in &mut data.series {
                s.range = shown;
            }
        }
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
        slots.push(ImageSlot {
            key: self.key.clone(),
            area,
            render: Render::Graph(data),
        });
    }
}

/// Fewest rows a labelled graph needs: the label row plus a graph of at least two rows.
pub const GRAPH_LABEL_MIN_ROWS: u16 = 3;

/// The label row (when there is a label and room for it) and the graph area below it.
fn graph_label_split(area: Rect, labelled: bool) -> (Option<Rect>, Rect) {
    if !labelled || area.height < GRAPH_LABEL_MIN_ROWS {
        // too small: drop the label rather than cover the graph
        return (None, area);
    }
    let row = Rect { height: 1, ..area };
    let graph = Rect {
        y: area.y + 1,
        height: area.height - 1,
        ..area
    };
    (Some(row), graph)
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

    /// `label` on the left, meter in the middle, value on the right of a one-row area. Bar and value
    /// count towards the reading through `gauges` under the widget's key.
    pub fn render(&self, f: &mut Frame, area: Rect, ctx: &mut crate::page::Ctx) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let (theme, bloom) = (ctx.theme, ctx.bloom);
        let value_pct = ctx.gauges.follow(&self.key, self.value_pct, &Profile::METER);
        let label_w = (self.label.chars().count() as u16 + 1).min(area.width / 3);
        let value = value_pct.map_or_else(
            || loadout_render::format::MISSING.to_string(),
            loadout_render::format::percent,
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
        if ctx.slots.images {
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
            f.render_widget(Paragraph::new(fallback_meter(value_pct, bar.width, theme)), bar);
        }
        ctx.slots.push(ImageSlot {
            key: self.key.clone(),
            area: bar,
            render: Render::Meter(MeterData { value_pct, bloom }),
        });
    }
}

/// `▮` lit along the palette ramp, `▯` unlit.
pub fn fallback_meter(value_pct: Option<f64>, cells: u16, theme: &Theme) -> Line<'static> {
    let n = usize::from(cells);
    let lit = loadout_render::lit_count(value_pct, n);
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

    /// Eases `key` from 0..1 to `to` in steps of `step_ns` for `total_ns`; returns every shown max.
    /// Eases `key` from 0..1 to `to` on a plot `px` high; returns every shown max.
    fn ease_on(to: f64, step_ns: u64, total_ns: u64, px: f64) -> Vec<f64> {
        let mut s = GraphScales::new();
        let mut now = 1_000_000_000;
        s.begin_frame(now);
        assert_eq!(
            s.follow("g", AxisRange::new(0.0, 1.0), px),
            AxisRange::new(0.0, 1.0),
            "first draw snaps"
        );
        s.end_frame();
        let mut out = Vec::new();
        let end = now + total_ns;
        while now < end {
            now = (now + step_ns).min(end);
            s.begin_frame(now);
            out.push(s.follow("g", AxisRange::new(0.0, to), px).max);
            s.end_frame();
        }
        out
    }

    /// Like [`ease_on`] on a plot so tall that only the relative snap applies.
    fn ease(to: f64, step_ns: u64, total_ns: u64) -> Vec<f64> {
        ease_on(to, step_ns, total_ns, 1e9)
    }

    #[test]
    fn graph_scale_eases_toward_the_target() {
        let shown = ease(100.0, 33_000_000, 10_000_000_000);
        assert!(
            shown[0] > 1.0 && shown[0] < 100.0,
            "moves but does not jump: {}",
            shown[0]
        );
        assert!(
            shown.windows(2).all(|w| w[1] >= w[0] && w[1] <= 100.0),
            "monotonic, never past it"
        );
        assert_eq!(*shown.last().unwrap(), 100.0, "converges and snaps");
        // one second: 1 - e^(-2) of the way
        let want = 1.0 + 99.0 * (1.0 - (-1.0 / SCALE_TAU_S).exp());
        let one = ease(100.0, 1_000_000_000, 1_000_000_000)[0];
        assert!((one - want).abs() < 1e-9, "{one} vs {want}");
        // frame-rate independent: 30 frames of a 30th of a second land where one 1 s step does
        let thirty = *ease(100.0, 1_000_000_000 / 30, 1_000_000_000).last().unwrap();
        assert!((thirty - one).abs() < 0.01, "{thirty} vs {one}");
        // and it shrinks the same way
        let down = ease(0.5, 33_000_000, 10_000_000_000);
        assert!(down.windows(2).all(|w| w[1] <= w[0]));
        assert_eq!(*down.last().unwrap(), 0.5);
    }

    #[test]
    fn graph_scale_snaps_first_draw_and_after_absence() {
        let mut s = GraphScales::new();
        s.begin_frame(0);
        s.follow("a", AxisRange::new(0.0, 10.0), 100.0);
        s.end_frame();
        assert!(!s.is_moving());
        s.begin_frame(33_000_000);
        let a = s.follow("a", AxisRange::new(0.0, 20.0), 100.0);
        assert!(a.max > 10.0 && a.max < 20.0 && s.is_moving());
        s.end_frame();
        // a graph not drawn for a frame is forgotten and snaps when it returns
        s.begin_frame(66_000_000);
        s.end_frame();
        assert_eq!(s.shown("a"), None);
        s.begin_frame(99_000_000);
        assert_eq!(s.follow("a", AxisRange::new(0.0, 50.0), 1e9), AxisRange::new(0.0, 50.0));
        // within 0.1 % snaps, however tall the plot
        s.begin_frame(132_000_000);
        assert_eq!(
            s.follow("a", AxisRange::new(0.0, 50.04), 1e9),
            AxisRange::new(0.0, 50.04)
        );
        assert!(!s.is_moving());
    }

    #[test]
    fn graph_scale_snaps_under_half_a_pixel() {
        let px = 100.0;
        let shown = ease_on(2.0, 33_000_000, 10_000_000_000, px);
        let snapped = shown.iter().position(|&v| v == 2.0).expect("snaps");
        // the step before the snap was more than half a pixel of the 0..2 span away, the snap less
        let half_px = 2.0 / px / 2.0;
        assert!(snapped > 0 && 2.0 - shown[snapped - 1] > half_px, "{shown:?}");
        let k = 1.0 - (-0.033 / SCALE_TAU_S).exp();
        assert!((2.0 - shown[snapped - 1]) * (1.0 - k) <= half_px);
        // far sooner than the 0.1 % snap alone, exactly when the remaining (1-k)^n falls under half a pixel
        let relative = ease(2.0, 33_000_000, 10_000_000_000);
        let relative_at = relative.iter().position(|&v| v == 2.0).unwrap();
        assert!(snapped < relative_at, "{snapped} vs {relative_at}");
        let want = (1..).find(|&n| (1.0 - k).powi(n) <= half_px).unwrap() - 1;
        assert_eq!(snapped as i32, want);
    }

    #[test]
    fn graph_scale_never_tracks_non_finite_targets() {
        let mut s = GraphScales::new();
        s.begin_frame(0);
        s.follow("a", AxisRange::new(0.0, 10.0), 100.0);
        s.end_frame();
        for (i, bad) in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY].into_iter().enumerate() {
            s.begin_frame(33_000_000 * (i as u64 + 1));
            let r = s.follow("a", AxisRange::new(0.0, bad), 100.0);
            assert!(r.max == bad || (r.max.is_nan() && bad.is_nan()), "drawn as given");
            s.end_frame();
            assert!(!s.is_moving(), "{bad} does not animate");
            assert_eq!(s.shown("a"), None);
        }
        // a finite target afterwards snaps like a first draw
        s.begin_frame(200_000_000);
        assert_eq!(s.follow("a", AxisRange::new(0.0, 7.0), 100.0), AxisRange::new(0.0, 7.0));
        assert!(!s.is_moving());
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
        assert_eq!(
            slot(1.0).fingerprint((80, 32), 1.0),
            slot(1.0).fingerprint((80, 32), 1.0)
        );
        assert_ne!(
            slot(1.0).fingerprint((80, 32), 1.0),
            slot(20.0).fingerprint((80, 32), 1.0)
        );
        assert_ne!(
            slot(1.0).fingerprint((80, 32), 1.0),
            slot(1.0).fingerprint((90, 32), 1.0)
        );
    }

    #[test]
    fn meter_fingerprint_ignores_sub_segment_moves() {
        let slot = |v: Option<f64>| ImageSlot {
            key: "m".into(),
            area: r(0),
            render: Render::Meter(MeterData {
                value_pct: v,
                bloom: 0.6,
            }),
        };
        // 80 px wide → 20 segments of 5 %
        let px = (80, 16);
        let spec = meter_spec(&MeterData {
            value_pct: None,
            bloom: 0.6,
        });
        assert_eq!(loadout_render::raster::meter_layout(&spec, px.0, px.1, 1.0).count, 20);
        let fp = |v: Option<f64>| slot(v).fingerprint(px, 1.0);
        // a counting meter moving inside one segment uploads nothing
        for v in [40.0, 41.3, 42.5, 44.9] {
            assert_eq!(fp(Some(v)), fp(Some(40.0)), "{v}");
        }
        // the next segment lights up: a new image
        assert_ne!(fp(Some(45.0)), fp(Some(44.9)));
        // missing lights nothing, like zero
        assert_eq!(fp(None), fp(Some(0.0)));
        // and the bloom still matters
        let b = ImageSlot {
            render: Render::Meter(MeterData {
                value_pct: Some(40.0),
                bloom: 1.0,
            }),
            ..slot(None)
        };
        assert_ne!(b.fingerprint(px, 1.0), fp(Some(40.0)));
    }

    #[test]
    fn counting_meter_uploads_only_on_segment_changes() {
        let theme = Theme::default();
        let mut gfx = Gfx::new(ImageManager::new(loadout_kitty::graphics::Medium::Direct));
        let mut uploads = 0;
        let mut lit = std::collections::HashSet::new();
        // a meter counting from 10 % to 90 % in 0.1 % steps over a 20-segment bar
        for tenth in 100..=900u32 {
            let v = f64::from(tenth) / 10.0;
            let mut slots = Slots::new(true, Some((8, 16)));
            slots.push(ImageSlot {
                key: "m".into(),
                area: Rect::new(0, 0, 10, 1),
                render: Render::Meter(MeterData {
                    value_pct: Some(v),
                    bloom: 0.6,
                }),
            });
            uploads += gfx.sync(&slots, &theme).matches("a=t,").count();
            lit.insert(loadout_render::lit_count(Some(v), 20));
        }
        assert_eq!(uploads, lit.len(), "one upload per lit-count change");
    }

    #[test]
    fn gfx_sync_uploads_once_and_deletes() {
        let theme = Theme::default();
        let mut gfx = Gfx::new(ImageManager::new(loadout_kitty::graphics::Medium::Direct));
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
                filled: false,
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
            h.record(i * 1_000, [("a", loadout_core::Value::ok(i as f64))]);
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
    fn summary_cpu_graph_maps_full_range_inside_the_slot() {
        // the Summary CPU graph's configuration (see pages/summary.rs draw_cpu), drawn through the
        // widget, the slot and the real sync: 100 % on the left third, 50 % in the middle, 0 % on the
        // right. The image must be rows × cell tall, placed unscaled, with each level at its row.
        use loadout_core::history::ids;
        let theme = Theme::default();
        let hc = theme.palette.high_contrast;
        for cell in [(8u16, 16u16), (10, 20), (16, 32)] {
            let (cols, rows) = (40u16, 6u16);
            let scale = Slots::new(true, Some(cell)).scale();
            let s = f64::from(scale);
            let w = u32::from(cols) * u32::from(cell.0);
            let h = u32::from(rows) * u32::from(cell.1);
            let plot_dip = f64::from(w) / s;
            let level = |age_dip: f64| {
                if age_dip < plot_dip / 3.0 {
                    0.0
                } else if age_dip < 2.0 * plot_dip / 3.0 {
                    50.0
                } else {
                    100.0
                }
            };
            let shown = 10_000 * P * NPP;
            let mut hist = History::new(u64::MAX);
            for k in (0..=200u64).rev() {
                let ts = shown - k * 4 * NPP;
                let v = level((k * 4) as f64);
                hist.record(ts, [(ids::CPU_TOTAL_UTILISATION, loadout_core::Value::ok(v))]);
            }
            let view = GraphView {
                shown_ns: shown,
                ns_per_pixel: NPP,
                filled_secondary: true,
                bloom: 0.0,
                ..GraphView::default()
            };
            let area = Rect::new(0, 0, cols, rows);
            let mut slots = Slots::new(true, Some(cell));
            let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(cols, rows)).unwrap();
            term.draw(|f| {
                // unlabelled: the slot is the whole area (labels take their own row above)
                GraphWidget::new("summary.cpu.graph", "")
                    .series(ids::CPU_TOTAL_UTILISATION, "Utilization")
                    .series(ids::CPU_TOTAL_KERNEL, "Kernel")
                    .render(f, area, &hist, &view, &mut slots, &theme);
            })
            .unwrap();
            let mut gfx = Gfx::new(ImageManager::new(loadout_kitty::graphics::Medium::Direct));
            let out = gfx.sync(&slots, &theme);
            let kv = |seg: &str, k: &str| {
                seg.split(';').next().unwrap().split(',').find_map(|kv| {
                    kv.strip_prefix(k)
                        .and_then(|v| v.strip_prefix('='))
                        .map(|v| v.parse::<i64>().unwrap())
                })
            };
            let upload = out.split("\x1b_Ga=t,").nth(1).expect("one upload");
            let over = gfx.scroll("summary.cpu.graph").unwrap().overscan_px;
            assert_eq!(kv(upload, "s"), Some(i64::from(w)), "the image is the plot");
            assert_eq!(
                kv(upload, "v"),
                Some(i64::from(h)),
                "image height is rows × cell height"
            );
            let places: Vec<&str> = out.split("\x1b_Ga=p,").skip(1).collect();
            assert_eq!(places.len(), 1, "one placement");
            let p = places[0];
            assert_eq!(kv(p, "c"), Some(i64::from(cols)), "placed over the slot's columns");
            assert_eq!(kv(p, "r"), Some(i64::from(rows)), "and rows");
            for k in ["x", "y", "w", "h"] {
                assert_eq!(kv(p, k), None, "no source rectangle: the whole image, never scaled");
            }
            let shown_img = gfx.warped("summary.cpu.graph", &slots.items[0], scale).unwrap();

            let Render::Graph(g) = &slots.items[0].render else {
                panic!("graph slot");
            };
            assert_eq!((shown_img.width, shown_img.height), (w, h));
            // the same raster with every point a gap: frame and grid only
            let mut bare = g.clone();
            for sd in &mut bare.series {
                sd.points = sd.points.iter().map(|p| Point::gap(p.timestamp_ns)).collect();
            }
            let bare_img = crop(
                &rasterize_graph(&bare, &theme, w + over, h, scale, f64::from(over) / s),
                w,
            );
            let spec = graph_spec(g, &theme, f64::from(over) / s);
            let line = spec.line_rect(w + over, h, scale, hc);
            let plot = spec.plot_rect(w + over, h, scale);
            assert_eq!(
                (plot.y, plot.h * s),
                (0.0, f64::from(h)),
                "the plot spans the image height"
            );
            // line light: what the series adds over frame and grid
            let lit =
                |x: u32, y: u32| (sum(shown_img.pixel(x, y).unwrap()) - sum(bare_img.pixel(x, y).unwrap())).max(0);
            // the 1 dip frame covers this many device rows at each edge
            let edge = s.ceil() as u32;
            // brightness-weighted centre of the line in a column, device px
            let centre = |x: u32| {
                let (mut m, mut my) = (0.0, 0.0);
                for y in 0..h {
                    let wgt = f64::from(lit(x, y));
                    m += wgt;
                    my += wgt * (f64::from(y) + 0.5);
                }
                (m > 0.0).then(|| my / m)
            };
            let what = format!("cell {cell:?}");
            for (frac, v) in [(1.0 / 6.0, 100.0), (0.5, 50.0), (5.0 / 6.0, 0.0)] {
                let x = (f64::from(w) * frac) as u32;
                let want = (line.y + line.h * (1.0 - v / 100.0)) * s;
                let got = centre(x).unwrap_or_else(|| panic!("{what}: no line at x={x}"));
                assert!(
                    (got - want).abs() <= 0.75,
                    "{what}: {v} % at y {got:.2}, want {want:.2}"
                );
                // nothing of the line on the frame rows: it is not cropped at the edges
                let clear = |y: u32| lit(x, y) == 0;
                if v == 100.0 {
                    assert!((0..edge).all(clear), "{what}: 100 % line on the top frame");
                    assert!(got - f64::from(edge) >= 1.0, "{what}: < 1 px above the line core");
                }
                if v == 0.0 {
                    assert!((h - edge..h).all(clear), "{what}: 0 % line on the bottom frame");
                }
            }
        }
    }

    #[test]
    fn graph_scrolls_by_warped_uploads_between_samples() {
        // direct transfer, uncompressed history, clock steps a second apart (never rate limited)
        const NPP: u64 = 1_000_000;
        let theme = Theme::default();
        let mut gfx = Gfx::new(ImageManager::new(loadout_kitty::graphics::Medium::Direct));
        let graph = |shown: u64, newest: u64| {
            let points: VecDeque<Point> = (0..=newest / (16 * NPP))
                .map(|k| Point::value(k * 16 * NPP, (k % 7) as f64 * 10.0))
                .collect();
            GraphData {
                series: vec![SeriesData {
                    label: "cpu".into(),
                    points,
                    range: AxisRange::PERCENT,
                    filled: false,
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
        let t0 = Instant::now();
        let at = |i: u64| t0 + Duration::from_secs(i);
        let uploads = |s: &str| s.matches("a=t,").count();
        // newest sample at 1600 ms, the clock 16 px behind it
        let first = gfx.sync_at(&frame(graph(1584 * NPP, 1600 * NPP)), &theme, at(0));
        assert_eq!(uploads(&first), 2);
        assert!(first.contains("f=32"), "the translucent ground goes as rgba");
        assert!(first.contains("o=z"), "direct uploads are compressed");
        assert!(
            first.contains(",s=320,v=64,"),
            "the image is the plot, no overscan: {first:.120}"
        );
        assert_eq!(first.matches("a=p,").count(), 2, "one placement per graph");
        let shown0 = gfx.scroll("a").unwrap().shown0;
        assert!(gfx.scroll("a").unwrap().overscan_px >= 16);
        // 16 one-pixel clock steps up to the newest sample: a warped image each, never a placement
        for step in 1..=16u64 {
            let out = gfx.sync_at(&frame(graph((1584 + step) * NPP, 1600 * NPP)), &theme, at(step));
            assert_eq!(uploads(&out), 2, "step {step}");
            assert_eq!(out.matches("a=p,").count(), 2, "step {step}: each upload placed again");
            assert!(!out.contains(",x="), "step {step}: whole images, no source rectangles");
            assert_eq!(gfx.scroll("a").unwrap().shown0, shown0, "step {step}: no new raster");
            assert_eq!(gfx.shown_steps("a"), Some(step as f32));
        }
        // the clock not moving costs nothing
        assert_eq!(gfx.sync_at(&frame(graph(1600 * NPP, 1600 * NPP)), &theme, at(17)), "");
        // a new sample: a new raster, uploaded at once
        let out = gfx.sync_at(&frame(graph(1601 * NPP, 1616 * NPP)), &theme, at(18));
        assert_eq!(uploads(&out), 2);
        assert_ne!(gfx.scroll("b").unwrap().shown0, shown0);
        assert_eq!(gfx.shown_steps("b"), Some(0.0));
    }

    #[test]
    fn graph_rerasters_when_clock_outruns_overscan() {
        const NPP: u64 = 1_000_000;
        let theme = Theme::default();
        let mut gfx = Gfx::new(ImageManager::new(loadout_kitty::graphics::Medium::Direct));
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
        let sc = gfx.scroll("g").unwrap().clone();
        assert_eq!(sc.reach, sc.overscan_px, "the raster lasts as far as its overscan");
        gfx.sync(&slots(1000 * NPP + u64::from(sc.reach) * NPP), &theme);
        assert_eq!(
            gfx.scroll("g").unwrap().shown0,
            sc.shown0,
            "within the reach: the same raster"
        );
        gfx.sync(&slots(1000 * NPP + u64::from(sc.reach + 1) * NPP), &theme);
        assert_ne!(gfx.scroll("g").unwrap().shown0, sc.shown0, "past it: a new raster");
    }

    // clock: 1 ms per device-independent px, a sample every P px (graphPixelsPerUpdate)
    const NPP: u64 = 1_000_000;
    const P: u64 = 16;

    #[test]
    fn a_settling_bend_redraws_only_while_it_moves() {
        let (prev, newest) = (1000 * P * NPP, 1001 * P * NPP);
        // `period` samples per wave: 3 turns at the newest samples (50, 76, 24), 1200 is all but straight
        let fp = |period: f64, shown: u64, ease: u64| {
            let mut g = wave_period(period, shown, newest, 4);
            g.view.tail_ease_ns = ease;
            let slot = ImageSlot {
                key: "g".into(),
                area: Rect::new(0, 0, 40, 6),
                render: Render::Graph(g),
            };
            slot.fingerprint((320, 96), 1.0)
        };
        // off (the terminal): the clock alone never redraws a graph
        assert_eq!(fp(3.0, prev, 0), fp(3.0, prev + P * NPP / 2, 0));
        // on: nothing moves before the clock reaches the turn, it redraws while the bend settles, and once
        // settled the graph is only warped again
        let ease = P * NPP;
        assert_eq!(fp(3.0, prev - NPP, ease), fp(3.0, prev, ease));
        assert_ne!(fp(3.0, prev, ease), fp(3.0, prev + ease / 2, ease));
        assert_ne!(fp(3.0, prev + ease / 2, ease), fp(3.0, newest, ease));
        assert_eq!(fp(3.0, newest, ease), fp(3.0, newest + 5 * NPP, ease));
        // a line with no visible bend to settle is never redrawn for it
        assert_eq!(fp(1200.0, prev, ease), fp(1200.0, prev + ease / 2, ease));
        assert_eq!(fp(1200.0, prev, ease), fp(1200.0, newest, ease));
    }

    fn wave(shown: u64, newest: u64, m: u32) -> GraphData {
        wave_period(1200.0, shown, newest, m)
    }

    // a sine with `period` samples
    fn wave_period(period: f64, shown: u64, newest: u64, m: u32) -> GraphData {
        let points = (0..=newest / (P * NPP))
            .map(|k| {
                Point::value(
                    k * P * NPP,
                    50.0 + 30.0 * (k as f64 * std::f64::consts::TAU / period).sin(),
                )
            })
            .collect();
        GraphData {
            series: vec![SeriesData {
                label: "cpu".into(),
                points,
                range: AxisRange::PERCENT,
                filled: false,
            }],
            view: GraphView {
                shown_ns: shown,
                ns_per_pixel: NPP,
                multiplier: m,
                // glow excluded from the comparison
                bloom: 0.0,
                ..GraphView::default()
            },
        }
    }

    // same clock and overscan, nothing drawn but the grid
    fn grid_only(shown: u64, newest: u64, m: u32) -> GraphData {
        let mut g = wave(shown, newest, m);
        for s in &mut g.series {
            s.points = s.points.iter().map(|p| Point::gap(p.timestamp_ns)).collect();
        }
        g
    }

    fn crop(img: &RgbaImage, w: u32) -> RgbaImage {
        let mut out = RgbaImage {
            width: w,
            height: img.height,
            data: Vec::with_capacity((w * img.height * 4) as usize),
        };
        for y in 0..img.height {
            let i = (y * img.width * 4) as usize;
            out.data.extend_from_slice(&img.data[i..i + (w * 4) as usize]);
        }
        out
    }

    fn fresh(g: &GraphData, theme: &Theme, w: u32, h: u32, scale: f32) -> RgbaImage {
        let over = overscan_px(g, w, scale);
        crop(
            &rasterize_graph(g, theme, w + over, h, scale, f64::from(over) / f64::from(scale)),
            w,
        )
    }

    // brightness as seen over a page of the ground colour: the translucent ground then shows exactly
    // as the old opaque one did, so every brightness threshold below keeps its calibration
    fn sum(p: [u8; 4]) -> i32 {
        static PAGE: std::sync::LazyLock<[u8; 4]> =
            std::sync::LazyLock::new(|| Theme::default().palette.graph_bg.to_rgba8());
        let page = *PAGE;
        let a = i32::from(p[3]);
        (0..3)
            .map(|i| (i32::from(p[i]) * a + i32::from(page[i]) * (255 - a) + 127) / 255)
            .sum()
    }

    // the image ground as the rasteriser stores it (premultiplied and back), seen over the page
    fn ground_sum(theme: &Theme) -> i32 {
        let mut spec = GraphSpec::new(1, 1);
        spec.show_grid = false;
        spec.show_frame = false;
        sum(render_graph(&spec, &theme.palette, 4, 4, 1.0).pixel(1, 1).unwrap())
    }

    // brightness-weighted centroid of the line in column x, frame rows excluded
    fn line_y(img: &RgbaImage, x: u32, bg: i32) -> Option<f64> {
        let (mut m, mut my) = (0.0, 0.0);
        for y in 3..img.height - 3 {
            let wgt = f64::from((sum(img.pixel(x, y).unwrap()) - bg - 100).max(0));
            m += wgt;
            my += wgt * f64::from(y);
        }
        (m > 0.0).then(|| my / m)
    }

    // vertical grid lines: centres of runs brighter than `bg + min` between the first two horizontal
    // grid lines (a soft line covers two columns, one more where a seam splits it)
    fn grid_cols(img: &RgbaImage, bg: i32, min: i32) -> Vec<f64> {
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for x in (0..img.width).filter(|&x| sum(img.pixel(x, 9).unwrap()) > bg + min) {
            match runs.last_mut() {
                Some(r) if x <= r.1 + 2 => r.1 = x,
                _ => runs.push((x, x)),
            }
        }
        runs.iter().map(|&(a, b)| f64::from(a + b) / 2.0).collect()
    }

    // x positions (device px, interpolated) where the line core's row crosses `level` in either direction
    fn crossings(img: &RgbaImage, cols: std::ops::Range<u32>, level: f64, bg: i32) -> Vec<f64> {
        let ys: Vec<(u32, f64)> = cols.filter_map(|x| line_y(img, x, bg).map(|y| (x, y))).collect();
        ys.windows(2)
            .filter(|p| p[1].0 == p[0].0 + 1 && (p[0].1 < level) != (p[1].1 < level))
            .map(|p| f64::from(p[0].0) + (level - p[0].1) / (p[1].1 - p[0].1))
            .collect()
    }

    const CHANNEL_TOL: i32 = 48;
    /// brightness sum above the background at which a grid line counts as visible
    const GRID_SEEN: i32 = 6;

    /// Compares what kitty shows with a fresh raster. The line is checked in columns `lines`:
    /// left of the oldest drawn point the plain line drops the segment entering the window
    /// , which a moving raster only does at the next sample.
    /// A `steep` line is only checked horizontally: there a sub-pixel shift moves y by many pixels.
    fn assert_matches(
        got: &RgbaImage,
        want: &RgbaImage,
        lines: std::ops::Range<u32>,
        steep: bool,
        bg: i32,
        what: &str,
    ) {
        assert_eq!((got.width, got.height), (want.width, want.height));
        // horizontal error: where the line crosses fixed heights
        for frac in [0.35, 0.5, 0.65] {
            let level = 3.0 + frac * f64::from(got.height - 6);
            let (a, b) = (
                crossings(got, lines.clone(), level, bg),
                crossings(want, lines.clone(), level, bg),
            );
            let near = |xs: &[f64], x: f64| xs.iter().any(|c| (c - x).abs() <= 1.0);
            for &x in &b {
                assert!(
                    near(&a, x),
                    "{what}: line crosses y={level:.1} at x={x:.2}: {a:?} vs {b:?}"
                );
            }
            for &x in &a {
                assert!(
                    near(&b, x),
                    "{what}: stray crossing of y={level:.1} at x={x:.2}: {a:?} vs {b:?}"
                );
            }
        }
        // every clearly visible grid line has a trace in the other image within 1.5 px: a soft line is
        // two columns and a seam may skip one, moving its centre by half a column; lines fading out
        // where compressed history thins the grid may be below the visible level in one of the two
        let (gc, wc) = (grid_cols(got, bg, GRID_SEEN), grid_cols(want, bg, GRID_SEEN));
        let (gt, wt) = (grid_cols(got, bg, 0), grid_cols(want, bg, 0));
        let w = f64::from(got.width);
        let near = |cols: &[f64], x: f64| cols.iter().any(|&c| (c - x).abs() <= 1.5);
        for &x in &wc {
            if x >= 2.0 && x + 2.0 < w {
                assert!(near(&gt, x), "{what}: grid line at x={x} missing: {gt:?} vs {wc:?}");
            }
        }
        for &x in &gc {
            if x >= 2.0 && x + 2.0 < w {
                assert!(near(&wt, x), "{what}: stray grid line at x={x}: {gc:?} vs {wt:?}");
            }
        }
        if steep {
            return;
        }
        for x in lines.clone() {
            match (line_y(got, x, bg), line_y(want, x, bg)) {
                (Some(a), Some(b)) => {
                    assert!((a - b).abs() <= 1.0, "{what}: line y {a:.2} vs {b:.2} at x={x}");
                }
                (None, None) => {}
                (a, b) => panic!("{what}: line {a:?} vs {b:?} at x={x}"),
            }
        }
        // a column is wrong when any pixel in it is off by more than the tolerance. Left of `lines`
        // the moving raster still shows the segment to the point a fresh raster has just dropped
        let wrong = lines
            .clone()
            .filter(|&x| {
                (0..got.height).any(|y| {
                    let (a, b) = (got.pixel(x, y).unwrap(), want.pixel(x, y).unwrap());
                    (0..4).any(|c| (i32::from(a[c]) - i32::from(b[c])).abs() > CHANNEL_TOL)
                })
            })
            .count();
        assert!(
            wrong * 200 <= got.width as usize,
            "{what}: {wrong} of {} columns differ",
            got.width
        );
    }

    // first device column right of the oldest point a raster at `shown` draws, past its round cap and
    // antialiased edge
    fn first_drawn_col(shown: u64, m: u32, w: u32, scale: f64) -> u32 {
        let dip = f64::from(w) / scale;
        let span = timex::visible_span_ns(dip, NPP, m);
        let oldest = timex::oldest_visible_ns(shown, span).div_ceil(P * NPP) * P * NPP;
        let x = TimeMap::new(m).x_for(oldest, shown, timex::live_span_ns(dip, NPP), 0.0, dip);
        (x * scale).ceil() as u32 + (3.0 * scale) as u32
    }

    /// Scrolls a graph from one sample to the next with placements only, rebuilds what the terminal
    /// shows from the escapes and compares it with a fresh raster at the same `shown`.
    fn check_smooth(m: u32, cell: (u16, u16), make: &dyn Fn(u64, u64, u32) -> GraphData, steep: bool) {
        let theme = Theme::default();
        let bg = ground_sum(&theme);
        let rows = 128 / cell.1;
        let area = Rect::new(0, 0, 40, rows);
        let slots = |g: GraphData| {
            let mut s = Slots::new(true, Some(cell));
            s.push(ImageSlot {
                key: "g".into(),
                area,
                render: Render::Graph(g),
            });
            s
        };
        let scale = slots(make(1, 1, m)).scale();
        let s = f64::from(scale);
        let (w, h) = (40 * u32::from(cell.0), u32::from(rows) * u32::from(cell.1));
        let pp = (P as f64 * s) as u32;
        let shown0 = 1000 * P * NPP;
        let newest = shown0 + P * NPP;
        let at = |steps: u32| shown0 + (f64::from(steps) * NPP as f64 / s) as u64;
        let uploads = |o: &str| o.matches("a=t,").count();
        let what = |steps: u32| format!("m={m} scale={scale} steps={steps}");
        // wall clock a second per step: the direct rate limit never holds an upload back
        let t0 = Instant::now();
        let wall = |i: u32| t0 + Duration::from_secs(u64::from(i));

        let mut gfx = Gfx::new(ImageManager::new(loadout_kitty::graphics::Medium::Direct));
        let g0 = make(shown0, newest, m);
        let out = gfx.sync_at(&slots(g0.clone()), &theme, wall(0));
        assert_eq!(uploads(&out), 1);
        assert_eq!(out.matches("a=p,").count(), 1, "one placement of the whole plot");
        let sc = gfx.scroll("g").unwrap().clone();
        assert!(
            sc.reach >= pp,
            "one sample interval without re-rasterising: reach {}",
            sc.reach
        );
        let over = sc.overscan_px;
        // x = 0 shows `shown` exactly at the plot's right edge
        let plot = graph_spec(&g0, &theme, f64::from(over) / s).plot_rect(w + over, h, scale);
        assert_eq!(plot.x, 0.0);
        assert!(((plot.x + plot.w) * s - f64::from(w)).abs() < 1e-9);
        let first = |shown: u64| first_drawn_col(shown, m, w, s)..w;
        let shown_img = |gfx: &Gfx, g: GraphData| gfx.warped("g", &slots(g).items[0], scale).unwrap();
        let img0 = rasterize_graph(&g0, &theme, w + over, h, scale, f64::from(over) / s);
        assert_eq!(
            shown_img(&gfx, g0.clone()),
            crop(&img0, w),
            "step 0 is the raster itself"
        );
        assert_matches(
            &shown_img(&gfx, g0.clone()),
            &fresh(&g0, &theme, w, h, scale),
            0..w,
            steep,
            bg,
            &what(0),
        );

        // every clock step up to the newest sample, compared with a fresh raster each time
        for steps in 1..=pp {
            let g = make(at(steps), newest, m);
            let out = gfx.sync_at(&slots(g.clone()), &theme, wall(steps));
            assert_eq!(uploads(&out), 1, "{}: one warped image per step", what(steps));
            assert_eq!(
                out.matches("a=p,").count(),
                1,
                "{}: the new data placed again",
                what(steps)
            );
            assert_eq!(
                gfx.scroll("g").unwrap().shown0,
                shown0,
                "{}: no new raster",
                what(steps)
            );
            assert_matches(
                &shown_img(&gfx, g.clone()),
                &fresh(&g, &theme, w, h, scale),
                first(at(steps)),
                steep,
                bg,
                &what(steps),
            );
        }
        let before = shown_img(&gfx, make(at(pp), newest, m));

        // the next sample arrives at the same `shown`: one upload, and the screen does not jump
        let g1 = make(at(pp), newest + P * NPP, m);
        let out = gfx.sync_at(&slots(g1.clone()), &theme, wall(pp + 1));
        assert_eq!(uploads(&out), 1);
        let over1 = gfx.scroll("g").unwrap().overscan_px;
        let img1 = rasterize_graph(&g1, &theme, w + over1, h, scale, f64::from(over1) / s);
        let after = shown_img(&gfx, g1);
        assert_eq!(after, crop(&img1, w), "a new image starts at its own raster");
        // nothing pops at the right edge across the upload
        assert_matches(
            &before,
            &after,
            first_drawn_col(at(pp), m, w, s)..w,
            steep,
            bg,
            &format!("{} across the sample", what(pp)),
        );
    }

    /// Brightest pixel of the rightmost `cols` columns.
    fn edge_peak(img: &RgbaImage, cols: u32) -> i32 {
        (img.width - cols..img.width)
            .flat_map(|x| (0..img.height).map(move |y| (x, y)))
            .map(|(x, y)| sum(img.pixel(x, y).unwrap()))
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn right_edge_never_flashes() {
        // a thumbnail graph scrolled over several samples: at every clock step the right edge shows
        // no more than a fresh raster of the same instant, and its brightness never jumps
        let theme = Theme::default();
        let cell = (8u16, 16u16);
        let area = Rect::new(0, 0, 17, 6);
        let (w, h) = (17 * 8, 6 * 16);
        let edge = 12;
        for m in [4, 15] {
            let make = |shown: u64, newest: u64| GraphData {
                view: GraphView {
                    bloom: 0.6,
                    ..wave_period(48.0, shown, newest, m).view
                },
                ..wave_period(48.0, shown, newest, m)
            };
            let slots = |g: GraphData| {
                let mut s = Slots::new(true, Some(cell));
                s.push(ImageSlot {
                    key: "t".into(),
                    area,
                    render: Render::Graph(g),
                });
                s
            };
            let mut gfx = Gfx::new(ImageManager::new(loadout_kitty::graphics::Medium::Direct));
            let mut prev: Option<i32> = None;
            let start = 1000 * P * NPP;
            let t0 = Instant::now();
            for sample in 0..4u64 {
                let newest = start + (sample + 1) * P * NPP;
                for step in 0..P {
                    let shown = start + sample * P * NPP + step * NPP;
                    let g = make(shown, newest);
                    let s = slots(g.clone());
                    let wall = t0 + Duration::from_secs(sample * P + step);
                    let out = gfx.sync_at(&s, &theme, wall);
                    assert_eq!(out.matches("a=t,").count(), 1, "a warped image every step");
                    let shown_px = gfx.warped("t", &s.items[0], 1.0).unwrap();
                    assert_eq!(shown_px.width, w);
                    let peak = edge_peak(&shown_px, edge);
                    // the same instant drawn as one plain frame, no overscan
                    let want = edge_peak(&rasterize_graph(&g, &theme, w, h, 1.0, 0.0), edge);
                    let what = format!("m={m} sample={sample} step={step}");
                    assert!(peak <= want + 24, "{what}: right edge peak {peak} > fresh {want}");
                    if let Some(p) = prev {
                        assert!((peak - p).abs() <= 60, "{what}: right edge peak jumps {p} -> {peak}");
                    }
                    prev = Some(peak);
                }
            }
        }
    }

    /// What the GUI shows for slot image `si`: each destination column sampled from the raster.
    fn compose(si: &SlotImage<'_>, w: u32) -> RgbaImage {
        let h = si.height();
        let mut out = RgbaImage {
            width: w,
            height: h,
            data: vec![0; (w * h * 4) as usize],
        };
        for x in 0..w {
            for y in 0..h {
                let p = si.sample(x, y).unwrap_or([0; 4]);
                let i = ((y * w + x) * 4) as usize;
                out.data[i..i + 4].copy_from_slice(&p);
            }
        }
        out
    }

    /// Steepest line (px per column) whose centre is still resolvable: past it a 1-px column holds
    /// several antialiased rows and the centroid is noise in either image.
    const RESOLVABLE_STEP: f64 = 3.0;

    /// How a composed plot compares with a fresh raster, over the columns where the fresh line is
    /// resolvable (lit, and no steeper than [`RESOLVABLE_STEP`] from its left neighbour).
    #[derive(Debug, Default)]
    struct LineMatch {
        /// resolvable columns of the fresh raster
        want_cols: usize,
        /// of those, columns where `got` has a line too
        compared: usize,
        /// resolvable columns where `got` shows no line
        missing: Vec<u32>,
        /// largest |y(got) - y(want)| and its column
        y_err: (f64, u32),
        /// notch columns ([`notch_columns`]) inside the resolvable span, and how many were compared
        seams: usize,
        seams_compared: usize,
        /// largest difference of the line's step across a seam and its column
        seam_err: (f64, u32),
    }

    fn line_match(got: &RgbaImage, want: &RgbaImage, seams: &[u32], cols: std::ops::Range<u32>, bg: i32) -> LineMatch {
        let y = |img: &RgbaImage, x| line_y(img, x, bg);
        let resolvable = |x: u32| match (y(want, x - 1), y(want, x)) {
            (Some(b0), Some(b)) => (b - b0).abs() <= RESOLVABLE_STEP,
            _ => false,
        };
        let mut m = LineMatch::default();
        for x in cols.clone().skip(1) {
            if !resolvable(x) {
                continue;
            }
            m.want_cols += 1;
            let (Some(a), Some(b)) = (y(got, x), y(want, x)) else {
                m.missing.push(x);
                continue;
            };
            m.compared += 1;
            if (a - b).abs() > m.y_err.0 {
                m.y_err = ((a - b).abs(), x);
            }
        }
        for &x in seams.iter().filter(|&&x| x > cols.start + 1 && cols.contains(&x)) {
            if !(resolvable(x) && resolvable(x - 1)) {
                continue;
            }
            m.seams += 1;
            if let (Some(a0), Some(a1), Some(b0), Some(b1)) = (y(got, x - 1), y(got, x), y(want, x - 1), y(want, x)) {
                m.seams_compared += 1;
                let e = ((a1 - a0) - (b1 - b0)).abs();
                if e > m.seam_err.0 {
                    m.seam_err = (e, x);
                }
            }
        }
        m
    }

    /// `got` draws the line wherever a fresh raster has a resolvable one, close to it, and steps across
    /// every notch column as the fresh raster does.
    fn assert_no_seams(m: &LineMatch, what: &str) {
        assert!(
            m.want_cols > 50,
            "{what}: too few resolvable columns to judge ({})",
            m.want_cols
        );
        assert!(
            m.missing.is_empty(),
            "{what}: no line at {} columns, first {:?}",
            m.missing.len(),
            &m.missing[..m.missing.len().min(8)]
        );
        assert!(
            m.compared * 5 >= m.want_cols * 4,
            "{what}: compared {} of {} columns",
            m.compared,
            m.want_cols
        );
        assert!(m.seams > 0, "{what}: no notch column inside the line span");
        assert_eq!(m.seams_compared, m.seams, "{what}: every seam in the span is compared");
        assert!(
            m.y_err.0 <= 1.5,
            "{what}: line y off by {:.2} at x={}",
            m.y_err.0,
            m.y_err.1
        );
        assert!(
            m.seam_err.0 <= 1.0,
            "{what}: line steps differ by {:.2} px at seam x={}",
            m.seam_err.0,
            m.seam_err.1
        );
    }

    /// Columns where moving each column by its rounded true shift after `k` steps would jump: where
    /// any integer-offset scroll can notch a steep line.
    fn notch_columns(m: u32, w: u32, k: u64) -> Vec<u32> {
        let map = TimeMap::new(m);
        let shift = |x: u32| map.source_shift(f64::from(x) + 0.5, f64::from(w), k as f64).round();
        (1..w).filter(|&x| shift(x) != shift(x - 1)).collect()
    }

    /// The raster scrolled `k` steps with every column moved by its rounded true shift.
    fn compose_rounded(img: &RgbaImage, m: u32, w: u32, k: u64) -> RgbaImage {
        let map = TimeMap::new(m);
        let src: Vec<f32> = (0..w)
            .map(|x| x as f32 + map.source_shift(f64::from(x) + 0.5, f64::from(w), k as f64).round() as f32)
            .collect();
        warp_image(img, &src)
    }

    #[test]
    fn gui_graph_scroll_has_no_seams() {
        // a steep wave across compressed history, followed by the clock k steps without a new raster:
        // what the GUI composes must match a fresh raster at shown + k, column for column
        let theme = Theme::default();
        let bg = ground_sum(&theme);
        let cell = (8u16, 16u16);
        let area = Rect::new(0, 0, 60, 8);
        let (w, h) = (60 * 8, 8 * 16);
        for m in [15, 40] {
            let shown0 = 1000 * P * NPP;
            let newest = shown0 + P * NPP;
            let make = |shown| wave_period(36.0, shown, newest, m);
            let slots = |g: GraphData| {
                let mut s = Slots::new(true, Some(cell));
                s.push(ImageSlot {
                    key: "g".into(),
                    area,
                    render: Render::Graph(g),
                });
                s
            };
            let mut rasters = Rasters::new();
            rasters.sync(&slots(make(shown0)), &theme, cell);
            let first = rasters.cache["g"].image.clone();
            let mut rounded_worst: f64 = 0.0;
            for k in [3u64, 7, 12, 16] {
                let shown = shown0 + k * NPP;
                rasters.sync(&slots(make(shown)), &theme, cell);
                assert_eq!(
                    rasters.cache["g"].image, first,
                    "m={m} k={k}: no re-raster between samples"
                );
                let images = rasters.images();
                let got = compose(&images[0], w);
                let want = fresh(&make(shown), &theme, w, h, 1.0);
                let lines = first_drawn_col(shown, m, w, 1.0)..w;
                let c = &rasters.cache["g"];
                // where an integer scroll would jump, the line must step as a fresh raster's does
                let seams = notch_columns(m, w, k);
                assert_no_seams(
                    &line_match(&got, &want, &seams, lines.clone(), bg),
                    &format!("gui m={m} k={k}"),
                );
                let rounded = compose_rounded(&c.image, m, w, k);
                rounded_worst = rounded_worst.max(line_match(&rounded, &want, &seams, lines, bg).seam_err.0);
            }
            // the same measure catches the notches of integer offsets
            assert!(
                rounded_worst > 1.0,
                "m={m}: integer offsets should show seams ({rounded_worst:.2})"
            );
        }
    }

    #[cfg(unix)]
    fn shm_gfx() -> Gfx {
        Gfx::new(ImageManager::new(Medium::SharedMemory))
    }

    /// Reads the shared memory of every upload so far, as a terminal would; without a terminal every
    /// step's object would outlive the test.
    #[cfg(unix)]
    fn release_shm(gfx: &mut Gfx) {
        let ids: Vec<u32> = gfx.placed.values().map(|p| p.id).collect();
        for id in ids {
            gfx.manager.simulate_terminal_read(id);
        }
    }

    #[cfg(unix)]
    #[test]
    fn kitty_shm_graph_scroll_has_no_seams() {
        // the image kitty is sent each clock step is the GUI's warp, so it passes the same check
        let theme = Theme::default();
        let bg = ground_sum(&theme);
        let cell = (8u16, 16u16);
        let area = Rect::new(0, 0, 60, 8);
        let (w, h) = (60 * 8, 8 * 16);
        for m in [15, 40] {
            let shown0 = 1000 * P * NPP;
            let newest = shown0 + P * NPP;
            let make = |shown| wave_period(36.0, shown, newest, m);
            let slots = |g: GraphData| {
                let mut s = Slots::new(true, Some(cell));
                s.push(ImageSlot {
                    key: "g".into(),
                    area,
                    render: Render::Graph(g),
                });
                s
            };
            let mut gfx = shm_gfx();
            gfx.sync(&slots(make(shown0)), &theme);
            release_shm(&mut gfx);
            for k in [3u64, 7, 12, 16] {
                let seams = notch_columns(m, w, k);
                let shown = shown0 + k * NPP;
                let s = slots(make(shown));
                gfx.sync(&s, &theme);
                release_shm(&mut gfx);
                let got = gfx.warped("g", &s.items[0], 1.0).unwrap();
                // measured against a fresh raster on its own, not through the gui's composition
                let want = fresh(&make(shown), &theme, w, h, 1.0);
                let lines = first_drawn_col(shown, m, w, 1.0)..w;
                assert_eq!((got.width, got.height), (w, h));
                assert_no_seams(
                    &line_match(&got, &want, &seams, lines, bg),
                    &format!("kitty m={m} k={k}"),
                );
                // and it is the very image the gui shows
                let mut rasters = Rasters::new();
                rasters.sync(&slots(make(shown0)), &theme, cell);
                rasters.sync(&s, &theme, cell);
                assert_eq!(
                    got,
                    compose(&rasters.images()[0], w),
                    "m={m} k={k}: kitty and the gui agree"
                );
            }
            gfx.clear();
        }
    }

    #[test]
    fn direct_graph_scroll_has_no_seams_and_no_strips() {
        // direct transfer, one second between clock steps (never rate limited): every step uploads the
        // warped plot, which passes the same seam check against a fresh raster
        let theme = Theme::default();
        let bg = ground_sum(&theme);
        let cell = (8u16, 16u16);
        let area = Rect::new(0, 0, 60, 8);
        let (w, h) = (60 * 8, 8 * 16);
        for m in [15, 40] {
            let shown0 = 1000 * P * NPP;
            let newest = shown0 + P * NPP;
            let make = |shown| wave_period(36.0, shown, newest, m);
            let slots = |g: GraphData| {
                let mut s = Slots::new(true, Some(cell));
                s.push(ImageSlot {
                    key: "g".into(),
                    area,
                    render: Render::Graph(g),
                });
                s
            };
            let t0 = Instant::now();
            let mut gfx = Gfx::new(ImageManager::new(Medium::Direct));
            let first = gfx.sync_at(&slots(make(shown0)), &theme, t0);
            assert_eq!(first.matches("a=p,").count(), 1, "one placement of the whole plot");
            for k in 1..=P {
                let shown = shown0 + k * NPP;
                let s = slots(make(shown));
                let out = gfx.sync_at(&s, &theme, t0 + Duration::from_secs(k));
                assert_eq!(out.matches("a=t,").count(), 1, "m={m} k={k}: a warped image");
                assert!(
                    out.contains(",t=d,") && out.contains(",o=z,"),
                    "m={m} k={k}: direct, compressed"
                );
                assert_eq!(out.matches("a=p,").count(), 1, "m={m} k={k}: one whole-plot placement");
                assert!(!out.contains(",x="), "m={m} k={k}: no source rectangles");
                if [3, 7, 12, 16].contains(&k) {
                    let got = gfx.warped("g", &s.items[0], 1.0).unwrap();
                    let want = fresh(&make(shown), &theme, w, h, 1.0);
                    let lines = first_drawn_col(shown, m, w, 1.0)..w;
                    let seams = notch_columns(m, w, k);
                    assert_no_seams(
                        &line_match(&got, &want, &seams, lines, bg),
                        &format!("direct m={m} k={k}"),
                    );
                }
            }
        }
    }

    /// A raster with every kind of pixel the graph has: translucent ground, opaque line, transparent.
    fn mixed_raster(w: u32, h: u32) -> RgbaImage {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let p = match (x * 7 + y * 3) % 11 {
                    0 => [0, 0, 0, 0],
                    1..=3 => [255, 200 - (x % 50) as u8, 40, 255],
                    4 => [(x % 256) as u8, (y % 256) as u8, 90, (40 + x % 200) as u8],
                    _ => [28, 8, 3, 128],
                };
                data.extend_from_slice(&p);
            }
        }
        RgbaImage {
            width: w,
            height: h,
            data,
        }
    }

    #[test]
    fn scroll_offset_follows_the_clock_between_pixels() {
        let sc = Scroll {
            shown0: 1_000,
            ns_per_pixel: 100,
            overscan_px: 8,
            plot_px: 50,
            reach: 8,
        };
        // a quarter, a half and one and a half pixels: no whole-pixel steps, so no step comes early
        assert_eq!(sc.offset(1_025, 1.0), Some(0.25));
        assert_eq!(sc.offset(1_050, 2.0), Some(1.0));
        assert_eq!(sc.offset(1_150, 1.0), Some(1.5));
        assert_eq!(sc.offset(999, 1.0), None, "before the raster");
        assert_eq!(sc.offset(1_900, 1.0), None, "past its reach");
    }

    #[test]
    fn linear_lut_round_trips_every_byte() {
        let lut = linear_lut();
        for v in 0..=255u8 {
            assert_eq!(lut.to_srgb[usize::from(lut.to_linear[usize::from(v)])], v);
        }
    }

    #[test]
    fn a_stroke_between_two_columns_keeps_its_light() {
        // white on black, half a column off: each column shows half the light (sRGB 188), not half the byte
        let p = blend_packed(0xff00_0000, 0xffff_ffff, 128);
        assert_eq!(p >> 24, 0xff);
        assert!((187..=188).contains(&(p & 0xff)), "{:#x}", p & 0xff);
    }

    #[test]
    fn fixed_point_warp_matches_the_float_warp() {
        let img = mixed_raster(300, 40);
        let map = TimeMap::new(15);
        for k in [0.0, 0.3, 1.0, 2.75, 7.5, 16.0] {
            let src: Vec<f32> = (0..280)
                .map(|x| (f64::from(x) + map.source_shift(f64::from(x) + 0.5, 280.0, k)) as f32)
                .collect();
            let want = warp_image(&img, &src);
            let got = warp_fast(&img, &ColumnMap::new(&src, img.width));
            assert_eq!((got.width, got.height), (want.width, want.height));
            for (i, (a, b)) in got.data.chunks(4).zip(want.data.chunks(4)).enumerate() {
                // colour under zero alpha is invisible and may differ
                if a[3] == 0 && b[3] == 0 {
                    continue;
                }
                let d = a.iter().zip(b).map(|(p, q)| p.abs_diff(*q)).max().unwrap();
                assert!(d <= 1, "k={k} px {i}: {a:?} vs float {b:?}");
            }
        }
        // a whole-column map is an exact copy, including the linear runs
        let src: Vec<f32> = (0..280).map(|x| x as f32 + 3.0).collect();
        let m = ColumnMap::new(&src, img.width);
        assert_eq!(m.runs, vec![(0, 280)]);
        assert_eq!(warp_fast(&img, &m), warp_image(&img, &src));
        // past the image: transparent
        let m = ColumnMap::new(&[f32::NAN, -1.0, 299.5, 400.0], img.width);
        assert_eq!(m.x0, vec![u32::MAX, u32::MAX, 299, u32::MAX]);
    }

    #[test]
    fn draw_over_matches_straight_alpha_blending() {
        let img = mixed_raster(64, 8);
        let src: Vec<f32> = (0..60).map(|x| x as f32 + 0.25 * (x % 4) as f32).collect();
        let owned = OwnedSlotImage::new(Rect::new(0, 0, 8, 1), &img, &src);
        let si = owned.as_slot();
        let base = 0x0012_3456u32;
        let mut canvas = vec![base; 70 * 8];
        si.draw_over(&mut canvas, 70, (2, 0), (60, 8));
        for y in 0..8u32 {
            for x in 0..60u32 {
                let p = si.sample(x, y).unwrap();
                let a = u32::from(p[3]);
                let mix = |s: u8, sh: u32| (u32::from(s) * a + ((base >> sh) & 0xff) * (255 - a) + 127) / 255;
                let want = [mix(p[0], 16), mix(p[1], 8), mix(p[2], 0)];
                let d = canvas[(y * 70 + x + 2) as usize];
                let got = [(d >> 16) & 0xff, (d >> 8) & 0xff, d & 0xff];
                for c in 0..3 {
                    assert!(got[c].abs_diff(want[c]) <= 1, "({x},{y}) {got:?} vs {want:?}");
                }
            }
        }
        assert_eq!(canvas[0], base, "left of the origin untouched");
    }

    #[test]
    fn steps_without_a_visible_move_are_skipped() {
        // the terminal's warp follows the clock in whole device-pixel steps (`Motion::Whole` rounds to
        // the nearest), and the clock ticks up to twice per step: a
        // tick that lands on the step already shown moves no column by a quarter pixel and sends nothing
        let theme = Theme::default();
        let shown0 = 1000 * P * NPP;
        let t0 = Instant::now();
        let mut gfx = Gfx::new(ImageManager::new(Medium::Direct));
        gfx.sync_at(&scrolling(shown0), &theme, t0);
        let at = |tenths: u64| shown0 + tenths * NPP / 10;
        let sec = |i: u64| t0 + Duration::from_secs(i);
        assert_eq!(
            gfx.sync_at(&scrolling(at(4)), &theme, sec(1)),
            "",
            "0.4 px rounds to the step shown: nothing"
        );
        assert!(!gfx.needs_sync(), "nothing visible is pending");
        let out = gfx.sync_at(&scrolling(at(6)), &theme, sec(2));
        assert_eq!(out.matches("a=t,").count(), 1, "0.6 px rounds to the next step: sent");
        assert_eq!(gfx.shown_steps("g"), Some(1.0));
        assert_eq!(
            gfx.sync_at(&scrolling(at(14)), &theme, sec(3)),
            "",
            "1.4 px: still step 1"
        );
        let out = gfx.sync_at(&scrolling(at(16)), &theme, sec(4));
        assert_eq!(out.matches("a=t,").count(), 1, "1.6 px: step 2, sent");
        // the gui follows the clock between pixels (`Motion::Exact`): a move under a quarter pixel does
        // not repaint, a larger one does, and an unchanged sync reports no change
        let mut rasters = Rasters::new();
        assert!(rasters.sync(&scrolling(shown0), &theme, (8, 16)), "first sync shows");
        assert!(!rasters.sync(&scrolling(at(2)), &theme, (8, 16)), "0.2 px: no repaint");
        assert!(rasters.sync(&scrolling(at(4)), &theme, (8, 16)), "0.4 px: repaint");
        assert!(
            !rasters.sync(&scrolling(at(6)), &theme, (8, 16)),
            "0.2 px further: no repaint"
        );
        assert!(
            rasters.sync(&scrolling(at(7)), &theme, (8, 16)),
            "0.3 px further: repaint"
        );
        assert!(
            !rasters.sync(&scrolling(at(7)), &theme, (8, 16)),
            "the same clock: nothing"
        );
        assert_eq!(max_source_move(&[1.0, 2.0], &[1.25, 2.5]), 0.5);
        assert!(max_source_move(&[1.0], &[1.0, 2.0]).is_infinite());
    }

    #[test]
    fn direct_interval_follows_the_last_cost() {
        let frame = crate::app::ANIMATION_FRAME;
        assert_eq!(direct_interval(Duration::ZERO), frame, "at least the animation frame");
        assert_eq!(direct_interval(Duration::from_millis(5)), frame);
        assert_eq!(
            direct_interval(Duration::from_millis(20)),
            Duration::from_millis(80),
            "k × cost"
        );
        assert_eq!(
            direct_interval(Duration::from_secs(2)),
            DIRECT_MAX_INTERVAL,
            "at most the cap"
        );
        let t = Instant::now();
        let cost = Duration::from_millis(20);
        assert!(direct_step_due(t, None, cost), "nothing sent yet");
        assert!(!direct_step_due(t + Duration::from_millis(79), Some(t), cost));
        assert!(direct_step_due(t + Duration::from_millis(80), Some(t), cost));
        assert!(
            !direct_step_due(t, Some(t + Duration::from_secs(1)), cost),
            "a clock going back waits"
        );
    }

    #[test]
    fn direct_uploads_respect_the_rate_limit() {
        // clock steps every 10 ms, each write measured at 20 ms: per-step uploads go out every 80 ms
        // (4 × 20 ms), the shown image catches up on the next due sync, a new raster always goes out
        let theme = Theme::default();
        let shown0 = 1000 * P * NPP;
        let mut gfx = Gfx::new(ImageManager::new(Medium::Direct));
        let t0 = Instant::now();
        let ms = |i: u64| t0 + Duration::from_millis(i);
        let cost = Duration::from_millis(20);
        let uploads = |o: &str| o.matches("a=t,").count();
        assert_eq!(uploads(&gfx.sync_at(&scrolling(shown0), &theme, ms(0))), 1);
        gfx.after_write(cost);
        let mut sent_at = Vec::new();
        for step in 1..=P {
            let out = gfx.sync_at(&scrolling(shown0 + step * NPP), &theme, ms(10 * step));
            assert_eq!(
                out.matches("a=p,").count(),
                uploads(&out),
                "step {step}: no strips; an upload is placed again"
            );
            if uploads(&out) == 1 {
                sent_at.push(10 * step);
                gfx.after_write(cost);
                assert!(!gfx.needs_sync(), "step {step}: caught up");
            } else {
                assert_eq!(out, "", "step {step}: nothing between uploads");
                assert!(gfx.needs_sync(), "step {step}: the shown image trails");
            }
        }
        assert_eq!(sent_at, [80, 160], "every 4 × the last cost");
        // a sync without a direct upload does not change the measured cost
        assert_eq!(gfx.sync_at(&scrolling(shown0 + (P + 1) * NPP), &theme, ms(170)), "");
        gfx.after_write(Duration::from_secs(5));
        let out = gfx.sync_at(&scrolling(shown0 + (P + 2) * NPP), &theme, ms(240));
        assert_eq!(uploads(&out), 1, "still paced by the 20 ms cost");
        // a new sample re-rasterises and goes out at once, whatever the budget says
        let mut next = scrolling(shown0 + P * NPP + NPP);
        if let Render::Graph(g) = &mut next.items[0].render {
            g.series[0].points.push_back(Point::value(shown0 + 2 * P * NPP, 10.0));
        }
        assert_eq!(
            uploads(&gfx.sync_at(&next, &theme, ms(241))),
            1,
            "re-raster uploads always go out"
        );
    }

    #[cfg(unix)]
    #[test]
    fn shm_uploads_every_step_without_strips() {
        let theme = Theme::default();
        let shown0 = 1000 * P * NPP;
        let uploads = |o: &str| o.matches("a=t,").count();
        let placements = |o: &str| o.matches("\x1b_Ga=p,").count();
        let mut gfx = shm_gfx();
        let t0 = Instant::now();
        let first = gfx.sync_at(&scrolling(shown0), &theme, t0);
        release_shm(&mut gfx);
        assert_eq!((uploads(&first), placements(&first)), (1, 1));
        for step in 1..=P {
            // shared memory is not rate limited: a step every millisecond still uploads
            let out = gfx.sync_at(
                &scrolling(shown0 + step * NPP),
                &theme,
                t0 + Duration::from_millis(step),
            );
            release_shm(&mut gfx);
            assert_eq!(uploads(&out), 1, "step {step}: the warped image under the same id");
            assert!(out.contains("t=s,"), "step {step}: via shared memory");
            assert_eq!(placements(&out), 1, "step {step}: placed again after the new data");
        }
        // the same instant again: nothing to send
        assert_eq!(gfx.sync_at(&scrolling(shown0 + P * NPP), &theme, t0), "");
        gfx.clear();
    }

    fn scrolling(shown: u64) -> Slots {
        let mut s = Slots::new(true, Some((8, 16)));
        s.push(ImageSlot {
            key: "g".into(),
            area: Rect::new(0, 0, 40, 6),
            render: Render::Graph(wave(shown, 1001 * P * NPP, 15)),
        });
        s
    }

    #[cfg(unix)]
    #[test]
    fn shm_backlog_pauses_warped_uploads() {
        // a terminal that reads nothing: past the bound no more objects are sent until one is read
        let theme = Theme::default();
        let shown0 = 1000 * P * NPP;
        let uploads = |o: &str| o.matches("a=t,").count();
        let mut gfx = shm_gfx();
        assert_eq!(uploads(&gfx.sync(&scrolling(shown0), &theme)), 1);
        let id = gfx.placed["g"].id;
        let mut sent = 1;
        for step in 1..=6 {
            sent += uploads(&gfx.sync(&scrolling(shown0 + step * NPP), &theme));
        }
        assert_eq!(sent, MAX_SHM_BACKLOG, "the backlog is bounded");
        assert_eq!(gfx.manager.outstanding_shm(id), MAX_SHM_BACKLOG);
        assert!(gfx.needs_sync(), "the shown image trails the clock");
        // the terminal catches up: the next step sends the current clock again
        release_shm(&mut gfx);
        let out = gfx.sync(&scrolling(shown0 + 7 * NPP), &theme);
        assert_eq!(uploads(&out), 1);
        assert_eq!(gfx.shown_steps("g"), Some(7.0), "the upload carries the latest step");
        assert!(!gfx.needs_sync());
        gfx.clear();
    }

    /// A refusal reply for `id`, as kitty sends for an object it could not open.
    #[cfg(unix)]
    fn refuse(gfx: &mut Gfx, id: u32) {
        gfx.on_reply(&loadout_kitty::input::GraphicsReply {
            id: Some(id),
            number: None,
            placement: None,
            ok: false,
            message: "ENOENT:refused".into(),
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_full_backlog_with_nothing_new_to_send_is_kept() {
        // a terminal busy past SHM_STALL leaves a graph and a meter with full backlogs, then the clock
        // pauses: neither has a newer image, so their objects (the newest is the one to show) must
        // stay, not be abandoned with nothing sent in their place
        let theme = Theme::default();
        let shown0 = 1000 * P * NPP;
        let t0 = Instant::now();
        let frame = |shown: u64, v: f64| {
            let mut s = scrolling(shown);
            s.push(ImageSlot {
                key: "m".into(),
                area: Rect::new(0, 7, 10, 1),
                render: Render::Meter(MeterData {
                    value_pct: Some(v),
                    bloom: 0.6,
                }),
            });
            s
        };
        let mut gfx = shm_gfx();
        gfx.sync_at(&frame(shown0, 10.0), &theme, t0);
        gfx.sync_at(&frame(shown0 + NPP, 60.0), &theme, t0 + Duration::from_millis(33));
        let (g, m) = (gfx.placed["g"].id, gfx.placed["m"].id);
        assert_eq!(gfx.manager.outstanding_shm(g), MAX_SHM_BACKLOG);
        assert_eq!(gfx.manager.outstanding_shm(m), MAX_SHM_BACKLOG);
        let newest = |gfx: &Gfx, id| gfx.pending_shm(id).map(str::to_owned);
        let (ng, nm) = (newest(&gfx, g), newest(&gfx, m));
        for i in 1..=4u64 {
            let out = gfx.sync_at(&frame(shown0 + NPP, 60.0), &theme, t0 + SHM_STALL * 2 * i as u32);
            for (id, n) in [(g, &ng), (m, &nm)] {
                let kept = gfx.manager.outstanding_shm(id) > 0 && newest(&gfx, id) == *n;
                let resent = out.contains(&format!("i={id},")) && every_upload_is_placed(&out);
                assert!(
                    kept || resent,
                    "paused {i}: image {id} neither kept nor re-sent and placed"
                );
            }
        }
        gfx.clear();
    }

    #[cfg(unix)]
    #[test]
    fn refused_before_open_twice_recovers() {
        // the terminal refuses the first two objects without opening them (they stay in /dev/shm,
        // never read), then reads normally: the graph must get an image through, not stall forever
        let theme = Theme::default();
        let shown0 = 1000 * P * NPP;
        let t0 = Instant::now();
        let ms = |i: u64| t0 + Duration::from_millis(i);
        let mut gfx = shm_gfx();
        let first = gfx.sync_at(&scrolling(shown0), &theme, ms(0));
        assert_eq!(first.matches("a=t,").count(), 1);
        let id = gfx.placed["g"].id;
        refuse(&mut gfx, id);
        let out = gfx.sync_at(&scrolling(shown0 + NPP), &theme, ms(33));
        assert_eq!(out.matches("a=t,").count(), 1, "the second step goes out");
        refuse(&mut gfx, id);
        // from here the terminal reads what it gets; within a bounded number of frames an image is read
        let mut read_one = false;
        for i in 2..=40u64 {
            let out = gfx.sync_at(&scrolling(shown0 + i * NPP), &theme, ms(33 * i));
            if out.contains("a=t,") {
                read_one = true;
                break;
            }
        }
        assert!(read_one, "after two refusals a new image must be sent");
        assert!(gfx.manager.outstanding_shm(id) <= MAX_SHM_BACKLOG);
        gfx.clear();
    }

    /// Every image transmission in `out` (`a=t`, any medium) is followed, in the same output, by a
    /// placement of that id: kitty deletes an image's placements when its data is re-sent.
    fn every_upload_is_placed(out: &str) -> bool {
        let mut pending: Vec<String> = Vec::new();
        for seg in out.split("\x1b_G").skip(1) {
            let keys = seg.split(';').next().unwrap_or("");
            let id = keys
                .split(',')
                .find_map(|kv| kv.strip_prefix("i="))
                .unwrap_or("")
                .to_string();
            if keys.starts_with("a=t,") {
                pending.push(id);
            } else if keys.starts_with("a=p,") {
                pending.retain(|p| *p != id);
            }
        }
        pending.is_empty()
    }

    #[test]
    fn re_sent_graph_data_is_placed_again() {
        // the cause of graphs vanishing in kitty: re-sending image data under an id deletes its
        // placements (graphics protocol § Display images on screen), so a re-sent graph that is not
        // placed again stays invisible until something else re-places it
        let theme = Theme::default();
        let shown0 = 1000 * P * NPP;
        let t0 = Instant::now();
        for medium in [Medium::Direct, Medium::SharedMemory] {
            if cfg!(not(unix)) && medium == Medium::SharedMemory {
                continue;
            }
            let mut gfx = Gfx::new(ImageManager::new(medium));
            let mut uploads = 0;
            for i in 0..=40u64 {
                let at = t0 + Duration::from_secs(i);
                let mut s = scrolling(shown0 + i * NPP);
                // a new sample now and then: re-rasters too
                if i % 13 == 12
                    && let Render::Graph(g) = &mut s.items[0].render
                {
                    g.series[0]
                        .points
                        .push_back(Point::value(shown0 + 2 * P * NPP + i, 70.0));
                }
                let out = gfx.sync_at(&s, &theme, at);
                uploads += out.matches("a=t,").count();
                assert!(
                    every_upload_is_placed(&out),
                    "{medium:?} frame {i}: an upload without a placement"
                );
                for id in gfx.placed.values().map(|p| p.id).collect::<Vec<_>>() {
                    gfx.manager.simulate_terminal_read(id);
                }
            }
            assert!(uploads > 20, "{medium:?}: scrolled ({uploads} uploads)");
            gfx.clear();
        }
        assert!(!every_upload_is_placed("\x1b_Ga=t,f=32,t=s,i=3,q=1;x\x1b\\"));
        assert!(every_upload_is_placed(
            "\x1b_Ga=t,f=32,t=s,i=3,q=1;x\x1b\\\x1b_Ga=p,i=3,p=1;\x1b\\"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_terminal_that_never_reads_gets_bounded_retries() {
        // 10 s of frames at 33 ms, steps and new samples, to a terminal that reads nothing: the graph's
        // objects never exceed the bound, and after the backlog fills new images go out only once per
        // SHM_STALL (the unread ones abandoned first), so it neither stalls for good nor piles objects
        let theme = Theme::default();
        let start = 1000 * P * NPP;
        let t0 = Instant::now();
        let slots = |shown: u64| {
            let newest = (shown / (P * NPP) + 1) * P * NPP;
            let mut s = Slots::new(true, Some((8, 16)));
            s.push(ImageSlot {
                key: "g".into(),
                area: Rect::new(0, 0, 40, 6),
                render: Render::Graph(wave(shown, newest, 15)),
            });
            s
        };
        let mut gfx = shm_gfx();
        gfx.sync_at(&slots(start), &theme, t0);
        let id = gfx.placed["g"].id;
        let mut sent_at = Vec::new();
        for i in 1..=300u64 {
            let at = t0 + Duration::from_millis(33 * i);
            let out = gfx.sync_at(&slots(start + i * NPP), &theme, at);
            if out.contains("a=t,") {
                sent_at.push(33 * i);
            }
            let n = gfx.manager.outstanding_shm(id);
            assert!(n <= MAX_SHM_BACKLOG, "frame {i}: {n} objects outstanding");
        }
        // uploads come in bursts that refill the backlog (at most MAX_SHM_BACKLOG objects), one burst
        // per stall period: frames closer than the stall belong to one burst
        let stall = SHM_STALL.as_millis() as u64;
        let mut bursts: Vec<Vec<u64>> = Vec::new();
        for &t in &sent_at {
            match bursts.last_mut() {
                Some(b) if t - b[0] < stall => b.push(t),
                _ => bursts.push(vec![t]),
            }
        }
        assert!(bursts.len() >= 10, "keeps trying: {sent_at:?}");
        assert!(
            bursts.iter().all(|b| b.len() <= MAX_SHM_BACKLOG),
            "bounded bursts: {sent_at:?}"
        );
        for w in bursts.windows(2) {
            assert!(
                w[1][0] - w[0][0] >= stall,
                "bursts at least {stall} ms apart: {sent_at:?}"
            );
        }
        assert!(gfx.needs_sync(), "still trailing while the terminal reads nothing");
        gfx.clear();
    }

    #[cfg(unix)]
    #[test]
    fn shm_backlog_bounds_rerasters_and_catches_up_when_paused() {
        // a terminal that reads nothing, across several samples (re-rasters) and steps: the objects of
        // the graph's id never exceed the bound
        let theme = Theme::default();
        let start = 1000 * P * NPP;
        let slots = |shown: u64, newest: u64| {
            let mut s = Slots::new(true, Some((8, 16)));
            s.push(ImageSlot {
                key: "g".into(),
                area: Rect::new(0, 0, 40, 6),
                render: Render::Graph(wave(shown, newest, 15)),
            });
            s
        };
        let mut gfx = shm_gfx();
        gfx.sync(&slots(start, start + P * NPP), &theme);
        let id = gfx.placed["g"].id;
        let mut rasters = 0;
        for sample in 0..4 {
            let newest = start + (sample + 1) * P * NPP;
            for step in 0..P {
                let before = gfx.warp.get("g").map(|w| w.px.clone());
                gfx.sync(&slots(start + sample * P * NPP + step * NPP, newest), &theme);
                rasters += usize::from(before.as_ref() != gfx.warp.get("g").map(|w| &w.px));
                let n = gfx.manager.outstanding_shm(id);
                assert!(
                    n <= MAX_SHM_BACKLOG,
                    "sample {sample} step {step}: {n} objects outstanding"
                );
            }
        }
        assert!(rasters >= 3, "new samples re-rasterised ({rasters})");
        assert!(gfx.needs_sync());
        // the clock stops; the terminal reads everything: the next sync sends the latest image once
        let stopped = slots(start + 4 * P * NPP, start + 4 * P * NPP);
        release_shm(&mut gfx);
        let out = gfx.sync(&stopped, &theme);
        assert_eq!(out.matches("a=t,").count(), 1, "catch-up upload");
        assert!(!gfx.needs_sync(), "caught up");
        assert_eq!(
            gfx.sync(&stopped, &theme),
            "",
            "nothing more while the clock stands still"
        );
        gfx.clear();
    }

    #[test]
    fn shm_create_failure_falls_back_to_rate_limited_direct_uploads() {
        let theme = Theme::default();
        let shown0 = 1000 * P * NPP;
        let mut gfx = Gfx::new(ImageManager::new(Medium::SharedMemory));
        gfx.manager.simulate_shm_failure(true);
        let t0 = Instant::now();
        let first = gfx.sync_at(&scrolling(shown0), &theme, t0);
        assert!(first.contains(",t=d,"), "the raster goes direct");
        assert_eq!(first.matches("\x1b_Ga=p,").count(), 1, "one placement, no strips");
        gfx.after_write(Duration::from_millis(20));
        // within the 80 ms budget nothing goes out; past it the warped image goes direct
        assert_eq!(
            gfx.sync_at(&scrolling(shown0 + NPP), &theme, t0 + Duration::from_millis(40)),
            ""
        );
        let out = gfx.sync_at(&scrolling(shown0 + 2 * NPP), &theme, t0 + Duration::from_millis(80));
        assert!(out.contains(",t=d,") && out.matches("a=t,").count() == 1, "{out:.80}");
        assert_eq!(out.matches("a=p,").count(), 1, "placed again after the new data");
        gfx.clear();
    }

    /// Two simulated seconds of the Performance page's main CPU graph at a 1400×900 window: a
    /// 142×45-cell slot at 8×17 px, 1136×765 device px, at the default speed (500 ms samples, 16 px
    /// per sample, a graph-clock tick every 16 ms) with history compressed (m = 15). The first second
    /// warms up; the budget is the second (two samples, so two re-rasters, and every tick between).
    fn budget_frames() -> Vec<(u64, u64, Instant)> {
        let start = 1000 * 500_000_000;
        let t0 = Instant::now();
        (0..2 * BUDGET_TICKS)
            .map(|i| {
                let now = start + i * 16_000_000;
                let newest = (now / 500_000_000 + 1) * 500_000_000;
                (now, newest, t0 + Duration::from_millis(i * 16))
            })
            .collect()
    }

    /// Graph-clock ticks in one simulated second.
    const BUDGET_TICKS: u64 = 63;

    fn budget_slots(shown: u64, newest: u64) -> Slots {
        budget_slots_capped(shown, newest, None)
    }

    fn budget_slots_capped(shown: u64, newest: u64, cap: Option<Duration>) -> Slots {
        let points = (0..=newest / 500_000_000)
            .map(|k| Point::value(k * 500_000_000, 50.0 + 30.0 * (k as f64 * 0.7).sin()))
            .collect();
        let mut s = Slots::new(true, Some((8, 17)));
        s.step_interval = cap;
        s.push(ImageSlot {
            key: "performance.cpu".into(),
            area: Rect::new(0, 0, 142, 45),
            render: Render::Graph(GraphData {
                series: vec![SeriesData {
                    label: "cpu".into(),
                    points,
                    range: AxisRange::PERCENT,
                    filled: false,
                }],
                view: GraphView {
                    shown_ns: shown,
                    ns_per_pixel: 500_000_000 / 16,
                    multiplier: 15,
                    ..GraphView::default()
                },
            }),
        });
        s
    }

    /// Per frame of one GUI run: (sync, draw, drew). The window repaints only when something shown
    /// changed.
    fn budget_gui(
        theme: &Theme,
        frames: &[(u64, u64, Instant)],
        cap: Option<Duration>,
    ) -> Vec<(Duration, Duration, bool)> {
        let mut rasters = Rasters::new();
        let mut canvas = vec![0u32; 1136 * 765];
        frames
            .iter()
            .map(|&(shown, newest, wall)| {
                let slots = budget_slots_capped(shown, newest, cap);
                let t = Instant::now();
                let changed = rasters.sync_at(&slots, theme, (8, 17), wall);
                let sync = t.elapsed();
                let t = Instant::now();
                if changed {
                    for si in rasters.images() {
                        si.draw_over(&mut canvas, 1136, (0, 0), (1136, 765));
                    }
                }
                (sync, t.elapsed(), changed)
            })
            .collect()
    }

    /// Per frame of one GUI run on the GPU renderer (uncapped, as it runs): (sync, draw, drew), the
    /// draw being the CPU's part of a frame (column table, quads, command submission). Each frame
    /// waits for the GPU before the next starts; that wait is not counted.
    fn budget_gpu(
        theme: &Theme,
        frames: &[(u64, u64, Instant)],
        renderer: &mut crate::gui::gpu::Renderer,
    ) -> Vec<(Duration, Duration, bool)> {
        let mut rasters = Rasters::new();
        rasters.set_uncapped(true);
        let m = crate::gui::font::Fonts::load().unwrap().metrics(1.0);
        frames
            .iter()
            .map(|&(shown, newest, wall)| {
                let slots = budget_slots(shown, newest);
                let t = Instant::now();
                let changed = rasters.sync_at(&slots, theme, (8, 17), wall);
                let sync = t.elapsed();
                let t = Instant::now();
                if changed {
                    renderer.render(
                        (1136, 765),
                        crate::gui::paint::Look::on(theme.bg_rgb()),
                        &rasters.images(),
                        &[],
                        &m,
                    );
                }
                let draw = t.elapsed();
                renderer.wait_idle();
                (sync, draw, changed)
            })
            .collect()
    }

    /// Per frame of one kitty run with `medium` and a terminal that keeps up: (time, re-rasterised,
    /// images sent).
    fn budget_kitty(
        theme: &Theme,
        frames: &[(u64, u64, Instant)],
        medium: Medium,
        cap: Option<Duration>,
    ) -> Vec<(Duration, bool, usize)> {
        let mut gfx = Gfx::new(ImageManager::new(medium));
        let out = frames
            .iter()
            .map(|&(shown, newest, wall)| {
                let slots = budget_slots_capped(shown, newest, cap);
                let before = gfx.scroll("performance.cpu").map(|s| s.shown0);
                let t = Instant::now();
                let out = gfx.sync_at(&slots, theme, wall);
                let cost = t.elapsed();
                gfx.after_write(cost);
                for id in gfx.placed.values().map(|p| p.id).collect::<Vec<_>>() {
                    gfx.manager.simulate_terminal_read(id);
                }
                let raster = gfx.scroll("performance.cpu").map(|s| s.shown0) != before;
                (cost, raster, out.matches("a=t,").count())
            })
            .collect();
        gfx.clear();
        out
    }

    /// Per frame, the fastest of several runs: the work is deterministic, so this is the run least
    /// disturbed by other load on the machine.
    fn fastest<T: Copy>(runs: &[Vec<T>], key: impl Fn(&T) -> Duration) -> Vec<T> {
        (0..runs[0].len())
            .map(|i| *runs.iter().map(|r| &r[i]).min_by_key(|t| key(t)).unwrap())
            .collect()
    }

    #[test]
    #[ignore = "timing; run with --release -- --ignored --nocapture --test-threads 1"]
    fn time_scrolling_budget() {
        const RUNS: usize = 9;
        let theme = Theme::default();
        let frames = budget_frames();
        let report = |name: &str, total: Duration, images: usize| {
            eprintln!(
                "BUDGET {name}: {:.1} ms CPU per simulated second ({:.1} % of a core), {images} images",
                total.as_secs_f64() * 1e3,
                total.as_secs_f64() * 100.0
            );
        };
        let slots = budget_slots(frames[0].0, frames[0].1);
        let raster = (0..RUNS)
            .map(|_| {
                let t = Instant::now();
                let _ = rasterize_slot(&slots.items[0], &theme, (1136, 765), slots.scale());
                t.elapsed()
            })
            .min()
            .unwrap();
        eprintln!("BUDGET one redraw (rasterize_slot, 1136×765 + overscan): {raster:?}");
        for mode in [
            crate::settings::GraphScroll::Efficient,
            crate::settings::GraphScroll::Smooth,
        ] {
            let cap = mode.step_interval();
            eprintln!("BUDGET mode {mode:?}");
            budget_report(&theme, &frames, cap, &report);
        }
        // the GUI on the GPU: every visible step, the warp on the GPU
        let mut renderer = crate::gui::golden::test_renderer();
        eprintln!("BUDGET gui on the GPU ({})", crate::gui::gpu::describe(renderer.info()));
        let runs: Vec<_> = (0..9).map(|_| budget_gpu(&theme, &frames, &mut renderer)).collect();
        let times = fastest(&runs, |t| t.0 + t.1);
        let measured = &times[BUDGET_TICKS as usize..];
        let sync: Duration = measured.iter().map(|t| t.0).sum();
        let draw: Duration = measured.iter().map(|t| t.1).sum();
        let drawn = measured.iter().filter(|t| t.2).count();
        report("gui gpu", sync + draw, drawn);
        report("  gui gpu sync (rasters, columns)", sync, 0);
        report("  gui gpu frames (CPU side)", draw, drawn);
    }

    fn budget_report(
        theme: &Theme,
        frames: &[(u64, u64, Instant)],
        cap: Option<Duration>,
        report: &dyn Fn(&str, Duration, usize),
    ) {
        const RUNS: usize = 9;
        let second = BUDGET_TICKS as usize..frames.len();
        let runs: Vec<_> = (0..RUNS).map(|_| budget_gui(theme, frames, cap)).collect();
        let times = fastest(&runs, |t| t.0 + t.1);
        let measured = &times[second.clone()];
        let sync: Duration = measured.iter().map(|t| t.0).sum();
        let draw: Duration = measured.iter().map(|t| t.1).sum();
        let drawn = measured.iter().filter(|t| t.2).count();
        report("gui", sync + draw, drawn);
        report("  gui sync (rasters, columns)", sync, 0);
        report("  gui draw", draw, drawn);
        for medium in [Medium::SharedMemory, Medium::Direct] {
            if cfg!(not(unix)) && medium == Medium::SharedMemory {
                continue;
            }
            let runs: Vec<_> = (0..RUNS).map(|_| budget_kitty(theme, frames, medium, cap)).collect();
            let times = fastest(&runs, |t| t.0);
            let measured = &times[second.clone()];
            let total: Duration = measured.iter().map(|t| t.0).sum();
            let raster: Duration = measured.iter().filter(|t| t.1).map(|t| t.0).sum();
            let sent = measured.iter().map(|t| t.2).sum();
            report(&format!("kitty {medium:?}"), total, sent);
            report(&format!("  kitty {medium:?} syncs that re-rasterised"), raster, 0);
            report(&format!("  kitty {medium:?} scrolling steps"), total - raster, 0);
        }
    }

    #[test]
    fn scroll_step_due_rule() {
        let t0 = Instant::now();
        let cap = Some(Duration::from_millis(50));
        assert!(scroll_step_due(t0, None, cap), "nothing shown yet");
        assert!(scroll_step_due(t0, Some(t0), None), "no cap");
        assert!(!scroll_step_due(t0 + Duration::from_millis(49), Some(t0), cap));
        assert!(scroll_step_due(t0 + Duration::from_millis(50), Some(t0), cap));
        // a clock that went backwards never holds for good
        assert!(!scroll_step_due(t0, Some(t0 + Duration::from_secs(1)), cap));
    }

    /// Shown images per frame of [`budget_frames`] (two simulated seconds, a tick every 16 ms) with
    /// the scroll cap `cap`: kitty over shared memory (uploads) and the GUI (new images).
    fn shown_per_frame(cap: Option<Duration>) -> (Vec<usize>, Vec<usize>) {
        let theme = Theme::default();
        let frames = budget_frames();
        let mut kitty = Vec::new();
        let mut gfx = Gfx::new(ImageManager::new(Medium::SharedMemory));
        if cfg!(unix) {
            for &(shown, newest, wall) in &frames {
                let out = gfx.sync_at(&budget_slots_capped(shown, newest, cap), &theme, wall);
                assert!(every_upload_is_placed(&out));
                kitty.push(out.matches("a=t,").count());
                for id in gfx.placed.values().map(|p| p.id).collect::<Vec<_>>() {
                    gfx.manager.simulate_terminal_read(id);
                }
            }
            gfx.clear();
        }
        let mut rasters = Rasters::new();
        let gui = frames
            .iter()
            .map(|&(shown, newest, wall)| {
                usize::from(rasters.sync_at(&budget_slots_capped(shown, newest, cap), &theme, (8, 17), wall))
            })
            .collect();
        (kitty, gui)
    }

    #[test]
    fn efficient_scrolling_caps_shown_images() {
        let cap = crate::settings::GraphScroll::Efficient.step_interval();
        let (kitty_eff, gui_eff) = shown_per_frame(cap);
        let (kitty_smooth, gui_smooth) = shown_per_frame(None);
        let second = BUDGET_TICKS as usize..;
        let per_sec = |v: &[usize]| v[second.clone()].iter().sum::<usize>();
        let limit = crate::settings::GraphScroll::EFFICIENT_PER_SEC as usize;
        for (what, eff, smooth) in [("gui", &gui_eff, &gui_smooth), ("kitty", &kitty_eff, &kitty_smooth)] {
            if what == "kitty" && cfg!(not(unix)) {
                continue;
            }
            let (e, s) = (per_sec(eff), per_sec(smooth));
            // the 1:1 quarter moves a px each 31 ms tick pair: smooth shows ~every other 16 ms tick
            assert!(
                e <= limit,
                "{what}: efficient shows {e} images in a second, cap {limit}"
            );
            assert!(e >= limit * 3 / 4, "{what}: efficient still scrolls ({e}/s)");
            assert!(s > limit, "{what}: smooth is uncapped ({s}/s)");
            // never two shown images closer than the cap (16 ms frames: at least 4 frames apart)
            let at: Vec<usize> = eff
                .iter()
                .enumerate()
                .filter(|(_, n)| **n > 0)
                .map(|(i, _)| i)
                .collect();
            for w in at.windows(2) {
                assert!(
                    (w[1] - w[0]) * 16 >= 50 || at_new_sample(w[1]),
                    "{what}: frames {} and {} closer than the cap",
                    w[0],
                    w[1]
                );
            }
        }
    }

    /// Whether frame `i` of [`budget_frames`] brings a new sample (a re-raster, never held).
    fn at_new_sample(i: usize) -> bool {
        let f = budget_frames();
        i > 0 && f[i].1 != f[i - 1].1
    }

    #[test]
    fn a_held_step_catches_up() {
        // the clock moves one visible step, then stops: the held step still goes out once the cap
        // passes, and the graph asks to be synced again meanwhile so it doesn't stall
        let theme = Theme::default();
        let cap = Some(Duration::from_millis(50));
        let t0 = Instant::now();
        let ms = |i: u64| t0 + Duration::from_millis(i);
        let slots = |shown: u64| {
            let mut s = scrolling(shown);
            s.step_interval = cap;
            s
        };
        let shown0 = 1000 * P * NPP;
        for medium in [Medium::Direct, Medium::SharedMemory] {
            if cfg!(not(unix)) && medium == Medium::SharedMemory {
                continue;
            }
            let mut gfx = Gfx::new(ImageManager::new(medium));
            assert_eq!(gfx.sync_at(&slots(shown0), &theme, ms(0)).matches("a=t,").count(), 1);
            gfx.after_write(Duration::ZERO);
            gfx.manager.simulate_terminal_read(gfx.placed["g"].id);
            // one step at 20 ms: inside the cap, held
            let out = gfx.sync_at(&slots(shown0 + NPP), &theme, ms(20));
            assert_eq!(out.matches("a=t,").count(), 0, "{medium:?}: held by the cap");
            assert!(gfx.needs_sync(), "{medium:?}: trails the clock, sync again");
            // the clock stops; at 40 ms still held, at 60 ms the latest step goes out
            assert_eq!(
                gfx.sync_at(&slots(shown0 + NPP), &theme, ms(40))
                    .matches("a=t,")
                    .count(),
                0
            );
            let out = gfx.sync_at(&slots(shown0 + NPP), &theme, ms(60));
            assert_eq!(out.matches("a=t,").count(), 1, "{medium:?}: caught up");
            assert!(every_upload_is_placed(&out));
            assert_eq!(gfx.shown_steps("g"), Some(1.0));
            assert!(!gfx.needs_sync(), "{medium:?}: caught up, no more syncs");
            gfx.manager.simulate_terminal_read(gfx.placed["g"].id);
            gfx.clear();
        }
        // the GUI likewise
        let mut r = Rasters::new();
        assert!(r.sync_at(&slots(shown0), &theme, (8, 16), ms(0)));
        assert!(!r.sync_at(&slots(shown0 + NPP), &theme, (8, 16), ms(20)), "held");
        assert!(r.needs_sync());
        assert!(!r.sync_at(&slots(shown0 + NPP), &theme, (8, 16), ms(40)));
        assert!(r.sync_at(&slots(shown0 + NPP), &theme, (8, 16), ms(60)), "caught up");
        assert!(!r.needs_sync());
        let (src, _) = r.cache["g"].shown.as_ref().unwrap();
        let x = src.len() - 1;
        assert_eq!((src[x] - x as f32).round(), 1.0, "the latest step");
    }

    #[test]
    #[ignore = "timing; run with --release -- --ignored --nocapture"]
    fn time_direct_warp_upload() {
        let theme = Theme::default();
        let cell = (8u16, 16u16);
        // 1200 x 800 device px
        let area = Rect::new(0, 0, 150, 50);
        let shown0 = 1000 * P * NPP;
        let newest = shown0 + P * NPP;
        let slots = |shown| {
            let mut s = Slots::new(true, Some(cell));
            s.push(ImageSlot {
                key: "g".into(),
                area,
                render: Render::Graph(wave(shown, newest, 15)),
            });
            s
        };
        let mut gfx = Gfx::new(ImageManager::new(Medium::Direct));
        let t0 = Instant::now();
        gfx.sync_at(&slots(shown0), &theme, t0);
        let (mut each, mut bytes) = (Vec::new(), Vec::new());
        for step in 1..=P {
            let t = Instant::now();
            // a second apart on the injected clock: never rate limited
            let out = gfx.sync_at(&slots(shown0 + step * NPP), &theme, t0 + Duration::from_secs(step));
            each.push(t.elapsed());
            bytes.push(out.len());
            assert_eq!(out.matches("a=t,").count(), 1);
        }
        let mean = each.iter().sum::<Duration>() / each.len() as u32;
        let max = each.iter().max().unwrap();
        let mean_b = bytes.iter().sum::<usize>() / bytes.len();
        eprintln!(
            "1200x800 direct: warp+zlib+base64 per step mean {mean:?} max {max:?}; escape bytes mean {mean_b} max {}; \
             interval at that cost {:?}",
            bytes.iter().max().unwrap(),
            direct_interval(mean)
        );
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "timing; run with --release -- --ignored --nocapture"]
    fn time_shm_warp_upload() {
        let theme = Theme::default();
        let cell = (8u16, 16u16);
        // 1200 x 800 device px
        let area = Rect::new(0, 0, 150, 50);
        let shown0 = 1000 * P * NPP;
        let newest = shown0 + P * NPP;
        let slots = |shown| {
            let mut s = Slots::new(true, Some(cell));
            s.push(ImageSlot {
                key: "g".into(),
                area,
                render: Render::Graph(wave(shown, newest, 15)),
            });
            s
        };
        let mut gfx = shm_gfx();
        let t = std::time::Instant::now();
        gfx.sync(&slots(shown0), &theme);
        let raster = t.elapsed();
        release_shm(&mut gfx);
        let mut each = Vec::new();
        for step in 1..=P {
            let t = std::time::Instant::now();
            let out = gfx.sync(&slots(shown0 + step * NPP), &theme);
            each.push(t.elapsed());
            release_shm(&mut gfx);
            assert_eq!(out.matches("a=t,").count(), 1);
        }
        gfx.clear();
        let mean = each.iter().sum::<std::time::Duration>() / each.len() as u32;
        let max = each.iter().max().unwrap();
        eprintln!("1200x800: raster+upload {raster:?}; warp+shm upload per step mean {mean:?} max {max:?}");
    }

    #[test]
    fn compressed_graph_scrolls_smoothly_m15() {
        check_smooth(15, (8, 16), &wave, false);
        check_smooth(15, (16, 32), &wave, false);
    }

    #[test]
    fn compressed_graph_scrolls_smoothly_m40() {
        check_smooth(40, (8, 16), &wave, false);
        check_smooth(40, (16, 32), &wave, false);
    }

    #[test]
    fn uncompressed_graph_scrolls_smoothly() {
        check_smooth(4, (8, 16), &wave, false);
        check_smooth(4, (16, 32), &wave, false);
    }

    #[test]
    fn steep_lines_do_not_shift_sideways() {
        for period in [24.0, 48.0, 120.0] {
            let make = move |shown, newest, m| wave_period(period, shown, newest, m);
            for m in [4, 15, 40] {
                check_smooth(m, (8, 16), &make, true);
                check_smooth(m, (16, 32), &make, true);
            }
        }
    }

    #[test]
    fn grid_does_not_jump() {
        for m in [4, 15, 40] {
            check_smooth(m, (8, 16), &grid_only, false);
            check_smooth(m, (16, 32), &grid_only, false);
        }
    }

    #[test]
    fn graph_label_sits_above_the_slot() {
        let theme = Theme::default();
        let hist = History::new(u64::MAX);
        let view = GraphView {
            shown_ns: 1_000_000_000,
            ..GraphView::default()
        };
        let label_cells = |buf: &ratatui::buffer::Buffer, area: Rect| -> Vec<(u16, u16)> {
            let mut out = Vec::new();
            for y in area.top()..area.bottom() {
                let row: String = (area.left()..area.right())
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect();
                if let Some(at) = row.find("CPU") {
                    let x0 = area.x + row[..at].chars().count() as u16;
                    out.extend((x0..x0 + 3).map(|x| (x, y)));
                }
            }
            out
        };
        for images in [true, false] {
            let area = Rect::new(2, 3, 30, 6);
            let mut slots = Slots::new(images, Some((8, 16)));
            let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 12)).unwrap();
            term.draw(|f| {
                GraphWidget::new("g", "CPU")
                    .series("cpu", "Utilization")
                    .render(f, area, &hist, &view, &mut slots, &theme);
            })
            .unwrap();
            let buf = term.backend().buffer().clone();
            let slot = slots.items[0].area;
            // the graph takes every row but the first; the label row is right above it
            assert_eq!(slot, Rect::new(2, 4, 30, 5), "images {images}");
            let cells = label_cells(&buf, area);
            assert_eq!(
                cells,
                vec![(2, 3), (3, 3), (4, 3)],
                "label at the graph's left edge, images {images}"
            );
            for &(x, y) in &cells {
                assert!(!slot.contains((x, y).into()), "label cell ({x}, {y}) inside the slot");
                // a caption, not a box: no background of its own
                assert_eq!(buf[(x, y)].style().bg, Some(Color::Reset), "images {images}");
                assert_eq!(buf[(x, y)].style().fg, theme.label().fg);
            }
        }
        // a graph too short for a label row keeps its whole area and drops the label
        for h in 1..GRAPH_LABEL_MIN_ROWS {
            let area = Rect::new(0, 0, 30, h);
            let mut slots = Slots::new(true, Some((8, 16)));
            let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 4)).unwrap();
            term.draw(|f| {
                GraphWidget::new("g", "CPU").render(f, area, &hist, &view, &mut slots, &theme);
            })
            .unwrap();
            assert_eq!(slots.items[0].area, area);
            assert!(label_cells(term.backend().buffer(), area).is_empty());
        }
        // unlabelled graphs keep the whole area
        assert_eq!(
            graph_label_split(Rect::new(0, 0, 10, 8), false),
            (None, Rect::new(0, 0, 10, 8))
        );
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
                filled: false,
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
                filled: false,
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
