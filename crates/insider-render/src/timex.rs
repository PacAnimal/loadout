//! Time → x mapping with optional compressed history.

/// Clamped history multiplier `m`: `clamp(multiplier, 4, 63)` when compressed, else 4.
pub fn history_multiplier(compressed: bool, multiplier: u32) -> u32 {
    if compressed { multiplier.clamp(4, 63) } else { 4 }
}

/// Live span `S = W · nsPerPixel` in ns.
pub fn live_span_ns(width_px: f64, ns_per_pixel: u64) -> f64 {
    width_px.max(0.0) * ns_per_pixel as f64
}

/// Visible span `m · S / 4` in ns; `m` clamped to 4–63.
pub fn visible_span_ns(width_px: f64, ns_per_pixel: u64, m: u32) -> f64 {
    f64::from(m.clamp(4, 63)) * live_span_ns(width_px, ns_per_pixel) / 4.0
}

/// Oldest timestamp inside the visible window, `shown − m·S/4` rounded up; points at or after it are
/// drawn (with `Series::first_at_or_after`).
pub fn oldest_visible_ns(shown: u64, span_ns: f64) -> u64 {
    let oldest = shown as f64 - span_ns;
    if oldest <= 0.0 { 0 } else { oldest.ceil() as u64 }
}

/// Ratio `r` solving `1 + r + r² + r³ = m`, by bisection on [0, m].
pub fn compression_ratio(m: f64) -> f64 {
    if m <= 4.0 {
        return 1.0;
    }
    let f = |r: f64| 1.0 + r + r * r + r * r * r - m;
    let (mut lo, mut hi) = (0.0f64, m);
    for _ in 0..64 {
        let mid = 0.5 * (lo + hi);
        if f(mid) < 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

/// Maps point age (in plot widths) to distance from the right edge (fraction of plot width).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeMap {
    /// Compression ratio r; 1 means linear.
    r: f64,
    /// Quarter densities r^k.
    dens: [f64; 4],
    /// Age (plot widths) at the start of each quarter, plus the end.
    starts: [f64; 5],
}

impl TimeMap {
    /// `m` from [`history_multiplier`]; clamped to 4–63.
    pub fn new(m: u32) -> Self {
        let r = compression_ratio(f64::from(m.clamp(4, 63)));
        let dens = [1.0, r, r * r, r * r * r];
        let mut starts = [0.0; 5];
        for k in 0..4 {
            starts[k + 1] = starts[k] + dens[k] / 4.0;
        }
        Self { r, dens, starts }
    }

    pub fn linear() -> Self {
        Self::new(4)
    }

    pub fn ratio(&self) -> f64 {
        self.r
    }

    pub fn is_linear(&self) -> bool {
        (self.r - 1.0).abs() < 1e-12
    }

    /// Total age (plot widths) covered by the full plot width: `m / 4`.
    pub fn max_age(&self) -> f64 {
        self.starts[4]
    }

    // end slopes of quarter k in time-per-position units, relative to the quarter density
    fn slopes(&self, k: usize) -> (f64, f64) {
        let d = self.dens[k];
        // density continuous at the quarter 0/1 border (C¹); any monotone C¹
        // mapping with these quarter boundaries would do
        let s0 = if k <= 1 { 1.0 } else { 0.5 * (self.dens[k - 1] + d) };
        let s1 = if k == 3 { d } else { 0.5 * (d + self.dens[k + 1]) };
        (s0 / d, s1 / d)
    }

    // hermite u(t) with u(0)=0, u(1)=1 and end slopes m0, m1
    fn hermite(t: f64, m0: f64, m1: f64) -> (f64, f64) {
        let t2 = t * t;
        let t3 = t2 * t;
        let h10 = t3 - 2.0 * t2 + t;
        let h01 = -2.0 * t3 + 3.0 * t2;
        let h11 = t3 - t2;
        let u = h10 * m0 + h01 + h11 * m1;
        let du = (3.0 * t2 - 4.0 * t + 1.0) * m0 + (-6.0 * t2 + 6.0 * t) + (3.0 * t2 - 2.0 * t) * m1;
        (u, du)
    }

    /// Distance from the right edge `d` (fraction of width) for age `a` (plot widths).
    pub fn distance(&self, age: f64) -> f64 {
        if self.is_linear() || age <= 0.0 {
            return age;
        }
        if age >= self.starts[4] {
            return 1.0 + (age - self.starts[4]) / self.dens[3];
        }
        let k = (0..4).rfind(|&k| age >= self.starts[k]).unwrap_or(0);
        if k == 0 {
            return age;
        }
        let u = (age - self.starts[k]) / (self.starts[k + 1] - self.starts[k]);
        let (m0, m1) = self.slopes(k);
        let mut t = u;
        for _ in 0..4 {
            let (val, du) = Self::hermite(t, m0, m1);
            t = (t - (val - u) / du.max(1e-12)).clamp(0.0, 1.0);
        }
        (k as f64 + t) / 4.0
    }

    /// Age (plot widths) at distance `d` from the right edge.
    pub fn age(&self, d: f64) -> f64 {
        if self.is_linear() || d <= 0.0 {
            return d;
        }
        if d >= 1.0 {
            return self.starts[4] + (d - 1.0) * self.dens[3];
        }
        let q = d * 4.0;
        let k = (q.floor() as usize).min(3);
        if k == 0 {
            return d;
        }
        let (m0, m1) = self.slopes(k);
        let (u, _) = Self::hermite(q - k as f64, m0, m1);
        self.starts[k] + u * (self.starts[k + 1] - self.starts[k])
    }

    /// Time density `d(age)/d(distance)` at distance `d`: 1 in quarter 0, the last density past the plot.
    pub fn density(&self, d: f64) -> f64 {
        if self.is_linear() || d <= 0.0 {
            return 1.0;
        }
        if d >= 1.0 {
            return self.dens[3];
        }
        let q = d * 4.0;
        let k = (q.floor() as usize).min(3);
        if k == 0 {
            return 1.0;
        }
        let (m0, m1) = self.slopes(k);
        let (_, du) = Self::hermite(q - k as f64, m0, m1);
        du * self.dens[k]
    }

    /// How far right (device px) the content now at column centre `x` of a `width` px plot was drawn
    /// when the clock stood `steps` px (of the 1:1 quarter) earlier: `steps` in quarter 0, less where
    /// time is compressed.
    pub fn source_shift(&self, x: f64, width: f64, steps: f64) -> f64 {
        if self.is_linear() {
            return steps;
        }
        if !(width.is_finite() && width > 0.0) {
            return 0.0;
        }
        let d = (width - x) / width;
        width * (d - self.distance(self.age(d) - steps / width))
    }

    /// x for timestamp `ts`: `x = plot_x + W − W·d`. A zero or non-finite span maps to the right edge.
    pub fn x_for(&self, ts: u64, shown: u64, live_span_ns: f64, plot_x: f64, width: f64) -> f64 {
        let edge = plot_x + width;
        if !(live_span_ns.is_finite() && live_span_ns > 0.0) {
            return edge;
        }
        let age = (shown as f64 - ts as f64) / live_span_ns;
        let x = edge - width * self.distance(age);
        if x.is_finite() { x } else { edge }
    }
}

/// Most strips one graph is split into; past it the reach shrinks and the image is re-rasterised sooner.
pub const MAX_STRIPS: usize = 64;
/// Largest spread (device px) of the true source shifts inside one strip, at every step up to the reach.
pub const STRIP_SPREAD_PX: f64 = 0.5;

/// A vertical band `[x0, x1)` of the plot (device px) that scrolls by one source offset.
#[derive(Debug, Clone, PartialEq)]
pub struct Strip {
    pub x0: u32,
    pub x1: u32,
    /// source shift per clock step 0..=reach; empty means 1:1
    shift: Vec<f32>,
}

impl Strip {
    pub fn width(&self) -> u32 {
        self.x1 - self.x0
    }

    /// Rounded source offset (device px) after `steps` clock steps; clamped at the plan's reach.
    pub fn offset(&self, steps: u32) -> u32 {
        match self.shift.len() {
            0 => steps,
            n => self.shift[(steps as usize).min(n - 1)].round().max(0.0) as u32,
        }
    }
}

/// How a raster drawn at one `shown` follows the clock without re-rasterising: the plot is split into
/// strips, each moved by the mean true source shift of its columns ([`TimeMap::source_shift`]), so
/// compressed history drifts slower than the 1:1 quarter.
#[derive(Debug, Clone, PartialEq)]
pub struct StripPlan {
    /// clock steps (device px) the strips stay within [`STRIP_SPREAD_PX`] of the true mapping
    pub reach: u32,
    pub strips: Vec<Strip>,
}

impl StripPlan {
    /// Strips for a `width` px plot good for `reach` clock steps. A linear map is one 1:1 strip with
    /// unlimited reach.
    pub fn new(map: &TimeMap, width: u32, reach: u32) -> Self {
        if map.is_linear() || width == 0 {
            return Self {
                reach: u32::MAX,
                strips: vec![Strip {
                    x0: 0,
                    x1: width,
                    shift: Vec::new(),
                }],
            };
        }
        let reach = reach.max(1);
        let w = f64::from(width);
        // true shift of every column centre for steps 1..=reach
        let table: Vec<Vec<f64>> = (0..width)
            .map(|x| {
                (1..=reach)
                    .map(|s| map.source_shift(f64::from(x) + 0.5, w, f64::from(s)))
                    .collect()
            })
            .collect();
        let strips = Self::build(&table, reach);
        if strips.len() <= MAX_STRIPS {
            return Self { reach, strips };
        }
        // largest reach that fits the cap; the strip count grows with the reach
        let (mut lo, mut hi) = (1, reach);
        let mut best = Self::build(&table, 1);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            let strips = Self::build(&table, mid);
            if strips.len() <= MAX_STRIPS {
                lo = mid;
                best = strips;
            } else {
                hi = mid;
            }
        }
        Self {
            reach: lo,
            strips: best,
        }
    }

    // greedy from the right edge: grow a strip left while every step's shifts stay within the spread
    fn build(table: &[Vec<f64>], k: u32) -> Vec<Strip> {
        let k = k as usize;
        let mut out = Vec::new();
        let mut x1 = table.len();
        while x1 > 0 {
            let mut lo = table[x1 - 1][..k].to_vec();
            let mut hi = lo.clone();
            let mut x0 = x1 - 1;
            while x0 > 0 {
                let c = &table[x0 - 1][..k];
                let fits = c
                    .iter()
                    .zip(lo.iter().zip(&hi))
                    .all(|(v, (l, h))| v.max(*h) - v.min(*l) <= STRIP_SPREAD_PX);
                if !fits {
                    break;
                }
                for (v, (l, h)) in c.iter().zip(lo.iter_mut().zip(hi.iter_mut())) {
                    *l = l.min(*v);
                    *h = h.max(*v);
                }
                x0 -= 1;
            }
            let shift = std::iter::once(0.0)
                .chain(lo.iter().zip(&hi).map(|(l, h)| (0.5 * (l + h)) as f32))
                .collect();
            out.push(Strip {
                x0: x0 as u32,
                x1: x1 as u32,
                shift,
            });
            x1 = x0;
        }
        out.reverse();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_for_zero_span_is_right_edge() {
        let t = TimeMap::new(15);
        assert_eq!(t.x_for(5, 10, 0.0, 2.0, 100.0), 102.0);
        assert_eq!(t.x_for(5, 10, f64::NAN, 2.0, 100.0), 102.0);
        assert!((t.x_for(10, 10, 100.0, 2.0, 100.0) - 102.0).abs() < 1e-9);
    }

    #[test]
    fn time_map_clamps_multiplier() {
        assert_eq!(TimeMap::new(0), TimeMap::linear());
        assert_eq!(TimeMap::new(1000), TimeMap::new(63));
    }

    #[test]
    fn multiplier_clamps() {
        assert_eq!(history_multiplier(false, 40), 4);
        assert_eq!(history_multiplier(true, 2), 4);
        assert_eq!(history_multiplier(true, 99), 63);
        assert_eq!(history_multiplier(true, 15), 15);
    }

    #[test]
    fn span_example() {
        // W = 400, P = 2, T = 1 s -> 0.5 s/px, S = 200 s, m = 15 -> 750 s
        let npp = 500_000_000;
        assert_eq!(live_span_ns(400.0, npp), 200e9);
        assert_eq!(visible_span_ns(400.0, npp, 15), 750e9);
    }

    #[test]
    fn ratios() {
        assert!((compression_ratio(4.0) - 1.0).abs() < 1e-9);
        assert!((compression_ratio(15.0) - 2.0).abs() < 1e-9);
        assert!((compression_ratio(40.0) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn linear_identity() {
        let t = TimeMap::linear();
        assert_eq!(t.distance(0.3), 0.3);
        assert_eq!(t.age(0.7), 0.7);
    }

    #[test]
    fn quarter_boundaries() {
        let t = TimeMap::new(15);
        assert!((t.distance(0.25) - 0.25).abs() < 1e-9);
        assert!((t.distance(0.75) - 0.5).abs() < 1e-9);
        assert!((t.distance(1.75) - 0.75).abs() < 1e-9);
        assert!((t.distance(3.75) - 1.0).abs() < 1e-9);
        assert!((t.max_age() - 3.75).abs() < 1e-12);
    }

    #[test]
    fn round_trip_and_monotone() {
        let t = TimeMap::new(15);
        let mut prev = -1.0;
        for i in 0..=100 {
            let d = i as f64 / 100.0;
            let a = t.age(d);
            assert!(a > prev);
            prev = a;
            assert!((t.distance(a) - d).abs() < 1e-6, "d={d}");
        }
    }

    #[test]
    fn past_last_quarter_is_linear() {
        let t = TimeMap::new(15);
        assert!((t.distance(3.75 + 8.0) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn density_is_the_slope_of_age() {
        for m in [4, 15, 40, 63] {
            let t = TimeMap::new(m);
            let mut integral = 0.0;
            let n = 4000;
            for i in 0..n {
                let d = (i as f64 + 0.5) / n as f64;
                let h = 1e-6;
                let fd = (t.age(d + h) - t.age(d - h)) / (2.0 * h);
                assert!((t.density(d) - fd).abs() < 1e-4 * fd.max(1.0), "m={m} d={d}");
                assert!(t.density(d) >= 1.0 - 1e-12);
                integral += t.density(d) / n as f64;
            }
            assert!((integral - t.max_age()).abs() < 1e-3, "m={m}");
        }
        let t = TimeMap::new(15);
        assert_eq!(t.density(0.1), 1.0);
        assert_eq!(t.density(-1.0), 1.0);
        assert_eq!(t.density(2.0), 8.0);
        // C¹ across every quarter border: the density is continuous
        for m in [15, 40, 63] {
            let t = TimeMap::new(m);
            for b in [0.25, 0.5, 0.75] {
                assert!(
                    (t.density(b - 1e-9) - t.density(b + 1e-9)).abs() < 1e-6,
                    "m={m} border {b}"
                );
            }
        }
        assert!((t.density(0.25 + 1e-12) - 1.0).abs() < 1e-9);
        assert!((t.density(0.5) - 3.0).abs() < 1e-9);
        assert!((t.density(0.75) - 6.0).abs() < 1e-9);
        assert_eq!(TimeMap::linear().density(0.9), 1.0);
    }

    #[test]
    fn source_shift_follows_the_mapping() {
        let lin = TimeMap::linear();
        assert_eq!(lin.source_shift(10.5, 320.0, 7.0), 7.0);
        let t = TimeMap::new(15);
        let w = 320.0;
        // the newest quarter is 1:1 while the source stays in it
        assert!((t.source_shift(300.5, w, 5.0) - 5.0).abs() < 1e-9);
        for x in [10.5, 100.5, 200.5] {
            // the local speed is 1 / density
            let v = 1.0 / t.density((w - x) / w);
            assert!((t.source_shift(x, w, 1.0) - v).abs() < 0.02, "x={x}");
            assert!(t.source_shift(x, w, 16.0) < 16.0);
            // the content found `shift` to the right lands exactly on x after the clock moved
            let s = t.source_shift(x, w, 16.0);
            let src_age = t.age((w - x - s) / w);
            let now_age = t.age((w - x) / w);
            assert!((now_age - src_age - 16.0 / w).abs() < 1e-6, "x={x}");
        }
        assert_eq!(t.source_shift(1.0, 0.0, 3.0), 0.0);
    }

    fn check_plan(m: u32, width: u32, reach: u32) -> StripPlan {
        let t = TimeMap::new(m);
        let plan = StripPlan::new(&t, width, reach);
        assert!(plan.strips.len() <= MAX_STRIPS);
        assert!(plan.reach >= 1 && plan.reach <= reach);
        let mut x = 0;
        for s in &plan.strips {
            assert_eq!(s.x0, x, "strips tile the plot");
            assert!(s.x1 > s.x0);
            x = s.x1;
        }
        assert_eq!(x, width);
        // every column of a strip stays within half the spread of its true shift, at every step
        for s in &plan.strips {
            for k in 1..=plan.reach {
                let mean = f64::from(s.shift[k as usize]);
                for c in s.x0..s.x1 {
                    let truth = t.source_shift(f64::from(c) + 0.5, f64::from(width), f64::from(k));
                    assert!(
                        (truth - mean).abs() <= STRIP_SPREAD_PX / 2.0 + 1e-4,
                        "m={m} w={width} k={k} x={c}"
                    );
                    assert!(f64::from(s.offset(k)) <= f64::from(k));
                }
            }
        }
        // the newest quarter scrolls 1:1 in one strip
        let last = plan.strips.last().unwrap();
        assert!(last.x0 <= width * 3 / 4 + 1);
        assert!((1..=plan.reach).all(|k| last.offset(k) == k));
        plan
    }

    #[test]
    fn strip_plans_at_typical_sizes() {
        // (multiplier, plot px, requested reach) -> one sample interval (16 px × scale) must fit
        for (m, w, reach, scale) in [
            (15, 320, 24, 1),
            (15, 640, 40, 2),
            (15, 1200, 24, 1),
            (15, 2400, 40, 2),
            (40, 320, 24, 1),
            (40, 640, 40, 2),
            (40, 1200, 24, 1),
            (40, 2400, 40, 2),
        ] {
            let plan = check_plan(m, w, reach);
            assert!(plan.reach >= 16 * scale, "m={m} w={w}: reach {}", plan.reach);
            assert!(plan.strips.len() > 8, "compressed history needs several strips");
        }
    }

    #[test]
    fn strip_plan_shrinks_reach_at_the_cap() {
        let plan = check_plan(40, 640, 160);
        assert!(plan.reach < 160);
    }

    #[test]
    fn linear_plan_is_one_strip() {
        let plan = StripPlan::new(&TimeMap::linear(), 320, 24);
        assert_eq!(plan.strips.len(), 1);
        assert_eq!((plan.strips[0].x0, plan.strips[0].x1), (0, 320));
        assert_eq!(plan.strips[0].offset(1000), 1000);
        assert_eq!(plan.reach, u32::MAX);
        assert_eq!(StripPlan::new(&TimeMap::new(15), 0, 24).strips.len(), 1);
    }

    #[test]
    fn oldest_visible_matches_first_at_or_after() {
        use insider_core::history::{Point, Series};
        let mut s = Series::new(u64::MAX);
        for t in [10u64, 20, 30, 40, 50] {
            s.push(Point::value(t, 1.0));
        }
        let first = |shown, span| s.first_at_or_after(oldest_visible_ns(shown, span));
        assert_eq!(first(50, 25.0), 2);
        assert_eq!(first(50, 100.0), 0);
        assert_eq!(first(50, 0.0), 4);
        assert_eq!(first(50, 29.5), 2);
        assert_eq!(first(50, 30.0), 1);
        assert_eq!(oldest_visible_ns(10, 20.0), 0);
    }
}
