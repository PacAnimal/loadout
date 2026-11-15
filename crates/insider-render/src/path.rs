//! Plot model, axis ranges and path construction.

use crate::meter::Rect;
use crate::timex::TimeMap;

/// One history point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphPoint {
    pub timestamp_ns: u64,
    pub value: f64,
    pub has_value: bool,
    /// Ends the current line run.
    pub brk: bool,
}

impl GraphPoint {
    pub fn new(timestamp_ns: u64, value: f64) -> Self {
        Self {
            timestamp_ns,
            value,
            has_value: true,
            brk: false,
        }
    }

    pub fn missing(timestamp_ns: u64) -> Self {
        Self {
            timestamp_ns,
            value: 0.0,
            has_value: false,
            brk: false,
        }
    }

    pub fn gap(timestamp_ns: u64) -> Self {
        Self {
            timestamp_ns,
            value: 0.0,
            has_value: false,
            brk: true,
        }
    }

    fn is_drawable(&self) -> bool {
        self.has_value && !self.brk && self.value.is_finite()
    }
}

/// Plot rectangle in device-independent px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl PlotRect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }

    pub fn is_finite(&self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.w.is_finite() && self.h.is_finite()
    }
}

/// Plot rects are f64 for path maths; [`Rect`] is the f32 drawing rect shared with meters.
impl From<Rect> for PlotRect {
    fn from(r: Rect) -> Self {
        PlotRect::new(f64::from(r.x), f64::from(r.y), f64::from(r.w), f64::from(r.h))
    }
}

impl From<PlotRect> for Rect {
    fn from(r: PlotRect) -> Self {
        Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32)
    }
}

/// Y axis range of a series.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AxisRange {
    pub min: f64,
    pub max: f64,
}

impl AxisRange {
    pub const PERCENT: AxisRange = AxisRange { min: 0.0, max: 100.0 };
    pub const TEMPERATURE_C: AxisRange = AxisRange { min: 0.0, max: 110.0 };

    pub fn new(min: f64, max: f64) -> Self {
        Self { min, max }
    }

    /// False for ranges that draw nothing.
    pub fn is_drawable(&self) -> bool {
        self.min.is_finite()
            && self.max.is_finite()
            && (self.max - self.min).is_finite()
            && self.max > self.min
            && self.max > 0.0
    }

    /// `y = plot.y + h − h·clamp((v − min)/(max − min), 0, 1)`; a non-finite ratio maps to the bottom.
    pub fn y_for(&self, v: f64, plot: &PlotRect) -> f64 {
        let f = (v - self.min) / (self.max - self.min);
        let f = if f.is_nan() { 0.0 } else { f.clamp(0.0, 1.0) };
        plot.y + plot.h - plot.h * f
    }
}

/// Throughput axis `0 .. max(1.0, 1.15 × max(peaks))`.
pub fn throughput_range(peak_a: f64, peak_b: f64) -> AxisRange {
    let peak = [peak_a, peak_b]
        .into_iter()
        .filter(|p| p.is_finite())
        .fold(0.0, f64::max);
    AxisRange::new(0.0, (1.15 * peak).max(1.0))
}

