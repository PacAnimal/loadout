//! tiny-skia rasteriser producing straight RGBA8 buffers.

use std::collections::VecDeque;

use tiny_skia::{
    BlendMode, FillRule, GradientStop, IntRect, IntSize, LineCap, LineJoin, LinearGradient, Mask, Paint, PathBuilder,
    Pixmap, Point, SpreadMode, Stroke, Transform,
};

use crate::color::{GROUND_ALPHA, Palette, Rgba, skin_positional, vfd_positional};
use crate::meter::{
    CELL_RADIUS, GROUND_INSET, GROUND_RADIUS, Orientation, Rect, SKIN_HALO_OUTSET, SKIN_HALO_RADIUS, SegmentLayout,
    VFD_EDGE_INSET, VFD_EDGE_WIDTH, VFD_GLOSS_STOPS, VFD_HALO_PASSES, VFD_RADIUS, lit_count, skin_halo_alpha,
    vfd_halo_alpha,
};
use crate::path::{AxisRange, GraphGeometry, PathCmd, PlotRect, Point as HistPoint, build_series_path};
use crate::timex::TimeMap;

/// Straight (non-premultiplied) RGBA8 image, rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbaImage {
    /// Pixel at (x, y); `None` outside the image or past the end of a short buffer.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = (y as usize)
            .checked_mul(self.width as usize)?
            .checked_add(x as usize)?
            .checked_mul(4)?;
        let p = self.data.get(i..i.checked_add(4)?)?;
        Some([p[0], p[1], p[2], p[3]])
    }

    /// True when every alpha byte is 255, so the image can be sent as RGB (Kitty f=24).
    pub fn is_opaque(&self) -> bool {
        self.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255)
    }

    /// Takes the pixmap's buffer, demultiplied in place (rounded as tiny-skia's `take_demultiplied`).
    fn store(&mut self, p: Pixmap) {
        self.width = p.width();
        self.height = p.height();
        let mut data = p.take();
        demultiply(&mut data);
        self.data = data;
    }

    fn clear(&mut self) {
        self.width = 0;
        self.height = 0;
        self.data.clear();
    }
}

/// Downward bloom line drawn instead of the plain glow underlay (kernel-time series in CPU graphs).
/// Defaults are tuned by eye.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DownwardBloom {
    /// Downward offset in px.
    pub dy: f32,
    pub strength: f32,
    /// Blur radius in px.
    pub blur: f32,
}

impl Default for DownwardBloom {
    fn default() -> Self {
        Self {
            dy: 1.5,
            strength: 0.5,
            blur: 3.0,
        }
    }
}

/// One series of a graph.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesSpec<'a> {
    pub points: &'a VecDeque<HistPoint>,
    pub range: AxisRange,
    /// Overrides the palette series colour.
    pub color: Option<Rgba>,
    /// Overrides the palette glow colour.
    pub glow_color: Option<Rgba>,
    /// Glow strength g of this graph style; 0 disables the underlay.
    pub glow_strength: f32,
    /// Opacity of a fill from the line down to the plot floor; `None` draws the line alone.
    pub area: Option<f32>,
    /// Draw the end-of-line marker.
    pub marker: bool,
    /// Opt-in downward bloom line instead of the plain glow underlay.
    pub downward_bloom: Option<DownwardBloom>,
}

impl<'a> SeriesSpec<'a> {
    pub fn new(points: &'a VecDeque<HistPoint>, range: AxisRange) -> Self {
        Self {
            points,
            range,
            color: None,
            glow_color: None,
            glow_strength: 1.0,
            area: None,
            marker: true,
            downward_bloom: None,
        }
    }
}

/// A whole graph image. The plot covers the image (in device-independent px) minus `padding`.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphSpec<'a> {
    pub series: Vec<SeriesSpec<'a>>,
    pub shown_ns: u64,
    pub ns_per_pixel: u64,
    /// History multiplier m (4 = uncompressed); clamped to 4–63.
    pub multiplier: u32,
    pub smooth: bool,
    /// [`crate::path::GraphGeometry::tail_ease_ns`]
    pub tail_ease_ns: u64,
    /// Bloom multiplier b.
    pub bloom: f32,
    pub show_grid: bool,
    pub show_frame: bool,
    /// Inset of the plot from the image edge, device-independent px. Horizontal padding is dropped
    /// whenever `overscan > 0`: a scrolled image has no fixed left or right edge.
    pub padding: f32,
    /// Extra drawing width right of the plot (device-independent px) for newer points, so the image can
    /// be scrolled with a source rectangle between samples. The time axis keeps the plot width.
    pub overscan: f32,
    /// Keep the value axis clear of the plot's top and bottom edges by [`GraphSpec::headroom_dip`].
    pub headroom: bool,
}

impl<'a> GraphSpec<'a> {
    pub fn new(shown_ns: u64, ns_per_pixel: u64) -> Self {
        Self {
            series: Vec::new(),
            shown_ns,
            ns_per_pixel,
            multiplier: 4,
            smooth: true,
            tail_ease_ns: 0,
            bloom: 0.6,
            show_grid: true,
            show_frame: true,
            padding: 0.0,
            overscan: 0.0,
            headroom: true,
        }
    }

    /// Vertical inset of the value axis inside the plot, device-independent px.
    ///
    /// A value at the range max or min keeps its whole stroke, 1 px of background and its glow inside
    /// the frame: the inset is the farther of the stroke edge and the glow's reach, measured on the
    /// real glow pass (stroke width, blur box sizes and opacity at this graph's bloom level), plus the
    /// 1 dip frame line.
    pub fn headroom_dip(&self, scale: f32, high_contrast: bool) -> f64 {
        let scale = sane_scale(scale);
        let line_w = if high_contrast { 2.0 } else { 1.0 };
        let frame_px = scale.ceil();
        let stroke_px = (line_w * scale / 2.0).ceil() + 1.0;
        let glow_px = if high_contrast {
            0.0
        } else {
            self.series
                .iter()
                .take(3)
                .filter_map(|s| glow_pass(s, self.bloom, line_w))
                .map(|g| glow_reach_px(g, scale))
                .fold(0.0, f32::max)
        };
        f64::from((frame_px + stroke_px.max(glow_px)) / scale)
    }

    /// The rect the value axis maps into: the plot inset vertically by the headroom (at most a quarter
    /// of its height each side). Frame, grid and clip stay on [`GraphSpec::plot_rect`].
    pub fn line_rect(&self, width_px: u32, height_px: u32, scale: f32, high_contrast: bool) -> PlotRect {
        let plot = self.plot_rect(width_px, height_px, scale);
        if !self.headroom || !plot.is_finite() || plot.h <= 0.0 {
            return plot;
        }
        let hr = self.headroom_dip(scale, high_contrast).min(plot.h / 4.0);
        PlotRect::new(plot.x, plot.y + hr, plot.w, plot.h - 2.0 * hr)
    }

    fn overscan_dip(&self) -> f64 {
        if self.overscan.is_finite() {
            f64::from(self.overscan.max(0.0))
        } else {
            0.0
        }
    }

    /// Plot rect for an image of this size, device-independent px. With an overscan the image is
    /// scrolled by a source rectangle, which has no fixed left or right edge: horizontal padding is
    /// dropped so the plot's right edge (`shown`) sits exactly `overscan` from the image's right edge.
    pub fn plot_rect(&self, width_px: u32, height_px: u32, scale: f32) -> PlotRect {
        let scale = f64::from(sane_scale(scale));
        let pad = if self.padding.is_finite() {
            f64::from(self.padding.max(0.0))
        } else {
            0.0
        };
        let over = self.overscan_dip();
        let pad_x = if over > 0.0 { 0.0 } else { pad };
        PlotRect::new(
            pad_x,
            pad,
            f64::from(width_px) / scale - 2.0 * pad_x - over,
            f64::from(height_px) / scale - 2.0 * pad,
        )
    }

    /// Path geometry shared by every series of this graph for an image of this size.
    pub fn geometry(&self, width_px: u32, height_px: u32, scale: f32) -> GraphGeometry {
        GraphGeometry {
            plot: self.plot_rect(width_px, height_px, scale),
            shown_ns: self.shown_ns,
            ns_per_pixel: self.ns_per_pixel,
            multiplier: self.multiplier.clamp(4, 63),
            smooth: self.smooth,
            tail_ease_ns: self.tail_ease_ns,
        }
    }
}

fn sane_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }
}

fn color(c: Rgba) -> tiny_skia::Color {
    let ch = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    tiny_skia::Color::from_rgba(ch(c.r), ch(c.g), ch(c.b), ch(c.a)).unwrap_or(tiny_skia::Color::BLACK)
}

fn paint(c: Rgba, blend: BlendMode) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(color(c));
    p.blend_mode = blend;
    p.anti_alias = true;
    p
}

fn to_skia_path(cmds: &[PathCmd]) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    for c in cmds {
        match *c {
            PathCmd::MoveTo(x, y) => pb.move_to(x as f32, y as f32),
            PathCmd::LineTo(x, y) => pb.line_to(x as f32, y as f32),
            PathCmd::CubicTo { c1, c2, to } => pb.cubic_to(
                c1.0 as f32,
                c1.1 as f32,
                c2.0 as f32,
                c2.1 as f32,
                to.0 as f32,
                to.1 as f32,
            ),
        }
    }
    pb.finish()
}

/// The area under a series path down to `floor_y`: each unbroken run of the line closed to the floor.
fn to_skia_area(cmds: &[PathCmd], floor_y: f64) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    let floor = floor_y as f32;
    let mut run: Option<(f32, f32)> = None;
    let close = |pb: &mut PathBuilder, run: Option<(f32, f32)>, last_x: f32| {
        if let Some((x0, _)) = run {
            pb.line_to(last_x, floor);
            pb.line_to(x0, floor);
            pb.close();
        }
    };
    let mut last_x = 0.0f32;
    for c in cmds {
        match *c {
            PathCmd::MoveTo(x, y) => {
                close(&mut pb, run, last_x);
                pb.move_to(x as f32, y as f32);
                run = Some((x as f32, y as f32));
                last_x = x as f32;
            }
            PathCmd::LineTo(x, y) => {
                pb.line_to(x as f32, y as f32);
                last_x = x as f32;
            }
            PathCmd::CubicTo { c1, c2, to } => {
                pb.cubic_to(
                    c1.0 as f32,
                    c1.1 as f32,
                    c2.0 as f32,
                    c2.1 as f32,
                    to.0 as f32,
                    to.1 as f32,
                );
                last_x = to.0 as f32;
            }
        }
    }
    close(&mut pb, run, last_x);
    pb.finish()
}

