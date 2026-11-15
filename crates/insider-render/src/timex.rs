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
        let s0 = if k == 0 { 1.0 } else { 0.5 * (self.dens[k - 1] + d) };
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