/// Memory dynamic window in percent. `values` are the present used-% values in the visible window.
pub fn memory_range(values: impl IntoIterator<Item = f64>, total_bytes: Option<f64>, fixed: bool) -> AxisRange {
    let full = AxisRange::PERCENT;
    let Some(total) = total_bytes.filter(|t| t.is_finite() && *t > 0.0) else {
        return full;
    };
    if fixed {
        return full;
    }
    let min_span = (256.0 * 1024.0 * 1024.0 / total * 100.0).min(10.0);
    if min_span < 0.02 {
        return full;
    }
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for v in values.into_iter().filter(|v| v.is_finite()) {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    if lo > hi {
        return full;
    }
    let pad = (0.18 * (hi - lo)).max(0.25 * min_span);
    lo -= pad;
    hi += pad;
    if hi - lo < min_span {
        let mid = 0.5 * (lo + hi);
        lo = mid - 0.5 * min_span;
        hi = mid + 0.5 * min_span;
    }
    if lo < 0.0 {
        hi += -lo;
        lo = 0.0;
        if hi > 100.0 {
            return full;
        }
    } else if hi > 100.0 {
        lo -= hi - 100.0;
        hi = 100.0;
        if lo <= 0.0 {
            return full;
        }
    }
    AxisRange::new(lo, hi)
}

/// [`memory_range`] over the points inside the graph's visible window `[shown − m·S/4, shown]`.
/// `points` are used-% history points.
pub fn memory_range_for(
    points: &[GraphPoint],
    geo: &GraphGeometry,
    total_bytes: Option<f64>,
    fixed: bool,
) -> AxisRange {
    let oldest = geo.shown_ns as f64 - geo.visible_span_ns();
    let values = points
        .iter()
        .filter(|p| p.is_drawable() && p.timestamp_ns <= geo.shown_ns && p.timestamp_ns as f64 >= oldest)
        .map(|p| p.value);
    memory_range(values, total_bytes, fixed)
}

/// Network scale in B/s: `max(65 536, previous, current, peak)`.
pub fn network_scale(previous: f64, current: f64, peak: f64) -> f64 {
    [previous, current, peak]
        .into_iter()
        .filter(|v| v.is_finite())
        .fold(65_536.0, f64::max)
}

/// Framework-neutral path command.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathCmd {
    MoveTo(f64, f64),
    LineTo(f64, f64),
    CubicTo {
        c1: (f64, f64),
        c2: (f64, f64),
        to: (f64, f64),
    },
}

/// Inputs shared by every series of one graph.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphGeometry {
    pub plot: PlotRect,
    /// Time at the right edge (graph clock `shown`).
    pub shown_ns: u64,
    pub ns_per_pixel: u64,
    /// History multiplier `m` (4 = uncompressed).
    pub multiplier: u32,
    /// `smoothGraphCurves`.
    pub smooth: bool,
}

impl GraphGeometry {
    pub fn live_span_ns(&self) -> f64 {
        crate::timex::live_span_ns(self.plot.w, self.ns_per_pixel)
    }

    pub fn visible_span_ns(&self) -> f64 {
        crate::timex::visible_span_ns(self.plot.w, self.ns_per_pixel, self.multiplier)
    }

    pub fn time_map(&self) -> TimeMap {
        TimeMap::new(self.multiplier)
    }

    fn is_drawable(&self) -> bool {
        self.shown_ns != 0 && self.ns_per_pixel != 0 && self.plot.is_finite() && self.plot.w > 0.0 && self.plot.h > 0.0
    }
}

/// Result of building one series path.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SeriesPath {
    pub cmds: Vec<PathCmd>,
    /// Newest drawn point, for the end-of-line marker.
    pub last_point: Option<(f64, f64)>,
    /// Number of mapped points (after decimation).
    pub point_count: usize,
}

/// Builds one series path. Empty when nothing is drawn.
pub fn build_series_path(points: &[GraphPoint], range: AxisRange, geo: &GraphGeometry) -> SeriesPath {
    if !geo.is_drawable() || !range.is_drawable() || points.len() < 2 {
        return SeriesPath::default();
    }
    let map = geo.time_map();
    let live = geo.live_span_ns();
    let span = geo.visible_span_ns();
    let start = crate::timex::first_visible_index(|i| points[i].timestamp_ns, points.len(), geo.shown_ns, span);
    let mut out = SeriesPath::default();
    let mut run: Vec<(f64, f64)> = Vec::new();
    for p in &points[start..] {
        if !p.is_drawable() {
            flush_run(&mut run, geo.smooth, &mut out);
            continue;
        }
        let x = map.x_for(p.timestamp_ns, geo.shown_ns, live, geo.plot.x, geo.plot.w);
        let y = range.y_for(p.value, &geo.plot);
        run.push((x, y));
    }
    flush_run(&mut run, geo.smooth, &mut out);
    out
}