fn round_rect(r: Rect, radius: f32) -> Option<tiny_skia::Path> {
    if r.w.is_nan() || r.h.is_nan() || r.w <= 0.0 || r.h <= 0.0 {
        return None;
    }
    let rad = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    let k = rad * 0.552_284_8;
    let (l, t, rt, b) = (r.x, r.y, r.x + r.w, r.y + r.h);
    let mut pb = PathBuilder::new();
    pb.move_to(l + rad, t);
    pb.line_to(rt - rad, t);
    pb.cubic_to(rt - rad + k, t, rt, t + rad - k, rt, t + rad);
    pb.line_to(rt, b - rad);
    pb.cubic_to(rt, b - rad + k, rt - rad + k, b, rt - rad, b);
    pb.line_to(l + rad, b);
    pb.cubic_to(l + rad - k, b, l, b - rad + k, l, b - rad);
    pb.line_to(l, t + rad);
    pb.cubic_to(l, t + rad - k, l + rad - k, t, l + rad, t);
    pb.close();
    pb.finish()
}

fn line_path(x0: f32, y0: f32, x1: f32, y1: f32) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    pb.finish()
}

/// Odd box widths for three passes approximating a Gaussian with standard deviation `sigma`:
/// ideal width `sqrt(12σ²/3 + 1)`, the first `m` passes at the lower odd width, the rest 2 wider.
pub fn gaussian_box_sizes(sigma: f32) -> [usize; 3] {
    const N: f32 = 3.0;
    if !sigma.is_finite() || sigma <= 0.0 {
        return [1, 1, 1];
    }
    let s2 = sigma * sigma;
    let ideal = (12.0 * s2 / N + 1.0).sqrt();
    let mut wl = (ideal.floor() as usize).max(1);
    if wl.is_multiple_of(2) {
        wl -= 1;
    }
    let wlf = wl as f32;
    let m = ((12.0 * s2 - N * wlf * wlf - 4.0 * N * wlf - 3.0 * N) / (-4.0 * wlf - 4.0)).round();
    let m = m.clamp(0.0, N) as usize;
    [0, 1, 2].map(|i| if i < m { wl } else { wl + 2 })
}

/// Gaussian blur approximation with σ = `sigma_px`, on premultiplied data.
fn blur(pixmap: &mut Pixmap, sigma_px: f32) {
    let (w, h) = (pixmap.width() as usize, pixmap.height() as usize);
    let data = pixmap.data_mut();
    let mut tmp = vec![0u8; data.len()];
    for size in gaussian_box_sizes(sigma_px) {
        let r = (size - 1) / 2;
        if r == 0 {
            continue;
        }
        box_pass(data, &mut tmp, w, h, r, true);
        box_pass(&tmp, data, w, h, r, false);
    }
}

/// One box pass of radius `r` (zero outside the image), along rows or columns. Both run row-major:
/// a column pass keeps one running sum per byte of a row, so it reads memory in order.
fn box_pass(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize, horizontal: bool) {
    if w == 0 || h == 0 {
        return;
    }
    let div = (2 * r + 1) as u32;
    // x / div as (x × inv) >> 24 with inv = ⌈2^24 / div⌉: the error x·(inv·div − 2^24) / 2^24 stays
    // below 1/div for every x ≤ 255·div (a box sum) while div < 256, so the floor is exact
    debug_assert!(
        div < 256,
        "box width {div}: the fixed-point divide is exact only below 256"
    );
    let inv = ((1u64 << 24) + u64::from(div) - 1) / u64::from(div);
    let q = |sum: u32| ((u64::from(sum) * inv) >> 24) as u8;
    if horizontal {
        for (row, out) in src.chunks_exact(w * 4).zip(dst.chunks_exact_mut(w * 4)) {
            let mut sum = [0u32; 4];
            for i in 0..=r.min(w - 1) {
                for c in 0..4 {
                    sum[c] += u32::from(row[i * 4 + c]);
                }
            }
            for i in 0..w {
                for c in 0..4 {
                    out[i * 4 + c] = q(sum[c]);
                }
                if i + r + 1 < w {
                    for c in 0..4 {
                        sum[c] += u32::from(row[(i + r + 1) * 4 + c]);
                    }
                }
                if i >= r {
                    for c in 0..4 {
                        sum[c] -= u32::from(row[(i - r) * 4 + c]);
                    }
                }
            }
        }
        return;
    }
    let stride = w * 4;
    let mut sum = vec![0u32; stride];
    for y in 0..=r.min(h - 1) {
        for (s, &v) in sum.iter_mut().zip(&src[y * stride..(y + 1) * stride]) {
            *s += u32::from(v);
        }
    }
    for y in 0..h {
        for (d, &s) in dst[y * stride..(y + 1) * stride].iter_mut().zip(&sum) {
            *d = q(s);
        }
        if y + r + 1 < h {
            for (s, &v) in sum.iter_mut().zip(&src[(y + r + 1) * stride..(y + r + 2) * stride]) {
                *s += u32::from(v);
            }
        }
        if y >= r {
            for (s, &v) in sum.iter_mut().zip(&src[(y - r) * stride..(y - r + 1) * stride]) {
                *s -= u32::from(v);
            }
        }
    }
}

/// Premultiplied rgba → straight, in place: `c / (a / 255) + 0.5` truncated, exactly as tiny-skia
/// rounds, through a per-alpha table; runs of one pixel (the graph ground) are converted once.
fn demultiply(data: &mut [u8]) {
    static TABLE: std::sync::LazyLock<Vec<[u8; 256]>> = std::sync::LazyLock::new(|| {
        (0..=255u32)
            .map(|a| {
                std::array::from_fn(|c| {
                    let a = f64::from(a) / 255.0;
                    if a == 0.0 {
                        0
                    } else {
                        ((c as f64 / a + 0.5) as u32).min(255) as u8
                    }
                })
            })
            .collect()
    });
    let table = &*TABLE;
    let mut last = ([0u8; 4], [0u8; 4]);
    for p in data.as_chunks_mut::<4>().0 {
        if p[3] == 255 {
            continue;
        }
        if *p == last.0 {
            *p = last.1;
            continue;
        }
        let t = &table[usize::from(p[3])];
        let out = [t[usize::from(p[0])], t[usize::from(p[1])], t[usize::from(p[2])], p[3]];
        last = (*p, out);
        *p = out;
    }
}

// a pixmap built on the caller's buffer allocation
fn take_pixmap(buf: &mut RgbaImage, width: u32, height: u32) -> Option<Pixmap> {
    let size = IntSize::from_wh(width, height)?;
    let len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    let mut data = std::mem::take(&mut buf.data);
    data.clear();
    data.resize(len, 0);
    Pixmap::from_vec(data, size)
}

/// The device px wholly inside a plot rect (rounded inward) and the image, so a clip to it never
/// lets anything past the plot edge.
fn device_rect(r: PlotRect, scale: f32, width: u32, height: u32) -> Option<IntRect> {
    let s = f64::from(scale);
    let x0 = (r.x * s).ceil().max(0.0);
    let y0 = (r.y * s).ceil().max(0.0);
    let x1 = ((r.x + r.w) * s).floor().min(f64::from(width));
    let y1 = ((r.y + r.h) * s).floor().min(f64::from(height));
    IntRect::from_ltrb(x0 as i32, y0 as i32, x1 as i32, y1 as i32)
}

// mask covering the plot rect in device px. `None`
// also when it covers the whole image (a scrolled graph's plot fills its raster): such a mask clips
// nothing and only makes every masked stroke about twice as slow
fn plot_mask(width: u32, height: u32, plot: PlotRect, scale: f32) -> Option<Mask> {
    let s = f64::from(scale);
    let covers = plot.x * s <= 0.0
        && plot.y * s <= 0.0
        && (plot.x + plot.w) * s >= f64::from(width)
        && (plot.y + plot.h) * s >= f64::from(height);
    if covers {
        return None;
    }
    let mut mask = Mask::new(width, height)?;
    let r = tiny_skia::Rect::from_xywh(plot.x as f32, plot.y as f32, plot.w as f32, plot.h as f32)?;
    mask.fill_path(
        &PathBuilder::from_rect(r),
        FillRule::Winding,
        false,
        Transform::from_scale(scale, scale),
    );
    Some(mask)
}

/// Renders a line graph to a `width_px × height_px` straight-RGBA image; `scale` = device px per
/// device-independent px.
pub fn render_graph(spec: &GraphSpec, palette: &Palette, width_px: u32, height_px: u32, scale: f32) -> RgbaImage {
    let mut img = RgbaImage::default();
    render_graph_into(&mut img, spec, palette, width_px, height_px, scale);
    img
}

/// [`render_graph`] into a caller-owned image, reusing its buffer. A zero size leaves it empty.
pub fn render_graph_into(
    out: &mut RgbaImage,
    spec: &GraphSpec,
    palette: &Palette,
    width_px: u32,
    height_px: u32,
    scale: f32,
) {
    let Some(mut pm) = take_pixmap(out, width_px, height_px) else {
        out.clear();
        return;
    };
    let scale = sane_scale(scale);
    pm.fill(color(palette.graph_bg.with_alpha(GROUND_ALPHA)));
    let ts = Transform::from_scale(scale, scale);
    let geo = spec.geometry(width_px, height_px, scale);
    let plot = geo.plot;
    let over = spec.overscan_dip();
    // the drawn area: plot plus overscan; a source rectangle clips it to the plot when shown
    let drawn = PlotRect::new(plot.x, plot.y, plot.w + over, plot.h);
    let has_plot = plot.is_finite() && plot.w > 0.0 && plot.h > 0.0;
    if spec.show_grid && has_plot {
        draw_grid(&mut pm, &geo, over, palette, scale);
    }
    // the plot clip in device px, as a rect for the glow and a mask for the strokes
    let clip_rect = has_plot
        .then(|| device_rect(drawn, scale, width_px, height_px))
        .flatten();
    let clip = if has_plot {
        plot_mask(width_px, height_px, drawn, scale)
    } else {
        None
    };
    let hc = palette.high_contrast;
    let line_w: f32 = if hc { 2.0 } else { 1.0 };
    // values map into the headroom-inset rect; time keeps the plot's x geometry
    let line_geo = GraphGeometry {
        plot: spec.line_rect(width_px, height_px, scale, hc),
        ..geo
    };
    let mut markers = Vec::new();
    for (k, s) in spec.series.iter().take(3).enumerate() {
        let built = build_series_path(s.points, s.range, &line_geo);
        let Some(path) = to_skia_path(&built.cmds) else {
            continue;
        };
        let line_color = s.color.unwrap_or(palette.series[k]);
        let glow_color = s.glow_color.unwrap_or(palette.series_glow[k]);
        // high contrast turns glow off.
        if !hc && let Some(glow) = glow_pass(s, spec.bloom, line_w) {
            draw_glow(&mut pm, &path, glow_color, glow, scale, clip_rect);
        }
        let stroke = Stroke {
            width: line_w,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        // a secondary series is filled down to the floor rather than dashed as
        // dashedSummaryGraphLines would (dashes drawn in time are squeezed where older history is compressed,
        // and dashes look broken)
        if let Some(alpha) = s.area
            && let Some(area) = to_skia_area(&built.cmds, plot.y + plot.h)
        {
            let fill = line_color.with_alpha(line_color.a * alpha);
            pm.fill_path(
                &area,
                &paint(fill, BlendMode::SourceOver),
                FillRule::Winding,
                ts,
                clip.as_ref(),
            );
        }
        pm.stroke_path(
            &path,
            &paint(line_color, BlendMode::SourceOver),
            &stroke,
            ts,
            clip.as_ref(),
        );
        // the marker: only when the newest point is in the plot.
        // an overscanned image is scrolled between samples, so its newest point lies right of
        // the plot; a marker there slides into view at the right edge and vanishes at every upload.
        // kitty graphs always have overscan, so they never draw the marker
        if s.marker
            && over <= 0.0
            && built.point_count >= 2
            && let Some((x, y)) = built.last_point
            && plot.contains(x, y)
        {
            markers.push((x as f32, y as f32));
        }
    }
    for (x, y) in markers {
        draw_marker(&mut pm, x, y, palette, ts, clip.as_ref());
    }
    if spec.show_frame && has_plot && over > 0.0 {
        // a scrolled image has no fixed left / right edge; only top and bottom are framed
        let stroke = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        let (x0, x1) = (drawn.x as f32, (drawn.x + drawn.w) as f32);
        for y in [plot.y as f32 + 0.5, (plot.y + plot.h) as f32 - 0.5] {
            if let Some(p) = line_path(x0, y, x1, y) {
                pm.stroke_path(&p, &paint(palette.frame, BlendMode::SourceOver), &stroke, ts, None);
            }
        }
    } else if spec.show_frame && has_plot {
        let r = Rect::new(
            plot.x as f32 + 0.5,
            plot.y as f32 + 0.5,
            plot.w as f32 - 1.0,
            plot.h as f32 - 1.0,
        );
        if let Some(p) = round_rect(r, 0.0) {
            let stroke = Stroke {
                width: 1.0,
                ..Stroke::default()
            };
            pm.stroke_path(&p, &paint(palette.frame, BlendMode::SourceOver), &stroke, ts, None);
        }
    }
    out.store(pm);
}

#[derive(Debug, Clone, Copy)]
struct GlowPass {
    opacity: f32,
    /// Blur radius used as σ, device-independent px.
    sigma: f32,
    /// Stroke width, device-independent px.
    width: f32,
    /// Downward offset, device-independent px.
    dy: f32,
}

/// The glow underlay of series `s` at bloom multiplier `bloom`; `None` when it draws nothing.
fn glow_pass(s: &SeriesSpec, bloom: f32, line_w: f32) -> Option<GlowPass> {
    if bloom.is_nan() || bloom <= 0.0 {
        return None;
    }
    let g = match s.downward_bloom {
        Some(d) => GlowPass {
            opacity: (d.strength * bloom).min(1.0),
            sigma: d.blur,
            width: (2.0 * line_w).max(3.0),
            dy: d.dy,
        },
        None => GlowPass {
            opacity: (0.576 * s.glow_strength * bloom).min(1.0),
            sigma: (1.6 * line_w).max(2.0),
            width: (2.2 * line_w).max(3.0),
            dy: 0.0,
        },
    };
    (g.opacity > 0.0).then_some(g)
}

/// Glow fades to this alpha (of 255) at the frame edge.
const GLOW_EDGE_ALPHA: f32 = 3.0;

/// How far (device px) the glow of a horizontal line reaches from its centre before its alpha falls
/// under [`GLOW_EDGE_ALPHA`]: the stroke's coverage profile through the same three box passes as
/// [`blur`], scaled by the pass opacity, plus any downward offset.
fn glow_reach_px(g: GlowPass, scale: f32) -> f32 {
    let half = scale * g.width / 2.0;
    let boxes = gaussian_box_sizes(scale * g.sigma);
    let r: usize = boxes.iter().map(|b| (b - 1) / 2).sum();
    let c = r + half.ceil() as usize + 2;
    let n = 2 * c + 1;
    // pixel-centre coverage of the stroke band [-half, half] around row c
    let mut f: Vec<f32> = (0..n)
        .map(|i| (half + 0.5 - (i as f32 - c as f32).abs()).clamp(0.0, 1.0))
        .collect();
    for b in boxes {
        let br = (b - 1) / 2;
        f = (0..n)
            .map(|i| f[i.saturating_sub(br)..(i + br + 1).min(n)].iter().sum::<f32>() / b as f32)
            .collect();
    }
    let reach = (0..n)
        .filter(|&i| g.opacity * f[i] * 255.0 > GLOW_EDGE_ALPHA)
        .map(|i| c.abs_diff(i) as f32)
        .fold(0.0, f32::max);
    // the inset is symmetric: a downward offset lengthens the reach below the line
    reach + (g.dy * scale).abs() + 1.0
}

/// Factor the glow layer is reduced by per axis: the largest power of two (up to 4) that keeps the blur
/// σ at least [`GLOW_MIN_SIGMA`] layer px, so the blurred glow upsamples smoothly.
fn glow_reduction(sigma_px: f32) -> u32 {
    [4, 2]
        .into_iter()
        .find(|&f| sigma_px / f as f32 >= GLOW_MIN_SIGMA)
        .unwrap_or(1)
}

/// Smallest blur σ (layer px) of a reduced glow layer.
const GLOW_MIN_SIGMA: f32 = 1.0;

/// Blurred additive copy of the stroke.
/// stroke width as given, composited with "plus" at the pass opacity.
// the glow is low-frequency, so it is drawn on a layer reduced `glow_reduction` times per axis
// (stroke width and σ scaled down alike, which matches a box-downsampled full-size stroke up to its
// anti-aliasing) and composited back with a bilinear upscale: the same light within a few levels at a
// fraction of the cost
fn draw_glow(pm: &mut Pixmap, path: &tiny_skia::Path, c: Rgba, g: GlowPass, scale: f32, clip: Option<IntRect>) {
    draw_glow_at(pm, path, c, g, scale, clip, glow_reduction(scale * g.sigma));
}

// the glow on a layer reduced `factor` times per axis, added inside `clip` (device px)
fn draw_glow_at(
    pm: &mut Pixmap,
    path: &tiny_skia::Path,
    c: Rgba,
    g: GlowPass,
    scale: f32,
    clip: Option<IntRect>,
    factor: u32,
) {
    let sigma = scale * g.sigma;
    let f = factor as f32;
    let b = path.bounds();
    let margin = scale * g.width / 2.0 + 3.0 * sigma + 1.0;
    let dy = g.dy * scale;
    // the layer's corners on the reduced grid, so it lands on whole device px
    let snap_down = |v: f32| ((v / f).floor() * f).max(0.0);
    let snap_up = |v: f32, max: f32| ((v / f).ceil() * f).min((max / f).ceil() * f);
    let left = snap_down(b.left() * scale - margin);
    let top = snap_down(b.top() * scale + dy - margin);
    let right = snap_up(b.right() * scale + margin, pm.width() as f32);
    let bottom = snap_up(b.bottom() * scale + dy + margin, pm.height() as f32);
    if right <= left || bottom <= top {
        return;
    }
    let Some(mut layer) = Pixmap::new(((right - left) / f) as u32, ((bottom - top) / f) as u32) else {
        return;
    };
    let stroke = Stroke {
        width: g.width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    let layer_ts = Transform::from_scale(scale / f, scale / f).post_translate(-left / f, (dy - top) / f);
    layer.stroke_path(path, &paint(c, BlendMode::SourceOver), &stroke, layer_ts, None);
    blur(&mut layer, sigma / f);
    add_upscaled(pm, &layer, (left as u32, top as u32), factor, g.opacity, clip);
}

/// Adds premultiplied `layer`, scaled up `factor` times bilinearly (pixel centres aligned) with its top
/// left at `origin`, into `pm` at `opacity`, clamped ("plus" blend), inside `clip`.
fn add_upscaled(pm: &mut Pixmap, layer: &Pixmap, origin: (u32, u32), factor: u32, opacity: f32, clip: Option<IntRect>) {
    let (lw, lh) = (layer.width() as usize, layer.height() as usize);
    if lw == 0 || lh == 0 {
        return;
    }
    let f = factor.max(1) as usize;
    let (pw, ph) = (pm.width() as usize, pm.height() as usize);
    let (mut x0, mut y0) = (origin.0 as usize, origin.1 as usize);
    let (mut x1, mut y1) = ((x0 + lw * f).min(pw), (y0 + lh * f).min(ph));
    if let Some(c) = clip {
        x0 = x0.max(c.x().max(0) as usize);
        y0 = y0.max(c.y().max(0) as usize);
        x1 = x1.min(c.right().max(0) as usize);
        y1 = y1.min(c.bottom().max(0) as usize);
    }
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let op = (opacity.clamp(0.0, 1.0) * 256.0).round() as u32;
    // per destination column: the two layer columns and the weight of the right one (of 256)
    let tap = |d: usize, n: usize| {
        let s = (d as f32 + 0.5) / f as f32 - 0.5;
        let i = s.floor().max(0.0) as usize;
        let w = ((s - s.floor()) * 256.0).round() as u32;
        let (a, b) = (i.min(n - 1), (i + 1).min(n - 1));
        if s < 0.0 { (0, 0, 0) } else { (a, b, w) }
    };
    let cols: Vec<(usize, usize, u32)> = (x0..x1).map(|x| tap(x - origin.0 as usize, lw)).collect();
    let src: Vec<u32> = layer
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| u32::from_le_bytes(*p))
        .collect();
    // layer rows that are all zero add nothing
    let empty: Vec<bool> = src.chunks_exact(lw).map(|r| r.iter().all(|&p| p == 0)).collect();
    let dst = pm.data_mut();
    for y in y0..y1 {
        let (ya, yb, wy) = tap(y - origin.1 as usize, lh);
        if empty[ya] && empty[yb] {
            continue;
        }
        let (ra, rb) = (&src[ya * lw..(ya + 1) * lw], &src[yb * lw..(yb + 1) * lw]);
        let out = &mut dst[(y * pw + x0) * 4..(y * pw + x1) * 4];
        for (d, &(a, b, wx)) in out.as_chunks_mut::<4>().0.iter_mut().zip(&cols) {
            let (p00, p01, p10, p11) = (ra[a], ra[b], rb[a], rb[b]);
            if p00 | p01 | p10 | p11 == 0 {
                continue;
            }
            for (c, dc) in d.iter_mut().enumerate() {
                let v = |p: u32| (p >> (8 * c)) & 0xff;
                let top = v(p00) * (256 - wx) + v(p01) * wx;
                let bot = v(p10) * (256 - wx) + v(p11) * wx;
                let s = (top * (256 - wy) + bot * wy) >> 16;
                *dc = (u32::from(*dc) + ((s * op + 128) >> 8)).min(255) as u8;
            }
        }
    }
}

fn draw_marker(pm: &mut Pixmap, x: f32, y: f32, palette: &Palette, ts: Transform, clip: Option<&Mask>) {
    let mut pb = PathBuilder::new();
    pb.move_to(x, y - 6.0);
    pb.line_to(x - 6.0, y);
    pb.line_to(x, y + 6.0);
    pb.close();
    let Some(p) = pb.finish() else {
        return;
    };
    pm.fill_path(
        &p,
        &paint(palette.marker_fill, BlendMode::SourceOver),
        FillRule::Winding,
        ts,
        clip,
    );
    let stroke = Stroke {
        width: 1.3,
        line_join: LineJoin::Miter,
        ..Stroke::default()
    };
    pm.stroke_path(
        &p,
        &paint(palette.marker_outline, BlendMode::SourceOver),
        &stroke,
        ts,
        clip,
    );
}

/// Smallest gap (device-independent px) between vertical grid lines in compressed history.
const MIN_GRID_GAP_DIP: f64 = 12.0;

fn draw_grid(pm: &mut Pixmap, geo: &GraphGeometry, overscan: f64, palette: &Palette, scale: f32) {
    let plot = geo.plot;
    let stroke = Stroke {
        width: 1.0,
        ..Stroke::default()
    };
    let a0 = palette.grid.a;
    // crisp 1 device-px lines at pixel centres
    let snap = |v: f64| ((v * f64::from(scale)).floor() + 0.5) as f32;
    let (top, bottom) = (snap(plot.y), snap(plot.y + plot.h - 1.0 / f64::from(scale)));
    let (left, right) = (snap(plot.x), snap(plot.x + plot.w + overscan - 1.0 / f64::from(scale)));
    let live = geo.live_span_ns();
    let period = geo.ns_per_pixel.saturating_mul(36);
    if geo.shown_ns != 0 && period != 0 && live > 0.0 {
        let map = TimeMap::new(geo.multiplier);
        let soft = !map.is_linear();
        let soft_stroke = Stroke {
            width: 2.0,
            ..Stroke::default()
        };
        let phase = geo.shown_ns % period;
        let limit = geo.visible_span_ns() + period as f64;
        // lines newer than `shown` fall in the overscan (negative age, linear)
        let ahead = (overscan * geo.ns_per_pixel as f64 / period as f64).ceil() as i64;
        for i in -ahead..4096 {
            let age_ns = phase as f64 + i as f64 * period as f64;
            if age_ns > limit {
                break;
            }
            let x = plot.x + plot.w - plot.w * map.distance(age_ns / live);
            if !x.is_finite() || x < plot.x {
                break;
            }
            if x > plot.x + plot.w + overscan {
                continue;
            }
            let t = ((x - plot.x) / plot.w).clamp(0.0, 1.0) as f32;
            let mut alpha = 0.06 + (a0 - 0.06) * t * t;
            // where history is compressed the lines crowd together (a few px apart in the
            // oldest quarter), so they are thinned in screen space to about MIN_GRID_GAP_DIP apart:
            // line n has level = trailing zeros of n, and the stride 2^j needed at x is
            // j = log2(gap · density / period). Lines stay anchored to time; a line fades out over one
            // level as it drifts into denser history, so nothing pops between samples
            if soft {
                let n = (geo.shown_ns / period) as i64 - i;
                let level = if n == 0 { 63.0 } else { f64::from(n.trailing_zeros()) };
                let d = (plot.x + plot.w - x) / plot.w;
                let j = (MIN_GRID_GAP_DIP * map.density(d) / 36.0).log2();
                let keep = (level + 1.0 - j).clamp(0.0, 1.0) as f32;
                if keep <= 0.0 {
                    continue;
                }
                alpha *= keep;
            }
            // with compressed history the raster is warped to fractional source positions between
            // samples, which splits a crisp 1 px line over two columns by the fraction, so it pulses as it
            // drifts; a line two device px wide at half alpha (the same ink as one crisp px) keeps its
            // ink and look under that linear resampling
            let (xs, c, st) = if soft {
                (
                    (x * f64::from(scale)).round() as f32,
                    palette.grid.with_alpha(alpha / 2.0),
                    &soft_stroke,
                )
            } else {
                (snap(x), palette.grid.with_alpha(alpha), &stroke)
            };
            fill_line(pm, (xs, top, xs, bottom), st.width, c);
        }
    }
    let mut y = plot.y;
    while y <= plot.y + plot.h {
        let ys = snap(y);
        fill_line(pm, (left, ys, right, ys), stroke.width, palette.grid);
        y += 18.0;
    }
}

/// An axis-aligned butt-capped line `width` px wide, device px: the rectangle its stroke covers,
/// blended directly (source over, one premultiplied colour), with partial coverage at its edges.
fn fill_line(pm: &mut Pixmap, (x0, y0, x1, y1): (f32, f32, f32, f32), width: f32, c: Rgba) {
    let h = width / 2.0;
    let (l, t, r, b) = if x0 == x1 {
        (x0 - h, y0.min(y1), x0 + h, y0.max(y1))
    } else {
        (x0.min(x1), y0 - h, x0.max(x1), y0 + h)
    };
    fill_rect_cov(pm, (l, t, r, b), c);
}

/// Source-over fill of the rect `[l, r) × [t, b)` (device px, fractional) in `c`, each pixel weighted
/// by how much of it the rect covers.
fn fill_rect_cov(pm: &mut Pixmap, (l, t, r, b): (f32, f32, f32, f32), c: Rgba) {
    let (pw, ph) = (pm.width() as f32, pm.height() as f32);
    let (l, t, r, b) = (l.max(0.0), t.max(0.0), r.min(pw), b.min(ph));
    if !(l < r && t < b) {
        return;
    }
    let [cr, cg, cb, ca] = c.to_rgba8();
    let cover = |lo: f32, hi: f32, i: f32| (hi.min(i + 1.0) - lo.max(i)).clamp(0.0, 1.0);
    let (xs, xe) = (l.floor() as usize, r.ceil() as usize);
    let (ys, ye) = (t.floor() as usize, b.ceil() as usize);
    let xcov: Vec<f32> = (xs..xe).map(|x| cover(l, r, x as f32)).collect();
    let stride = pm.width() as usize * 4;
    let data = pm.data_mut();
    for y in ys..ye {
        let yc = cover(t, b, y as f32);
        for (k, &xc) in xcov.iter().enumerate() {
            // premultiplied source at this coverage, over the premultiplied destination
            let a = f32::from(ca) / 255.0 * xc * yc;
            if a <= 0.0 {
                continue;
            }
            let i = y * stride + (xs + k) * 4;
            let inv = 1.0 - a;
            let px = &mut data[i..i + 4];
            for (d, s) in px.iter_mut().zip([cr, cg, cb, 255]) {
                *d = (f32::from(s) * a + f32::from(*d) * inv + 0.5).min(255.0) as u8;
            }
        }
    }
}

/// A segmented bar meter, for the VFD meter painter ([`render_meter`]) or the skin meter painter
/// ([`render_skin_meter`]).
#[derive(Debug, Clone, PartialEq)]
pub struct MeterSpec<'a> {
    /// Percent; `None` lights nothing.
    pub value_pct: Option<f64>,
    pub orientation: Orientation,
    /// Sub-columns across the bar.
    pub split: usize,
    /// Positional palette (VFD: 16 steps; skin: continuous ramp) instead of the palette ramp.
    pub positional: bool,
    /// Bloom multiplier b; 0 disables halos.
    pub bloom: f32,
    /// Skip halo, gloss and edge.
    pub flat: bool,
    /// Gloss weight w (VFD only).
    pub gloss: f32,
    /// Fill a ground plate behind the segments (skin painter only).
    pub ground: bool,
    /// Per-segment intensities (phosphor decay); overrides `value_pct` lighting when set (VFD only).
    pub intensities: Option<&'a [f32]>,
}