fn flush_run(run: &mut Vec<(f64, f64)>, smooth: bool, out: &mut SeriesPath) {
    if run.is_empty() {
        return;
    }
    let pts = decimate(run);
    run.clear();
    out.point_count += pts.len();
    out.last_point = pts.last().copied();
    out.cmds.extend(run_to_cmds(&pts, smooth));
}

/// Per-pixel-column decimation to first, min y, max y, last in original order, duplicates removed.
pub fn decimate(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut out = Vec::with_capacity(points.len());
    let mut i = 0;
    while i < points.len() {
        let col = points[i].0.floor();
        let mut j = i + 1;
        while j < points.len() && points[j].0.floor() == col {
            j += 1;
        }
        let group = &points[i..j];
        if group.len() <= 4 {
            out.extend_from_slice(group);
        } else {
            let last = group.len() - 1;
            let mut lo = 0;
            let mut hi = 0;
            for (k, p) in group.iter().enumerate() {
                if p.1 < group[lo].1 {
                    lo = k;
                }
                if p.1 > group[hi].1 {
                    hi = k;
                }
            }
            let mut keep = [0, lo, hi, last];
            keep.sort_unstable();
            let mut prev = usize::MAX;
            for k in keep {
                if k != prev {
                    out.push(group[k]);
                    prev = k;
                }
            }
        }
        i = j;
    }
    out
}

/// One run → subpath; straight lines or monotone cubic Béziers.
pub fn run_to_cmds(pts: &[(f64, f64)], smooth: bool) -> Vec<PathCmd> {
    let mut cmds = Vec::with_capacity(pts.len());
    let Some(&(x0, y0)) = pts.first() else {
        return cmds;
    };
    cmds.push(PathCmd::MoveTo(x0, y0));
    let slope = |a: (f64, f64), b: (f64, f64)| {
        let dx = b.0 - a.0;
        if dx.abs() <= 1e-12 { 0.0 } else { (b.1 - a.1) / dx }
    };
    for i in 1..pts.len() {
        let p1 = pts[i - 1];
        let p2 = pts[i];
        let dx = p2.0 - p1.0;
        if !smooth || dx <= 0.001 || !(p1.1.is_finite() && p2.1.is_finite() && dx.is_finite()) {
            cmds.push(PathCmd::LineTo(p2.0, p2.1));
            continue;
        }
        let d = slope(p1, p2);
        let (mut m1, mut m2) = (d, d);
        if i >= 2 {
            let dm = slope(pts[i - 2], p1);
            m1 = harmonic(dm, d);
        }
        if i + 1 < pts.len() {
            let dp = slope(p2, pts[i + 1]);
            m2 = harmonic(d, dp);
        }
        if d.abs() <= 1e-4 {
            m1 = 0.0;
            m2 = 0.0;
        } else {
            m1 = clamp_tangent(m1, d);
            m2 = clamp_tangent(m2, d);
        }
        let (ylo, yhi) = (p1.1.min(p2.1), p1.1.max(p2.1));
        let clamp_y = |y: f64| if y.is_finite() { y.clamp(ylo, yhi) } else { p1.1 };
        let c1 = (p1.0 + dx / 3.0, clamp_y(p1.1 + m1 * dx / 3.0));
        let c2 = (p2.0 - dx / 3.0, clamp_y(p2.1 - m2 * dx / 3.0));
        cmds.push(PathCmd::CubicTo { c1, c2, to: p2 });
    }
    cmds
}

fn harmonic(a: f64, b: f64) -> f64 {
    if a * b <= 0.0 { 0.0 } else { 2.0 * a * b / (a + b) }
}