impl Default for MeterSpec<'_> {
    fn default() -> Self {
        Self {
            value_pct: None,
            orientation: Orientation::Horizontal,
            split: 1,
            positional: false,
            bloom: 0.6,
            flat: false,
            gloss: 1.0,
            ground: false,
            intensities: None,
        }
    }
}

fn image_rect(width_px: u32, height_px: u32, scale: f32) -> Rect {
    let scale = sane_scale(scale);
    Rect::new(0.0, 0.0, width_px as f32 / scale, height_px as f32 / scale)
}

/// VFD segment layout used by [`render_meter`] for an image of this size, so callers can compute
/// phosphor intensities per segment.
pub fn meter_layout(spec: &MeterSpec, width_px: u32, height_px: u32, scale: f32) -> SegmentLayout {
    SegmentLayout::vfd(image_rect(width_px, height_px, scale), spec.orientation, spec.split)
}

/// Skin painter layout, ground inset applied when set.
pub fn skin_meter_layout(spec: &MeterSpec, width_px: u32, height_px: u32, scale: f32) -> SegmentLayout {
    let mut r = image_rect(width_px, height_px, scale);
    if spec.ground {
        r = r.outset(-GROUND_INSET);
    }
    SegmentLayout::new(r, spec.orientation, spec.split)
}

fn fill_round(pm: &mut Pixmap, r: Rect, radius: f32, c: Rgba, blend: BlendMode, ts: Transform) {
    if let Some(p) = round_rect(r, radius) {
        pm.fill_path(&p, &paint(c, blend), FillRule::Winding, ts, None);
    }
}

/// VFD meter painter (in-app meters) to straight RGBA.
pub fn render_meter(spec: &MeterSpec, palette: &Palette, width_px: u32, height_px: u32, scale: f32) -> RgbaImage {
    let mut img = RgbaImage::default();
    render_meter_into(&mut img, spec, palette, width_px, height_px, scale);
    img
}

/// [`render_meter`] into a caller-owned image, reusing its buffer. A zero size leaves it empty.
pub fn render_meter_into(
    out: &mut RgbaImage,
    spec: &MeterSpec,
    palette: &Palette,
    width_px: u32,
    height_px: u32,
    scale: f32,
) {
    let Some(mut pm) = take_pixmap(out, width_px, height_px) else {
        out.clear();
        return;
    };
    let scale = sane_scale(scale);
    let ts = Transform::from_scale(scale, scale);
    pm.fill(color(palette.meter_bg.with_alpha(GROUND_ALPHA)));
    let layout = meter_layout(spec, width_px, height_px, scale);
    let n = layout.count;
    let lit = lit_count(spec.value_pct, n);
    let intensity = |i: usize| match spec.intensities {
        Some(a) => {
            let v = a.get(i).copied().unwrap_or(0.0);
            if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
        }
        None => {
            if i < lit {
                1.0
            } else {
                0.0
            }
        }
    };
    // derived colours once per segment.
    let derived: Vec<_> = (0..n)
        .map(|i| {
            let tint = if spec.positional {
                vfd_positional(i, n)
            } else {
                palette.meter_lit(i, n)
            };
            palette.vfd_colors(tint)
        })
        .collect();
    let glow_on = spec.bloom > 0.0 && !spec.flat && !palette.high_contrast;

    // step 1: ghosts
    for (i, d) in derived.iter().enumerate() {
        if intensity(i) >= 1.0 {
            continue;
        }
        for j in 0..layout.split {
            fill_round(
                &mut pm,
                layout.cell(i, j),
                VFD_RADIUS,
                d.ghost,
                BlendMode::SourceOver,
                ts,
            );
        }
    }
    // step 2: halos; all halos before any core so cores stay crisp
    if glow_on {
        for (i, d) in derived.iter().enumerate() {
            let a = intensity(i);
            if a <= 0.0 {
                continue;
            }
            for (outset, s) in VFD_HALO_PASSES {
                let c = d.lit.with_alpha(vfd_halo_alpha(a, spec.bloom, s, d.lit.a));
                for j in 0..layout.split {
                    fill_round(
                        &mut pm,
                        layout.cell(i, j).outset(outset),
                        outset + 1.0,
                        c,
                        BlendMode::Plus,
                        ts,
                    );
                }
            }
        }
    }
    // steps 3–5: core, gloss, edge
    for (i, d) in derived.iter().enumerate() {
        let a = intensity(i);
        if a <= 0.0 {
            continue;
        }
        for j in 0..layout.split {
            let cell = layout.cell(i, j);
            let Some(core) = round_rect(cell, VFD_RADIUS) else {
                continue;
            };
            let c = d.lit.with_alpha(a * d.lit.a);
            pm.fill_path(&core, &paint(c, BlendMode::SourceOver), FillRule::Winding, ts, None);
            if spec.flat {
                continue;
            }
            draw_gloss(&mut pm, &core, cell, d.glow, a * spec.gloss, ts);
            if let Some(edge) = round_rect(cell.outset(-VFD_EDGE_INSET), VFD_RADIUS) {
                let stroke = Stroke {
                    width: VFD_EDGE_WIDTH,
                    ..Stroke::default()
                };
                let pt = paint(d.edge.with_alpha(a), BlendMode::SourceOver);
                pm.stroke_path(&edge, &pt, &stroke, ts, None);
            }
        }
    }
    out.store(pm);
}

/// Skin meter painter (popout quadrant tiles) to straight RGBA: optional ground, cells with the
/// skin geometry, one halo per lit cell, lit state switches at once. `unlit_alpha` is the alpha of
/// the skin's `unlit` colour.
pub fn render_skin_meter(
    spec: &MeterSpec,
    palette: &Palette,
    unlit_alpha: f32,
    width_px: u32,
    height_px: u32,
    scale: f32,
) -> RgbaImage {
    let mut img = RgbaImage::default();
    let Some(mut pm) = take_pixmap(&mut img, width_px, height_px) else {
        return img;
    };
    let scale = sane_scale(scale);
    let ts = Transform::from_scale(scale, scale);
    if spec.ground {
        // the rounded plate replaces the image ground, translucent like it; corners stay clear
        let r = image_rect(width_px, height_px, scale);
        let plate = palette.shadow.with_alpha(GROUND_ALPHA);
        fill_round(&mut pm, r, GROUND_RADIUS, plate, BlendMode::SourceOver, ts);
    } else {
        pm.fill(color(palette.meter_bg.with_alpha(GROUND_ALPHA)));
    }
    let layout = skin_meter_layout(spec, width_px, height_px, scale);
    let n = layout.count;
    let lit = lit_count(spec.value_pct, n);
    let halo_on = !spec.flat && spec.bloom > 0.0 && !palette.high_contrast;
    for i in 0..n {
        let c = if spec.positional {
            skin_positional(i, n)
        } else {
            palette.meter_lit(i, n)
        };
        for j in 0..layout.split {
            let cell = layout.cell(i, j);
            if i < lit {
                if halo_on {
                    let h = c.with_alpha(skin_halo_alpha(spec.bloom));
                    fill_round(
                        &mut pm,
                        cell.outset(SKIN_HALO_OUTSET),
                        SKIN_HALO_RADIUS,
                        h,
                        BlendMode::SourceOver,
                        ts,
                    );
                }
                fill_round(&mut pm, cell, CELL_RADIUS, c, BlendMode::SourceOver, ts);
            } else {
                // unlit keeps the hue with the unlit alpha.
                fill_round(
                    &mut pm,
                    cell,
                    CELL_RADIUS,
                    c.with_alpha(unlit_alpha),
                    BlendMode::SourceOver,
                    ts,
                );
            }
        }
    }
    img.store(pm);
    img
}