fn clamp_tangent(m: f64, d: f64) -> f64 {
    let lim = 3.0 * d.abs();
    if !lim.is_finite() || !m.is_finite() {
        return 0.0;
    }
    let m = m.clamp(-lim, lim);
    if m * d < 0.0 { 0.0 } else { m }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NPP: u64 = 1_000_000;

    fn geo(smooth: bool) -> GraphGeometry {
        GraphGeometry {
            plot: PlotRect::new(0.0, 0.0, 100.0, 50.0),
            shown_ns: 100 * NPP,
            ns_per_pixel: NPP,
            multiplier: 4,
            smooth,
        }
    }

    fn pts(vals: &[f64]) -> Vec<GraphPoint> {
        // one point per 10 px ending at the right edge
        let n = vals.len() as u64;
        vals.iter()
            .enumerate()
            .map(|(i, &v)| GraphPoint::new((100 - (n - 1 - i as u64) * 10) * NPP, v))
            .collect()
    }

    fn moves(cmds: &[PathCmd]) -> usize {
        cmds.iter().filter(|c| matches!(c, PathCmd::MoveTo(..))).count()
    }

    #[test]
    fn y_mapping_clamps() {
        let p = PlotRect::new(0.0, 10.0, 100.0, 50.0);
        let r = AxisRange::PERCENT;
        assert_eq!(r.y_for(0.0, &p), 60.0);
        assert_eq!(r.y_for(100.0, &p), 10.0);
        assert_eq!(r.y_for(150.0, &p), 10.0);
        assert_eq!(r.y_for(-5.0, &p), 60.0);
    }

    #[test]
    fn nothing_drawn_conditions() {
        let p = pts(&[10.0, 20.0, 30.0]);
        let r = AxisRange::PERCENT;
        assert!(!build_series_path(&p, r, &geo(true)).cmds.is_empty());
        let mut g = geo(true);
        g.shown_ns = 0;
        assert!(build_series_path(&p, r, &g).cmds.is_empty());
        let mut g = geo(true);
        g.ns_per_pixel = 0;
        assert!(build_series_path(&p, r, &g).cmds.is_empty());
        let mut g = geo(true);
        g.plot.w = 0.0;
        assert!(build_series_path(&p, r, &g).cmds.is_empty());
        let mut g = geo(true);
        g.plot.h = -1.0;
        assert!(build_series_path(&p, r, &g).cmds.is_empty());
        assert!(build_series_path(&p[..1], r, &geo(true)).cmds.is_empty());
        assert!(
            build_series_path(&p, AxisRange::new(5.0, 5.0), &geo(true))
                .cmds
                .is_empty()
        );
        assert!(
            build_series_path(&p, AxisRange::new(-10.0, 0.0), &geo(true))
                .cmds
                .is_empty()
        );
        assert!(
            build_series_path(&p, AxisRange::new(0.0, f64::NAN), &geo(true))
                .cmds
                .is_empty()
        );
    }

    #[test]
    fn run_split_on_breaks_and_missing() {
        let mut p = pts(&[10.0, 20.0, 30.0, 40.0, 50.0, 50.0]);
        p[2].brk = true;
        p[4].has_value = false;
        let s = build_series_path(&p, AxisRange::PERCENT, &geo(false));
        assert_eq!(moves(&s.cmds), 3);
        assert_eq!(s.point_count, 4);
        assert_eq!(s.last_point, Some((100.0, 25.0)));
    }

    #[test]
    fn straight_lines_when_smoothing_off() {
        let s = build_series_path(&pts(&[10.0, 90.0, 20.0]), AxisRange::PERCENT, &geo(false));
        assert!(s.cmds[1..].iter().all(|c| matches!(c, PathCmd::LineTo(..))));
        let s = build_series_path(&pts(&[10.0, 90.0, 20.0]), AxisRange::PERCENT, &geo(true));
        assert!(s.cmds[1..].iter().all(|c| matches!(c, PathCmd::CubicTo { .. })));
    }

    #[test]
    fn decimation_keeps_spikes() {
        let col: Vec<(f64, f64)> = vec![
            (5.0, 20.0),
            (5.1, 21.0),
            (5.2, 2.0),
            (5.3, 22.0),
            (5.4, 45.0),
            (5.5, 23.0),
            (5.9, 24.0),
        ];
        let d = decimate(&col);
        assert_eq!(d, vec![(5.0, 20.0), (5.2, 2.0), (5.4, 45.0), (5.9, 24.0)]);
        // small groups and distinct columns are untouched
        let few = vec![(1.0, 1.0), (1.5, 2.0), (2.0, 3.0)];
        assert_eq!(decimate(&few), few);
    }

    #[test]
    fn decimation_removes_duplicate_indices() {
        let col: Vec<(f64, f64)> = vec![(5.0, 1.0), (5.1, 5.0), (5.2, 6.0), (5.3, 7.0), (5.4, 9.0)];
        assert_eq!(decimate(&col), vec![(5.0, 1.0), (5.4, 9.0)]);
    }

    #[test]
    fn controls_never_overshoot() {
        let p = [
            (0.0, 10.0),
            (10.0, 40.0),
            (20.0, 5.0),
            (30.0, 45.0),
            (40.0, 44.0),
            (50.0, 0.0),
        ];
        let cmds = run_to_cmds(&p, true);
        for (i, c) in cmds.iter().enumerate().skip(1) {
            let PathCmd::CubicTo { c1, c2, to } = *c else { panic!() };
            let from = p[i - 1];
            let (lo, hi) = (from.1.min(to.1), from.1.max(to.1));
            assert!(c1.1 >= lo && c1.1 <= hi);
            assert!(c2.1 >= lo && c2.1 <= hi);
            assert!((c1.0 - (from.0 + 10.0 / 3.0)).abs() < 1e-9);
        }
    }

    #[test]
    fn tangents_zero_at_extrema_and_monotone() {
        // local max at index 1: tangents there are 0
        let p = [(0.0, 10.0), (10.0, 0.0), (20.0, 10.0)];
        let cmds = run_to_cmds(&p, true);
        let PathCmd::CubicTo { c2, .. } = cmds[1] else { panic!() };
        assert_eq!(c2.1, 0.0);
        let PathCmd::CubicTo { c1, .. } = cmds[2] else { panic!() };
        assert_eq!(c1.1, 0.0);
        // monotone data: controls move in the direction of the segment
        let p = [(0.0, 0.0), (10.0, 5.0), (20.0, 30.0), (30.0, 31.0)];
        let cmds = run_to_cmds(&p, true);
        for c in &cmds[1..] {
            let PathCmd::CubicTo { c1, c2, to } = *c else { panic!() };
            assert!(c1.1 <= c2.1 + 1e-9 && c2.1 <= to.1 + 1e-9);
        }
        // first segment start tangent = d
        let PathCmd::CubicTo { c1, .. } = cmds[1] else { panic!() };
        assert!((c1.1 - 5.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn flat_segment_has_zero_tangents() {
        let p = [(0.0, 0.0), (10.0, 5.0), (20.0, 5.0), (30.0, 0.0)];
        let PathCmd::CubicTo { c1, c2, .. } = run_to_cmds(&p, true)[2] else {
            panic!()
        };
        assert_eq!((c1.1, c2.1), (5.0, 5.0));
    }

    #[test]
    fn tiny_dx_is_straight() {
        let p = [(0.0, 0.0), (0.0005, 5.0)];
        assert!(matches!(run_to_cmds(&p, true)[1], PathCmd::LineTo(..)));
    }

    #[test]
    fn throughput_and_network() {
        assert_eq!(throughput_range(0.0, 0.0).max, 1.0);
        assert!((throughput_range(100.0, 200.0).max - 230.0).abs() < 1e-9);
        assert_eq!(network_scale(0.0, 10.0, 20.0), 65_536.0);
        assert_eq!(network_scale(70_000.0, 10.0, 20.0), 70_000.0);
        assert_eq!(network_scale(0.0, 1e6, 20.0), 1e6);
    }

    #[test]
    fn memory_window() {
        let gib = 1024.0f64.powi(3);
        // 16 GiB: minSpan = min(10, 1.5625) = 1.5625
        let r = memory_range([50.0, 52.0], Some(16.0 * gib), false);
        let pad = (0.18f64 * 2.0).max(0.25 * 1.5625);
        assert!((r.min - (50.0 - pad)).abs() < 1e-9 && (r.max - (52.0 + pad)).abs() < 1e-9);
        // narrow data recentres to minSpan
        let r = memory_range([50.0], Some(16.0 * gib), false);
        assert!((r.max - r.min - 1.5625).abs() < 1e-9);
        assert!(((r.min + r.max) / 2.0 - 50.0).abs() < 1e-9);
        // near zero shifts up
        let r = memory_range([0.1], Some(16.0 * gib), false);
        assert_eq!(r.min, 0.0);
        // near 100 shifts down
        let r = memory_range([99.9], Some(16.0 * gib), false);
        assert_eq!(r.max, 100.0);
        assert_eq!(memory_range([], Some(16.0 * gib), false), AxisRange::PERCENT);
        assert_eq!(memory_range([50.0], None, false), AxisRange::PERCENT);
        assert_eq!(memory_range([50.0], Some(16.0 * gib), true), AxisRange::PERCENT);
        // very large ram: minSpan < 0.02 %
        assert_eq!(memory_range([50.0], Some(2048.0 * gib), false), AxisRange::PERCENT);
    }

    #[test]
    fn pathological_inputs_return_empty_not_panic() {
        let p = pts(&[10.0, 20.0, 30.0]);
        let r = AxisRange::PERCENT;
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for field in 0..4 {
                let mut g = geo(true);
                match field {
                    0 => g.plot.x = bad,
                    1 => g.plot.y = bad,
                    2 => g.plot.w = bad,
                    _ => g.plot.h = bad,
                }
                assert!(build_series_path(&p, r, &g).cmds.is_empty());
            }
        }
        // finite ends whose difference overflows
        assert!(!AxisRange::new(-f64::MAX, f64::MAX).is_drawable());
        assert!(
            build_series_path(&p, AxisRange::new(-f64::MAX, f64::MAX), &geo(true))
                .cmds
                .is_empty()
        );
        // non-finite values are skipped
        let mut q = pts(&[10.0, f64::NAN, 30.0, f64::INFINITY]);
        q[0].value = f64::NEG_INFINITY;
        let _ = build_series_path(&q, r, &geo(true));
        // run_to_cmds with non-finite y never panics
        let cmds = run_to_cmds(
            &[(0.0, 0.0), (10.0, f64::NAN), (20.0, 5.0), (30.0, f64::INFINITY)],
            true,
        );
        assert_eq!(cmds.len(), 4);
        assert_eq!(clamp_tangent(1.0, f64::INFINITY), 0.0);
        assert_eq!(clamp_tangent(f64::NAN, 1.0), 0.0);
    }

    #[test]
    fn memory_range_for_uses_visible_window() {
        let gib = 1024.0f64.powi(3);
        // plot 100 px, 1 ms/px, uncompressed -> window [0, 100 ms]
        let mut g = geo(true);
        g.shown_ns = 200 * NPP;
        let p = vec![
            GraphPoint::new(50 * NPP, 10.0),
            GraphPoint::new(150 * NPP, 50.0),
            GraphPoint::new(200 * NPP, 52.0),
            GraphPoint::missing(200 * NPP),
            GraphPoint::new(250 * NPP, 90.0),
        ];
        let r = memory_range_for(&p, &g, Some(16.0 * gib), false);
        assert_eq!(r, memory_range([50.0, 52.0], Some(16.0 * gib), false));
    }

    #[test]
    fn rect_conversions() {
        let r = Rect::new(1.0, 2.0, 3.0, 4.0);
        let p: PlotRect = r.into();
        assert_eq!(p, PlotRect::new(1.0, 2.0, 3.0, 4.0));
        assert_eq!(Rect::from(p), r);
    }

    #[test]
    fn only_visible_points_are_walked() {
        let mut p = pts(&[10.0, 20.0, 30.0]);
        p.insert(0, GraphPoint::new(0, 99.0));
        p.insert(1, GraphPoint::new(NPP / 2, 99.0));
        // 50 px wide -> visible span 50 ms, oldest visible at 50 ms
        let mut g = geo(false);
        g.plot.w = 50.0;
        let s = build_series_path(&p, AxisRange::PERCENT, &g);
        assert_eq!(s.point_count, 3);
    }
}