fn draw_gloss(pm: &mut Pixmap, core: &tiny_skia::Path, cell: Rect, c: Rgba, weight: f32, ts: Transform) {
    if weight.is_nan() || weight <= 0.0 {
        return;
    }
    let stops = VFD_GLOSS_STOPS
        .iter()
        .map(|&(pos, k)| GradientStop::new(pos, color(c.with_alpha(k * weight))))
        .collect();
    let Some(shader) = LinearGradient::new(
        Point::from_xy(cell.x, cell.y),
        Point::from_xy(cell.x, cell.y + cell.h),
        stops,
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    let pt = Paint {
        shader,
        blend_mode: BlendMode::Plus,
        anti_alias: true,
        ..Paint::default()
    };
    pm.fill_path(core, &pt, FillRule::Winding, ts, None);
}

/// CRT scanlines, multiplies RGB of every other pixel row (starting at `phase`) by `factor`.
pub fn apply_scanlines(img: &mut RgbaImage, factor: f32, phase: u32) {
    let factor = if factor.is_finite() {
        factor.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let stride = img.width as usize * 4;
    if stride == 0 {
        return;
    }
    let start = (phase % 2) as usize;
    for row in img.data.chunks_exact_mut(stride).skip(start).step_by(2) {
        for px in row.as_chunks_mut::<4>().0 {
            for v in &mut px[..3] {
                *v = (f32::from(*v) * factor).round() as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The glow of `path` composited over a black pixmap, through the real (reduced) path or at full
    /// resolution (factor 1).
    fn glow_only(path: &tiny_skia::Path, g: GlowPass, scale: f32, w: u32, h: u32, exact: bool) -> Pixmap {
        let mut pm = Pixmap::new(w, h).unwrap();
        pm.fill(tiny_skia::Color::BLACK);
        let c = Palette::phosphor().series_glow[0];
        if exact {
            draw_glow_at(&mut pm, path, c, g, scale, None, 1);
        } else {
            draw_glow(&mut pm, path, c, g, scale, None);
        }
        pm
    }

    #[test]
    fn demultiply_matches_tiny_skia() {
        let mut pm = Pixmap::new(256, 256).unwrap();
        for (i, p) in pm.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (a, c) = ((i / 256) as u8, (i % 256) as u8);
            let c = c.min(a);
            *p = [c, c / 2, a - c, a];
        }
        let want = pm.clone().take_demultiplied();
        let mut got = pm.take();
        demultiply(&mut got);
        assert_eq!(got, want);
    }

    #[test]
    fn reduced_glow_matches_the_full_resolution_glow() {
        // the glow at the default bloom, across scales and a
        // steep, a flat and a compressed line
        let (points, shown) = big_graph_points();
        for scale in [1.0f32, 1.5, 2.0] {
            let (w, h) = ((400.0 * scale) as u32, (160.0 * scale) as u32);
            let mut spec = big_spec(&points, shown);
            spec.overscan = 0.0;
            let geo = spec.geometry(w, h, scale);
            let built = build_series_path(&points, AxisRange::PERCENT, &geo);
            let path = to_skia_path(&built.cmds).unwrap();
            for line_w in [1.0f32, 2.0] {
                let g = glow_pass(&spec.series[0], spec.bloom, line_w).unwrap();
                assert!(
                    glow_reduction(scale * g.sigma) > 1,
                    "scale {scale}: the glow is reduced"
                );
                let got = glow_only(&path, g, scale, w, h, false);
                let want = glow_only(&path, g, scale, w, h, true);
                let n = (w * h) as usize;
                let bad = got
                    .data()
                    .chunks(4)
                    .zip(want.data().chunks(4))
                    .filter(|(a, b)| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 6))
                    .count();
                let worst = got
                    .data()
                    .iter()
                    .zip(want.data())
                    .map(|(a, b)| a.abs_diff(*b))
                    .max()
                    .unwrap();
                assert!(
                    bad * 100 <= n,
                    "scale {scale} w {line_w}: {bad} of {n} px differ by > 6 (worst {worst})"
                );
            }
        }
    }

    /// The Performance page's main CPU graph at a 1400×900 window: 1136×765 px plus a 20 px overscan,
    /// m = 15, a sample every 16 px, glow at the default bloom.
    fn big_graph_points() -> (VecDeque<HistPoint>, u64) {
        let shown = 1000 * 500_000_000;
        let points = (0..=shown / 500_000_000 + 1)
            .map(|k| HistPoint::value(k * 500_000_000, 50.0 + 30.0 * (k as f64 * 0.7).sin()))
            .collect();
        (points, shown)
    }

    fn big_spec(points: &VecDeque<HistPoint>, shown: u64) -> GraphSpec<'_> {
        let mut spec = GraphSpec::new(shown, 500_000_000 / 16);
        spec.multiplier = 15;
        spec.overscan = 20.0;
        spec.series = vec![SeriesSpec::new(points, AxisRange::PERCENT)];
        spec
    }

    #[test]
    fn a_plot_filling_the_image_needs_no_mask() {
        // a scrolled graph's plot covers its whole raster: no mask, and the pixels a full mask gives
        let (points, shown) = big_graph_points();
        let spec = big_spec(&points, shown);
        let (w, h) = (300u32, 120u32);
        let whole = PlotRect::new(0.0, 0.0, 300.0, 120.0);
        assert!(plot_mask(w, h, whole, 1.0).is_none());
        assert!(plot_mask(w, h, PlotRect::new(0.0, 0.0, 600.0, 240.0), 0.5).is_none());
        // a fractional edge short of the image keeps the mask
        assert!(plot_mask(w, h, PlotRect::new(0.0, 0.0, 199.9, 80.0), 1.5).is_some());
        let inset = plot_mask(w, h, PlotRect::new(4.0, 0.0, 296.0, 120.0), 1.0).expect("a plot inside the image");
        assert!(inset.data().contains(&0));
        let geo = GraphGeometry {
            plot: whole,
            ..spec.geometry(w, h, 1.0)
        };
        let path = to_skia_path(&build_series_path(&points, AxisRange::PERCENT, &geo).cmds).unwrap();
        let full = {
            let mut m = Mask::new(w, h).unwrap();
            m.data_mut().fill(255);
            m
        };
        let stroke = Stroke {
            width: 1.0,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        let c = Palette::phosphor().series[0];
        let draw = |mask: Option<&Mask>| {
            let mut pm = Pixmap::new(w, h).unwrap();
            pm.stroke_path(
                &path,
                &paint(c, BlendMode::SourceOver),
                &stroke,
                Transform::identity(),
                mask,
            );
            pm
        };
        // tiny-skia's masked pipeline rounds edge coverage a little differently: a few levels at most
        let (a, b) = (draw(None), draw(Some(&full)));
        let worst = a
            .data()
            .iter()
            .zip(b.data())
            .map(|(p, q)| p.abs_diff(*q))
            .max()
            .unwrap();
        assert!(worst <= 4, "worst channel difference {worst}");
    }

    #[test]
    #[ignore = "timing; run with --release -- --ignored --nocapture --test-threads 1"]
    fn time_big_graph_raster() {
        const RUNS: usize = 40;
        let pal = Palette::phosphor();
        let (points, shown) = big_graph_points();
        let spec = big_spec(&points, shown);
        let (w, h, scale) = (1156u32, 765u32, 1.0f32);
        let best = |f: &mut dyn FnMut()| {
            (0..RUNS)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed()
                })
                .min()
                .unwrap()
        };
        let mut out = RgbaImage::default();
        let total = best(&mut || render_graph_into(&mut out, &spec, &pal, w, h, scale));
        let geo = spec.geometry(w, h, scale);
        let line_geo = GraphGeometry {
            plot: spec.line_rect(w, h, scale, false),
            ..geo
        };
        let path_build = best(&mut || {
            let built = build_series_path(&points, AxisRange::PERCENT, &line_geo);
            std::hint::black_box(to_skia_path(&built.cmds));
        });
        let built = build_series_path(&points, AxisRange::PERCENT, &line_geo);
        let path = to_skia_path(&built.cmds).unwrap();
        let mut pm = Pixmap::new(w, h).unwrap();
        let fill = best(&mut || pm.fill(color(pal.graph_bg.with_alpha(GROUND_ALPHA))));
        let grid = best(&mut || draw_grid(&mut pm, &geo, 20.0, &pal, scale));
        let drawn = PlotRect::new(geo.plot.x, geo.plot.y, geo.plot.w + 20.0, geo.plot.h);
        let clip = plot_mask(w, h, drawn, scale);
        let mask = best(&mut || {
            std::hint::black_box(plot_mask(w, h, drawn, scale));
        });
        let g = glow_pass(&spec.series[0], spec.bloom, 1.0).unwrap();
        let cr = device_rect(drawn, scale, w, h);
        let glow = best(&mut || draw_glow(&mut pm, &path, pal.series_glow[0], g, scale, cr));
        let stroke = Stroke {
            width: 1.0,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        let line = best(&mut || {
            pm.stroke_path(
                &path,
                &paint(pal.series[0], BlendMode::SourceOver),
                &stroke,
                Transform::identity(),
                clip.as_ref(),
            )
        });
        let store = best(&mut || {
            let mut img = RgbaImage::default();
            img.store(pm.clone());
        });
        eprintln!(
            "RASTER total {total:?}: path build {path_build:?}, ground fill {fill:?}, grid {grid:?}, \
             clip mask {mask:?}, glow {glow:?}, line stroke {line:?}, store (clone+demultiply) {store:?}"
        );
    }

    const NPP: u64 = 1_000_000;

    /// Terminal page colour the image is composited onto: the theme `shadow`, opaque.
    static PAGE: std::sync::LazyLock<[u8; 4]> = std::sync::LazyLock::new(|| Palette::phosphor().shadow.to_rgba8());

    /// What the user sees: the straight-alpha pixel at (x, y) over [`PAGE`], opaque.
    fn px(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
        seen(img.pixel(x, y).expect("pixel in bounds"))
    }

    fn seen(p: [u8; 4]) -> [u8; 4] {
        let page = *PAGE;
        let a = f32::from(p[3]) / 255.0;
        let c = |i: usize| (f32::from(p[i]) * a + f32::from(page[i]) * (1.0 - a)).round() as u8;
        [c(0), c(1), c(2), 255]
    }

    /// The image ground as seen: `bg` at [`GROUND_ALPHA`] filled the way the painters fill it, over the page.
    fn ground(bg: Rgba) -> [u8; 4] {
        let mut pm = Pixmap::new(1, 1).unwrap();
        pm.fill(color(bg.with_alpha(GROUND_ALPHA)));
        let mut img = RgbaImage::default();
        img.store(pm);
        px(&img, 0, 0)
    }

    /// A raw (straight-alpha) pixel is the ground colour at [`GROUND_ALPHA`], within demultiply rounding.
    fn assert_ground(p: [u8; 4], bg: Rgba) {
        let want = bg.with_alpha(GROUND_ALPHA).to_rgba8();
        assert_eq!(p[3], want[3], "ground alpha: {p:?} vs {want:?}");
        assert!(
            (0..3).all(|i| p[i].abs_diff(want[i]) <= 2),
            "ground colour: {p:?} vs {want:?}"
        );
    }

    fn brightness(p: [u8; 4]) -> u32 {
        u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])
    }

    fn flat_series(v: f64, n: u64, shown: u64) -> VecDeque<HistPoint> {
        (0..n)
            .map(|i| HistPoint::value(shown - (n - 1 - i) * 10 * NPP, v))
            .collect()
    }

    fn bare_spec(shown: u64) -> GraphSpec<'static> {
        let mut spec = GraphSpec::new(shown, NPP);
        spec.show_grid = false;
        spec.show_frame = false;
        spec
    }

    #[test]
    fn buffer_size_and_background() {
        let pal = Palette::phosphor();
        let spec = bare_spec(1000 * NPP);
        let img = render_graph(&spec, &pal, 64, 32, 1.0);
        assert_eq!(img.data.len(), 64 * 32 * 4);
        assert_ground(img.pixel(10, 10).unwrap(), pal.graph_bg);
        // the translucent ground goes to kitty as rgba
        assert!(!img.is_opaque());
        let img = render_graph(&spec, &pal, 64, 32, 2.0);
        assert_eq!(img.data.len(), 64 * 32 * 4);
    }

    #[test]
    fn zero_size_is_empty() {
        let img = render_graph(&GraphSpec::new(1, 1), &Palette::phosphor(), 0, 10, 1.0);
        assert!(img.data.is_empty());
        let img = render_meter(&MeterSpec::default(), &Palette::phosphor(), 10, 0, 1.0);
        assert!(img.data.is_empty());
    }

    #[test]
    fn pixel_is_bounds_checked() {
        let img = RgbaImage {
            width: 2,
            height: 2,
            data: vec![1; 16],
        };
        assert_eq!(img.pixel(1, 1), Some([1, 1, 1, 1]));
        assert_eq!(img.pixel(2, 0), None);
        assert_eq!(img.pixel(0, 2), None);
        assert_eq!(img.pixel(u32::MAX, u32::MAX), None);
        let short = RgbaImage {
            width: 4,
            height: 4,
            data: vec![0; 8],
        };
        assert_eq!(short.pixel(3, 3), None);
    }

    #[test]
    fn opacity_check() {
        let mut img = RgbaImage {
            width: 2,
            height: 1,
            data: vec![9, 9, 9, 255, 9, 9, 9, 255],
        };
        assert!(img.is_opaque());
        img.data[7] = 254;
        assert!(!img.is_opaque());
    }

    #[test]
    fn full_range_series_keeps_headroom() {
        // a 100 % line sits the headroom below the top edge, not on it
        let pal = Palette::phosphor();
        let shown = 1000 * NPP;
        let pts = flat_series(100.0, 20, shown);
        let mut spec = bare_spec(shown);
        spec.bloom = 0.0;
        let mut s = SeriesSpec::new(&pts, AxisRange::PERCENT);
        s.marker = false;
        spec.series.push(s);
        let bgp = ground(pal.graph_bg);
        let bg = brightness(bgp);
        for scale in [1.0f32, 2.0] {
            let (w, h) = ((100.0 * scale) as u32, (40.0 * scale) as u32);
            let img = render_graph(&spec, &pal, w, h, scale);
            let row = |y: u32| (0..w).map(|x| brightness(px(&img, x, y))).max().unwrap();
            let core = (0..h).max_by_key(|&y| row(y)).unwrap();
            let want = spec.headroom_dip(scale, false) * f64::from(scale);
            assert!(
                (f64::from(core) + 0.5 - want).abs() <= 1.0,
                "core row {core}, want {want}"
            );
            assert!(row(core) > bg + 50);
            // at least one background row above the core
            assert!(
                core >= 1 && (0..core.saturating_sub(1)).all(|y| row(y) == bg),
                "scale {scale}"
            );
            assert_eq!(row(0), bg);
            assert_eq!(px(&img, w / 2, h * 3 / 4), bgp);
        }
        // 0 % sits the same headroom above the bottom edge
        let zero = flat_series(0.0, 20, shown);
        let mut s = SeriesSpec::new(&zero, AxisRange::PERCENT);
        s.marker = false;
        spec.series = vec![s];
        let img = render_graph(&spec, &pal, 100, 40, 1.0);
        let row = |y: u32| (0..100).map(|x| brightness(px(&img, x, y))).max().unwrap();
        assert_eq!(row(39), bg);
        assert!(row(37) > bg + 50 || row(36) > bg + 50);
        // opting out maps the range onto the plot edges again
        spec.headroom = false;
        let img = render_graph(&spec, &pal, 100, 40, 1.0);
        assert!((0..100).map(|x| brightness(px(&img, x, 39))).max().unwrap() > bg + 50);
    }

    #[test]
    fn full_range_glow_stays_inside() {
        // at every bloom level a 100 % / 0 % line's glow fades to background by the frame edge
        let pal = Palette::phosphor();
        let shown = 1000 * NPP;
        let top = flat_series(100.0, 20, shown);
        let bottom = flat_series(0.0, 20, shown);
        let bg = brightness(ground(pal.graph_bg));
        for scale in [1.0f32, 2.0, 3.0] {
            // a realistic graph: 8 cells of 16 dip, 200 dip wide
            let (w, h) = ((200.0 * scale) as u32, (128.0 * scale) as u32);
            for level in 1..=11 {
                let mut spec = bare_spec(shown);
                spec.bloom = crate::color::bloom_multiplier(level as f32, false, None);
                for pts in [&top, &bottom] {
                    let mut s = SeriesSpec::new(pts, AxisRange::PERCENT);
                    s.marker = false;
                    spec.series.push(s);
                }
                let what = format!("scale {scale} level {level}");
                let plot = spec.plot_rect(w, h, scale);
                let hr = spec.headroom_dip(scale, false);
                assert!(hr < plot.h / 4.0, "{what}: the quarter-height cap does not bind");
                let img = render_graph(&spec, &pal, w, h, scale);
                let b = |y: u32| brightness(px(&img, w / 2, y));
                // the glow adds at most a trace on the edge rows
                assert!(b(0) <= bg + 9, "{what}: top edge {} vs bg {bg}", b(0));
                assert!(b(h - 1) <= bg + 9, "{what}: bottom edge {} vs bg {bg}", b(h - 1));
                // the line core sits at the headroom and is the brightest row of the top half
                let core = (0..h / 2).max_by_key(|&y| b(y)).unwrap();
                let want = hr * f64::from(scale);
                assert!(
                    (f64::from(core) + 0.5 - want).abs() <= 1.0,
                    "{what}: core {core}, want {want}"
                );
                assert!(b(core) > bg + 50, "{what}");
                // rising from the edge to the core: the glow is not cut off
                // a translucent ground stores the glow in 8-bit premultiplied pixels: one level per channel
                const ROUNDING: u32 = 3;
                assert!(
                    (0..core).all(|y| b(y) <= b(y + 1) + ROUNDING),
                    "{what}: not monotonic {:?}",
                    (0..=core).map(b).collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn headroom_follows_the_glow() {
        let shown = 1000 * NPP;
        let pts = flat_series(50.0, 20, shown);
        let mut spec = bare_spec(shown);
        spec.series.push(SeriesSpec::new(&pts, AxisRange::PERCENT));
        let at = |spec: &mut GraphSpec, level: i32, scale: f32| {
            spec.bloom = crate::color::bloom_multiplier(level as f32, false, None);
            spec.headroom_dip(scale, false)
        };
        for scale in [1.0f32, 2.0] {
            let mut last = 0.0;
            for level in 1..=11 {
                let hr = at(&mut spec, level, scale);
                assert!(hr >= last, "never shrinks as bloom grows");
                last = hr;
            }
            // bloom off: frame, half the stroke and 1 px of background
            let off = at(&mut spec, 1, scale);
            let s = f64::from(scale);
            assert_eq!(off, (s.ceil() + (s / 2.0).ceil() + 1.0) / s);
            assert!(at(&mut spec, 11, scale) > off);
        }
        // no glowing series, or high contrast: the stroke alone
        spec.bloom = 1.0;
        let hc = spec.headroom_dip(1.0, true);
        assert_eq!(hc, 1.0 + 1.0 + 1.0);
        spec.series.clear();
        assert_eq!(spec.headroom_dip(1.0, false), 3.0);
    }

    #[test]
    fn line_rect_insets_values_only() {
        let mut spec = bare_spec(1000 * NPP);
        spec.padding = 2.0;
        let plot = spec.plot_rect(100, 40, 1.0);
        let line = spec.line_rect(100, 40, 1.0, false);
        let hr = spec.headroom_dip(1.0, false);
        assert_eq!((line.x, line.w), (plot.x, plot.w));
        assert_eq!(line.y, plot.y + hr);
        assert_eq!(line.h, plot.h - 2.0 * hr);
        // a tiny plot keeps at least half its height for values
        let line = spec.line_rect(100, 12, 1.0, false);
        assert!(line.h >= spec.plot_rect(100, 12, 1.0).h / 2.0);
    }

    #[test]
    fn graph_is_clipped_to_plot() {
        // shown lags the newest points: they have negative age and map right of the plot
        let pal = Palette::phosphor();
        let shown = 1000 * NPP;
        let pts: VecDeque<_> = (0..40u64)
            .map(|i| HistPoint::value(shown - 200 * NPP + i * 10 * NPP, 50.0))
            .collect();
        let mut spec = bare_spec(shown);
        spec.padding = 10.0;
        spec.bloom = 1.0;
        let mut s = SeriesSpec::new(&pts, AxisRange::PERCENT);
        s.glow_strength = 2.0;
        spec.series.push(s);
        let (w, h) = (120u32, 60u32);
        let img = render_graph(&spec, &pal, w, h, 1.0);
        let bg = ground(pal.graph_bg);
        let plot = spec.plot_rect(w, h, 1.0);
        for y in 0..h {
            for x in 0..w {
                let inside = f64::from(x) >= plot.x
                    && f64::from(x) < plot.x + plot.w
                    && f64::from(y) >= plot.y
                    && f64::from(y) < plot.y + plot.h;
                if !inside {
                    assert_eq!(px(&img, x, y), bg, "lit pixel outside plot at ({x}, {y})");
                }
            }
        }
        // the line itself is drawn inside the plot
        assert!(brightness(px(&img, 60, 30)) > brightness(bg) + 50);
    }

    #[test]
    fn glow_brightens_around_line() {
        let pal = Palette::phosphor();
        let shown = 1000 * NPP;
        let pts = flat_series(50.0, 20, shown);
        let mut spec = bare_spec(shown);
        let mut s = SeriesSpec::new(&pts, AxisRange::PERCENT);
        s.marker = false;
        spec.series.push(s);
        spec.bloom = 0.0;
        let plain = render_graph(&spec, &pal, 100, 40, 1.0);
        spec.bloom = 1.0;
        let glow = render_graph(&spec, &pal, 100, 40, 1.0);
        assert!(brightness(px(&glow, 50, 22)) > brightness(px(&plain, 50, 22)));
        // high contrast turns glow off
        let mut hc = pal.clone();
        hc.high_contrast = true;
        let a = render_graph(&spec, &hc, 100, 40, 1.0);
        assert_eq!(px(&a, 50, 26), ground(hc.graph_bg));
    }

    #[test]
    fn an_area_series_is_filled_below_its_line_only() {
        let pal = Palette::phosphor();
        let shown = 1000 * NPP;
        let pts = flat_series(50.0, 20, shown);
        let draw = |area: Option<f32>| {
            let mut spec = bare_spec(shown);
            spec.bloom = 0.0;
            let mut s = SeriesSpec::new(&pts, AxisRange::PERCENT);
            s.marker = false;
            s.area = area;
            spec.series.push(s);
            render_graph(&spec, &pal, 100, 40, 1.0)
        };
        let (plain, filled) = (draw(None), draw(Some(0.5)));
        // the line at y = 20: below it the fill, above it the ground as without one
        for y in [26, 32, 37] {
            assert!(
                brightness(px(&filled, 50, y)) > brightness(px(&plain, 50, y)) + 20,
                "y {y}"
            );
        }
        for y in [3, 10, 15] {
            assert_eq!(px(&filled, 50, y), px(&plain, 50, y), "y {y}");
        }
    }

    #[test]
    fn downward_bloom_glows_below_more_than_above() {
        let pal = Palette::phosphor();
        let shown = 1000 * NPP;
        let pts = flat_series(50.0, 20, shown);
        let mut spec = bare_spec(shown);
        spec.bloom = 1.0;
        let mut s = SeriesSpec::new(&pts, AxisRange::PERCENT);
        s.marker = false;
        s.downward_bloom = Some(DownwardBloom {
            dy: 4.0,
            strength: 1.0,
            blur: 2.0,
        });
        spec.series.push(s);
        let img = render_graph(&spec, &pal, 100, 40, 1.0);
        // line at y = 20; glow centred at y = 24
        assert!(brightness(px(&img, 50, 24)) > brightness(px(&img, 50, 16)));
    }

    #[test]
    fn box_sizes_follow_gaussian_formula() {
        // σ = 2: ideal sqrt(17) ≈ 4.12 -> wl = 3, wu = 5, m = round((48−27−36−9)/(−16)) = 2
        assert_eq!(gaussian_box_sizes(2.0), [3, 3, 5]);
        // σ = 1: ideal sqrt(5) ≈ 2.24 -> wl = 1, m = round((12−3−12−9)/(−8)) = 2
        assert_eq!(gaussian_box_sizes(1.0), [1, 1, 3]);
        assert_eq!(gaussian_box_sizes(0.0), [1, 1, 1]);
        assert_eq!(gaussian_box_sizes(f32::NAN), [1, 1, 1]);
        // the three passes reproduce σ² = Σ (w² − 1) / 12 closely
        for sigma in [1.5f32, 3.0, 6.4, 12.0] {
            let var: f32 = gaussian_box_sizes(sigma)
                .iter()
                .map(|&w| ((w * w - 1) as f32) / 12.0)
                .sum();
            assert!((var.sqrt() - sigma).abs() < 0.6, "σ {sigma} -> {}", var.sqrt());
        }
    }

    #[test]
    fn marker_is_drawn_at_line_end() {
        let pal = Palette::phosphor();
        let shown = 1000 * NPP;
        let pts = flat_series(50.0, 20, shown);
        let mut spec = bare_spec(shown);
        spec.bloom = 0.0;
        spec.series.push(SeriesSpec::new(&pts, AxisRange::PERCENT));
        let img = render_graph(&spec, &pal, 100, 40, 1.0);
        // inside the arrowhead, left of the right edge, below the line
        let p = px(&img, 98, 22);
        assert!(brightness(p) > brightness(pal.series[0].to_rgba8()));
    }

    #[test]
    fn compressed_grid_lines_span_two_columns() {
        // two soft columns keep a vertical grid line steady when the warp resamples it at
        // fractional positions
        let pal = Palette::phosphor();
        let bg = brightness(ground(pal.graph_bg));
        for (m, min_run) in [(4, 1), (15, 2), (40, 2)] {
            let mut spec = GraphSpec::new(1000 * 36 * NPP + 7 * NPP, NPP);
            spec.show_frame = false;
            spec.multiplier = m;
            let img = render_graph(&spec, &pal, 300, 40, 1.0);
            let lit: Vec<bool> = (0..300).map(|x| brightness(px(&img, x, 9)) > bg).collect();
            let mut runs = Vec::new();
            let mut n = 0;
            for &l in lit.iter().chain([false].iter()) {
                if l {
                    n += 1;
                } else if n > 0 {
                    runs.push(n);
                    n = 0;
                }
            }
            assert!(runs.len() >= 3, "m={m}: {runs:?}");
            assert!(runs.iter().all(|&r| r >= min_run), "m={m}: {runs:?}");
            if m == 4 {
                assert!(runs.iter().all(|&r| r == 1), "uncompressed lines stay crisp: {runs:?}");
            }
        }
    }

    #[test]
    fn grid_draws_horizontal_lines_every_18_px() {
        let pal = Palette::phosphor();
        let mut spec = GraphSpec::new(1000 * NPP, NPP);
        spec.show_frame = false;
        let img = render_graph(&spec, &pal, 100, 40, 1.0);
        let bg = brightness(ground(pal.graph_bg));
        assert!(brightness(px(&img, 5, 18)) > bg);
        assert!(brightness(px(&img, 5, 36)) > bg);
        assert_eq!(brightness(px(&img, 5, 9)), bg);
    }

    #[test]
    fn overscan_draws_newer_points_right_of_the_plot() {
        // points up to 30 px newer than shown; 40 px overscan on a 100 px plot
        let pal = Palette::phosphor();
        let shown = 1000 * NPP;
        let pts: VecDeque<_> = (0..14u64)
            .map(|i| HistPoint::value(shown - 100 * NPP + i * 10 * NPP, 50.0))
            .collect();
        let mut spec = bare_spec(shown);
        spec.overscan = 40.0;
        spec.bloom = 0.0;
        spec.series.push(SeriesSpec::new(&pts, AxisRange::PERCENT));
        let plot = spec.plot_rect(140, 40, 1.0);
        assert_eq!((plot.x, plot.w), (0.0, 100.0));
        let img = render_graph(&spec, &pal, 140, 40, 1.0);
        assert_eq!(img.width, 140);
        let bg = brightness(ground(pal.graph_bg));
        let lit = |x: u32| (0..40).any(|y| brightness(px(&img, x, y)) > bg + 50);
        assert!(lit(50) && lit(110) && lit(128), "line continues into the overscan");
        assert!(!lit(138), "nothing past the newest point");
    }

    #[test]
    fn overscan_keeps_shown_at_the_window_edge() {
        // padding would push `shown` left of a source window as wide as the plot; only vertical
        // padding applies to a scrolled image
        let mut spec = bare_spec(1000 * NPP);
        spec.padding = 6.0;
        spec.overscan = 20.0;
        for scale in [1.0f32, 2.0] {
            let w = (100.0 * scale) as u32;
            let over = (20.0 * scale) as u32;
            let plot = spec.plot_rect(w + over, 80, scale);
            assert_eq!(plot.x, 0.0);
            assert!(((plot.x + plot.w) * f64::from(scale) - f64::from(w)).abs() < 1e-9);
            assert_eq!(plot.y, 6.0);
            assert!((plot.h - (80.0 / f64::from(scale) - 12.0)).abs() < 1e-9);
        }
        spec.overscan = 0.0;
        let plot = spec.plot_rect(100, 80, 1.0);
        assert_eq!((plot.x, plot.w), (6.0, 88.0));
    }

    #[test]
    fn graph_multiplier_is_clamped() {
        let spec = GraphSpec {
            multiplier: 1000,
            ..GraphSpec::new(1, 1)
        };
        assert_eq!(spec.geometry(10, 10, 1.0).multiplier, 63);
        let spec = GraphSpec {
            multiplier: 0,
            ..GraphSpec::new(1, 1)
        };
        assert_eq!(spec.geometry(10, 10, 1.0).multiplier, 4);
    }

    #[test]
    fn render_into_reuses_buffer() {
        let pal = Palette::phosphor();
        let spec = bare_spec(1000 * NPP);
        let mut img = RgbaImage::default();
        render_graph_into(&mut img, &spec, &pal, 32, 16, 1.0);
        assert_eq!(img.data.len(), 32 * 16 * 4);
        let ptr = img.data.as_ptr();
        render_graph_into(&mut img, &spec, &pal, 32, 16, 1.0);
        assert_eq!(img.data.as_ptr(), ptr);
        assert_eq!(img, render_graph(&spec, &pal, 32, 16, 1.0));
        let mspec = MeterSpec {
            value_pct: Some(40.0),
            ..MeterSpec::default()
        };
        render_meter_into(&mut img, &mspec, &pal, 32, 16, 1.0);
        assert_eq!(img, render_meter(&mspec, &pal, 32, 16, 1.0));
        render_meter_into(&mut img, &mspec, &pal, 0, 16, 1.0);
        assert!(img.data.is_empty() && img.width == 0);
    }

    #[test]
    fn lit_segments_brighter_than_ghosts() {
        let pal = Palette::phosphor();
        let spec = MeterSpec {
            value_pct: Some(50.0),
            bloom: 0.0,
            ..MeterSpec::default()
        };
        let img = render_meter(&spec, &pal, 64, 12, 1.0);
        assert_eq!(img.data.len(), 64 * 12 * 4);
        // 16 segments, pitch 4: segment 1 lit, segment 14 ghost
        let lit = px(&img, 6, 6);
        let ghost = px(&img, 58, 6);
        assert!(brightness(lit) > brightness(ghost) + 100, "{lit:?} {ghost:?}");
        assert_ne!(ghost, ground(pal.meter_bg));
    }

    #[test]
    fn vfd_core_uses_brightness_capped_lit() {
        // a pure yellow tint caps at 0.85 value; the core must not be full yellow
        let mut pal = Palette::phosphor();
        pal.meter_lit_start = Rgba::rgb(1.0, 1.0, 0.0);
        pal.meter_lit_end = Rgba::rgb(1.0, 1.0, 0.0);
        let spec = MeterSpec {
            value_pct: Some(100.0),
            bloom: 0.0,
            flat: true,
            ..MeterSpec::default()
        };
        let img = render_meter(&spec, &pal, 64, 12, 1.0);
        let p = px(&img, 6, 6);
        assert!(p[0].abs_diff((0.85f32 * 255.0).round() as u8) <= 1, "{p:?}");
        assert!(p[2] <= 1, "{p:?}");
    }

    fn near(a: &[u8], b: &[u8]) -> bool {
        a.iter().zip(b).all(|(x, y)| x.abs_diff(*y) <= 1)
    }

    #[test]
    fn ghost_follows_appearance_and_override() {
        let spec = MeterSpec {
            value_pct: Some(0.0),
            bloom: 0.0,
            flat: true,
            ..MeterSpec::default()
        };
        // dark: 19 % of the lit colour
        let pal = Palette::phosphor();
        let dark = px(&render_meter(&spec, &pal, 64, 12, 1.0), 6, 6);
        let expect = pal.vfd_colors(pal.meter_lit(1, 16)).ghost.to_rgba8();
        assert!(near(&dark, &expect), "{dark:?} {expect:?}");
        // light appearance: grey 150
        let mut light = Palette::phosphor();
        light.base = Rgba::rgb(0.9, 0.9, 0.9);
        let p = px(&render_meter(&spec, &light, 64, 12, 1.0), 6, 6);
        assert!(near(&p[..3], &[150, 150, 150]), "{p:?}");
        // explicit override
        let mut o = Palette::phosphor();
        o.meter_ghost = Rgba::rgb8(10, 200, 30);
        o.meter_ghost_override = true;
        let p = px(&render_meter(&spec, &o, 64, 12, 1.0), 6, 6);
        assert!(near(&p[..3], &[10, 200, 30]), "{p:?}");
    }

    #[test]
    fn meter_halo_adds_light() {
        let pal = Palette::phosphor();
        let mut spec = MeterSpec {
            value_pct: Some(50.0),
            bloom: 0.0,
            ..MeterSpec::default()
        };
        let plain = render_meter(&spec, &pal, 64, 12, 1.0);
        spec.bloom = 1.0;
        let halo = render_meter(&spec, &pal, 64, 12, 1.0);
        assert!(brightness(px(&halo, 36, 6)) > brightness(px(&plain, 36, 6)));
    }

    #[test]
    fn positional_meter_ends_red() {
        let pal = Palette::phosphor();
        let spec = MeterSpec {
            value_pct: Some(100.0),
            positional: true,
            flat: true,
            ..MeterSpec::default()
        };
        let img = render_meter(&spec, &pal, 64, 12, 1.0);
        let p = px(&img, 62, 6);
        assert!(p[0] > 150 && p[1] < 100, "{p:?}");
        let p = px(&img, 2, 6);
        assert!(p[1] > p[0], "{p:?}");
    }

    #[test]
    fn translucent_ground_keeps_lines_and_glow_valid() {
        // glow is added with Plus over a half-alpha ground: it must not punch holes in the ground,
        // and the line must stay bright and near opaque
        let pal = Palette::phosphor();
        let shown = 1000 * NPP;
        let pts = flat_series(50.0, 20, shown);
        let mut spec = bare_spec(shown);
        spec.bloom = 1.0;
        spec.show_grid = true;
        let mut s = SeriesSpec::new(&pts, AxisRange::PERCENT);
        s.glow_strength = 2.0;
        s.marker = false;
        spec.series.push(s);
        let img = render_graph(&spec, &pal, 100, 40, 1.0);
        let ground_a = pal.graph_bg.with_alpha(GROUND_ALPHA).to_rgba8()[3];
        for p in img.data.as_chunks::<4>().0 {
            assert!(p[3] >= ground_a, "nothing is more transparent than the ground: {p:?}");
        }
        // the line core is close to opaque and bright over the page
        let core = (0..40).max_by_key(|&y| brightness(px(&img, 50, y))).unwrap();
        let p = img.pixel(50, core).unwrap();
        assert!(p[3] >= 230, "line core alpha {p:?}");
        assert!(brightness(px(&img, 50, core)) > brightness(ground(pal.graph_bg)) + 200);
        // away from the line the ground keeps its alpha
        assert_ground(img.pixel(50, 2).unwrap(), pal.graph_bg);
    }

    #[test]
    fn meter_ground_is_translucent() {
        let pal = Palette::phosphor();
        let spec = MeterSpec {
            value_pct: Some(0.0),
            bloom: 0.0,
            ..MeterSpec::default()
        };
        let img = render_meter(&spec, &pal, 64, 12, 1.0);
        assert_ground(img.pixel(0, 0).unwrap(), pal.meter_bg);
        assert!(!img.is_opaque());
    }

    #[test]
    fn skin_meter_painter() {
        let pal = Palette::phosphor();
        let spec = MeterSpec {
            value_pct: Some(50.0),
            positional: true,
            ground: true,
            ..MeterSpec::default()
        };
        let img = render_skin_meter(&spec, &pal, 0.3, 68, 12, 1.0);
        assert_eq!(img.data.len(), 68 * 12 * 4);
        // ground inset 2 -> 64 px long, 16 segments of 4 px from x = 2
        let lit = px(&img, 4, 6);
        let unlit = px(&img, 60, 6);
        assert!(brightness(lit) > brightness(unlit) + 100, "{lit:?} {unlit:?}");
        // first skin positional segment is green-dominant
        assert!(lit[1] > lit[0], "{lit:?}");
        // ground plate in the corner margin
        assert_ne!(px(&img, 1, 6), ground(pal.meter_bg));
    }

    #[test]
    fn scanlines_dim_alternate_rows() {
        let mut img = RgbaImage {
            width: 2,
            height: 2,
            data: vec![200; 16],
        };
        apply_scanlines(&mut img, 0.5, 0);
        assert_eq!(img.pixel(0, 0).unwrap(), [100, 100, 100, 200]);
        assert_eq!(img.pixel(0, 1).unwrap(), [200, 200, 200, 200]);
        let mut img = RgbaImage {
            width: 1,
            height: 2,
            data: vec![200; 8],
        };
        apply_scanlines(&mut img, 0.5, u32::MAX);
        assert_eq!(img.pixel(0, 0).unwrap(), [200, 200, 200, 200]);
        assert_eq!(img.pixel(0, 1).unwrap(), [100, 100, 100, 200]);
    }
}
