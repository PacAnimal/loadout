//! Speedometer-style readouts: displayed values that count towards their targets.
//!
//! live numbers count up and down instead of jumping. A value follows its target as a
//! critically damped (non-overshooting) first-order lag, its speed clamped while away from the target,
//! so it passes through the steps it crosses and settles exactly. What is shown is quantised to the
//! profile's quantum with a dead band: it only changes once the value is more than 0.5 + dead band
//! quanta away from it, so jittering input never flickers between neighbours. Rates spanning orders
//! of magnitude follow in log space (log2(1 + v)), so a jump from 1 KB/s to 1 GB/s counts as fast as
//! one from 1 MB/s to 1 GB/s. [`Gauges`] owns every live odometer of a draw by key.

use std::collections::HashMap;

/// follow time constant of the CPU readout, seconds
pub const TAU_S: f64 = 0.35;
/// fastest count of the CPU readout, units per second
pub const MAX_RATE: f64 = 120.0;
/// slowest count of the CPU readout while away from the target, units per second
pub const MIN_RATE: f64 = 1.0;
/// margin past the half-way point, in quanta, before the shown value changes
pub const DEAD_BAND: f64 = 0.3;

/// The space a value is followed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
    Linear,
    /// `log2(1 + v)`, for non-negative rates
    Log2,
}

impl Space {
    /// a value this space can show: rates are never negative
    fn clamp(self, v: f64) -> f64 {
        match self {
            Space::Linear => v,
            Space::Log2 => v.max(0.0),
        }
    }

    /// into this space; `v` is clamped first
    fn to(self, v: f64) -> f64 {
        let v = self.clamp(v);
        match self {
            Space::Linear => v,
            Space::Log2 => v.ln_1p() / std::f64::consts::LN_2,
        }
    }

    fn from(self, x: f64) -> f64 {
        match self {
            Space::Linear => x,
            Space::Log2 => self.clamp((x * std::f64::consts::LN_2).exp_m1()),
        }
    }
}

/// How an odometer follows; rates and the dead band are in units of `space`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profile {
    /// time constant, seconds
    pub tau_s: f64,
    /// slowest count while away from the target, per second
    pub min_rate: f64,
    /// fastest count, per second
    pub max_rate: f64,
    /// in quanta
    pub dead_band: f64,
    /// display step
    pub quantum: f64,
    pub space: Space,
    /// once settled after counting, show the target itself rather than its quantised step, so the
    /// final text is exactly the reading's; the count never passes the target
    pub exact: bool,
}

impl Profile {
    /// Big integer percent readout (Summary CPU).
    pub const READOUT: Profile = Profile {
        tau_s: TAU_S,
        min_rate: MIN_RATE,
        max_rate: MAX_RATE,
        dead_band: DEAD_BAND,
        quantum: 1.0,
        space: Space::Linear,
        exact: false,
    };
    /// Meter bars and their one-decimal percent labels.
    pub const METER: Profile = Profile {
        quantum: 0.1,
        exact: true,
        ..Profile::READOUT
    };
    /// Byte and bit rates: in log2 space, steps of 1/64 (about 1.1 %) with a half-step dead band, so
    /// the three significant digits of a formatted rate count without flicker; 0 → 1 GB/s takes about
    /// two seconds.
    pub const RATE: Profile = Profile {
        tau_s: TAU_S,
        min_rate: 0.5,
        max_rate: 40.0,
        dead_band: 0.5,
        quantum: 1.0 / 64.0,
        space: Space::Log2,
        exact: true,
    };
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Odometer {
    profile: Profile,
    /// continuous value, profile space
    shown: f64,
    target: f64,
    /// the target as given
    raw: f64,
    /// value shown, profile space: a multiple of the quantum, or the target when settled exactly
    display: f64,
    /// the display was set to the target since it last moved
    at_raw: bool,
}

impl Default for Odometer {
    fn default() -> Self {
        Self::new(0.0)
    }
}

impl Odometer {
    /// An odometer with the [`Profile::READOUT`] profile at `v`.
    pub fn new(v: f64) -> Self {
        Self::with_profile(v, Profile::READOUT)
    }

    pub fn with_profile(v: f64, profile: Profile) -> Self {
        let raw = if v.is_finite() { profile.space.clamp(v) } else { 0.0 };
        let x = profile.space.to(raw);
        let display = if profile.exact { x } else { quantise(x, profile.quantum) };
        Self {
            profile,
            shown: x,
            target: x,
            raw,
            display,
            at_raw: profile.exact,
        }
    }

    pub fn set_target(&mut self, target: f64) {
        if target.is_finite() {
            self.raw = self.profile.space.clamp(target);
            self.target = self.profile.space.to(target);
        }
    }

    /// Moves `dt` seconds towards `target`; returns the integer to show.
    pub fn update(&mut self, target: f64, dt: f64) -> u32 {
        self.step(target, dt);
        self.value()
    }

    /// Moves `dt` seconds towards `target`; returns the value to show.
    pub fn step(&mut self, target: f64, dt: f64) -> f64 {
        let p = self.profile;
        self.set_target(target);
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        let d = self.target - self.shown;
        let speed = (d.abs() / p.tau_s).clamp(p.min_rate, p.max_rate);
        // exact first-order step, but never slower than min_rate or faster than max_rate
        let step = (d.abs() * (1.0 - (-dt / p.tau_s).exp())).clamp(p.min_rate * dt, speed * dt);
        if step >= d.abs() {
            self.shown = self.target;
        } else {
            self.shown += step.copysign(d);
        }
        let band = p.quantum * (0.5 + p.dead_band);
        if (self.shown - self.display).abs() > band {
            self.display = quantise(self.shown, p.quantum);
            self.at_raw = false;
            if p.exact {
                // the count never passes the target
                self.display = if d > 0.0 {
                    self.display.min(self.target)
                } else {
                    self.display.max(self.target)
                };
            }
        }
        // both inside the shown step's dead band: what is shown cannot change, so settle
        let near = |v: f64| (v - self.display).abs() <= band;
        if near(self.shown) && near(self.target) {
            self.shown = self.target;
        }
        if p.exact && !self.at_raw && self.shown == self.target {
            self.display = self.target;
            self.at_raw = true;
        }
        self.display()
    }

    /// The value shown.
    pub fn display(&self) -> f64 {
        if self.display == self.target {
            self.raw
        } else {
            self.profile.space.from(self.display)
        }
    }

    /// The value shown as an integer (negative values show 0).
    pub fn value(&self) -> u32 {
        let v = self.display().round().max(0.0);
        if v >= f64::from(u32::MAX) { u32::MAX } else { v as u32 }
    }

    /// The continuous displayed value.
    pub fn shown(&self) -> f64 {
        if self.shown == self.target {
            self.raw
        } else {
            self.profile.space.from(self.shown)
        }
    }

    /// Still counting towards the target.
    pub fn is_moving(&self) -> bool {
        self.shown != self.target
    }
}

fn quantise(x: f64, quantum: f64) -> f64 {
    (x / quantum + 0.5).floor() * quantum
}

#[derive(Clone, Copy, Debug)]
struct Gauge {
    odometer: Odometer,
    touched: bool,
}

/// Every live odometer of the app by key, stepped once per draw by the draw-time delta.
///
/// Call [`Gauges::begin_frame`] before a draw and [`Gauges::end_frame`] after it; keys not followed
/// during the draw are dropped, so a value that comes back starts at its target again.
#[derive(Clone, Debug, Default)]
pub struct Gauges {
    items: HashMap<String, Gauge>,
    last_ns: Option<u64>,
    dt: f64,
}

impl Gauges {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_frame(&mut self, now_ns: u64) {
        self.dt = self.last_ns.map_or(0.0, |l| now_ns.saturating_sub(l) as f64 / 1e9);
        self.last_ns = Some(now_ns);
        for g in self.items.values_mut() {
            g.touched = false;
        }
    }

    pub fn end_frame(&mut self) {
        self.items.retain(|_, g| g.touched);
    }

    /// The value to show for `key` this draw; `None` (a missing reading) resets the key. A key's
    /// first sight starts at its target. Following a key twice in one draw steps it once.
    pub fn follow(&mut self, key: &str, value: Option<f64>, profile: &Profile) -> Option<f64> {
        let Some(v) = value.filter(|v| v.is_finite()) else {
            self.items.remove(key);
            return None;
        };
        let dt = self.dt;
        match self.items.get_mut(key) {
            Some(g) if g.odometer.profile == *profile => {
                if g.touched {
                    g.odometer.set_target(v);
                } else {
                    g.odometer.step(v, dt);
                }
                g.touched = true;
                Some(g.odometer.display())
            }
            _ => {
                let odometer = Odometer::with_profile(v, *profile);
                let shown = odometer.display();
                self.items.insert(
                    key.to_string(),
                    Gauge {
                        odometer,
                        touched: true,
                    },
                );
                Some(shown)
            }
        }
    }

    /// A rate as text through [`Profile::RATE`]; missing shows `MISSING`.
    pub fn rate(&mut self, key: &str, value: Option<f64>, fmt: impl FnOnce(f64) -> String) -> String {
        self.follow(key, value, &Profile::RATE)
            .map_or_else(|| insider_render::format::MISSING.to_string(), fmt)
    }

    /// Any value is still counting.
    pub fn is_moving(&self) -> bool {
        self.items.values().any(|g| g.odometer.is_moving())
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f64 = 1.0 / 200.0;

    fn run(o: &mut Odometer, target: f64, dt: f64, max_steps: usize) -> Vec<u32> {
        let mut out = vec![o.value()];
        for _ in 0..max_steps {
            if !o.is_moving() && o.target == target {
                break;
            }
            out.push(o.update(target, dt));
        }
        out
    }

    #[test]
    fn counts_through_intermediate_integers() {
        let mut o = Odometer::new(20.0);
        let seen = run(&mut o, 30.0, DT, 10_000);
        let mut distinct = seen.clone();
        distinct.dedup();
        assert_eq!(distinct, (20..=30).collect::<Vec<u32>>());
        let mut o = Odometer::new(30.0);
        let mut down = run(&mut o, 20.0, DT, 10_000);
        down.dedup();
        assert_eq!(down, (20..=30).rev().collect::<Vec<u32>>());
    }

    #[test]
    fn settles_exactly_on_target() {
        for (from, to) in [(0.0, 100.0), (100.0, 0.0), (33.0, 34.0), (50.0, 50.25), (12.5, 87.0)] {
            let mut o = Odometer::new(from);
            run(&mut o, to, 1.0 / 30.0, 10_000);
            assert!(!o.is_moving());
            assert_eq!(o.shown(), to);
        }
        let mut o = Odometer::new(0.0);
        run(&mut o, 57.0, 1.0 / 60.0, 10_000);
        assert_eq!(o.value(), 57);
        // a settled odometer stays put
        assert_eq!(o.update(57.0, 1.0), 57);
        assert!(!o.is_moving());
    }

    #[test]
    fn dead_band_stops_flicker() {
        let mut o = Odometer::new(34.0);
        let mut shown = Vec::new();
        for i in 0..400 {
            let target = if i % 2 == 0 { 33.6 } else { 34.4 };
            // a new sample every half second, redrawn at 30 fps in between
            for _ in 0..15 {
                shown.push(o.update(target, 1.0 / 30.0));
            }
        }
        assert!(shown.iter().all(|&v| v == 34), "{shown:?}");
        // inside the band nothing animates: settled after one update each sample
        let mut o = Odometer::new(34.0);
        for target in [33.6, 34.4, 33.6, 34.4] {
            assert_eq!(o.update(target, 1.0 / 30.0), 34);
            assert!(!o.is_moving(), "target {target}");
        }
        // from 33 the same jitter holds 33
        let mut o = Odometer::new(33.0);
        for i in 0..100 {
            let target = if i % 2 == 0 { 33.6 } else { 33.2 };
            assert_eq!(o.update(target, 0.1), 33);
        }
    }

    #[test]
    fn rate_limits_hold() {
        // far away: never faster than MAX_RATE
        let mut o = Odometer::new(0.0);
        let mut last = o.shown();
        for _ in 0..20 {
            o.update(100.0, 0.01);
            assert!(o.shown() - last <= MAX_RATE * 0.01 + 1e-9);
            last = o.shown();
        }
        assert!((o.shown() - MAX_RATE * 0.2).abs() < 1e-9, "saturated at the cap");
        // close by: never slower than MIN_RATE until it arrives
        let mut o = Odometer::new(50.0);
        let mut last = o.shown();
        let mut steps = 0;
        while o.is_moving() || steps == 0 {
            o.update(50.1, 0.01);
            let moved = o.shown() - last;
            assert!(moved >= MIN_RATE * 0.01 - 1e-12 || o.shown() == 50.1, "{moved}");
            last = o.shown();
            steps += 1;
            assert!(steps <= 11);
        }
        // a 1 % and a 100 % jump both arrive within three seconds
        for (from, to) in [(10.0, 11.0), (0.0, 100.0)] {
            let mut o = Odometer::new(from);
            for _ in 0..300 {
                o.update(to, 0.01);
            }
            assert_eq!(o.shown(), to);
        }
    }

    #[test]
    fn follows_like_a_damped_lag() {
        // mid range: one time constant covers ~63 % of the way, without overshoot
        let mut o = Odometer::new(40.0);
        for _ in 0..35 {
            o.update(50.0, 0.01);
        }
        assert!(
            (o.shown() - (40.0 + 10.0 * (1.0 - (-1.0f64).exp()))).abs() < 0.05,
            "{}",
            o.shown()
        );
        for _ in 0..1000 {
            o.update(50.0, 0.01);
            assert!(o.shown() <= 50.0);
        }
    }

    #[test]
    fn ignores_bad_input() {
        let mut o = Odometer::new(f64::NAN);
        assert_eq!(o.value(), 0);
        o.update(10.0, 1.0);
        assert_eq!(o.update(f64::NAN, f64::INFINITY), o.value());
        assert!(o.shown().is_finite());
    }

    fn fmt_rate(v: f64) -> String {
        insider_render::format::byte_rate(v)
    }

    // steps a rate odometer at 30 fps until settled; the formatted texts it showed, deduped
    fn rate_run(from: f64, to: f64) -> (Vec<f64>, Vec<String>, Odometer) {
        let mut o = Odometer::with_profile(from, Profile::RATE);
        let mut shown = vec![o.display()];
        for _ in 0..10_000 {
            if !o.is_moving() && o.target == Space::Log2.to(to) {
                break;
            }
            shown.push(o.step(to, 1.0 / 30.0));
        }
        let mut texts: Vec<String> = shown.iter().map(|v| fmt_rate(*v)).collect();
        texts.dedup();
        (shown, texts, o)
    }

    #[test]
    fn readout_profile_is_the_original() {
        // the CPU readout keeps its constants
        let p = Profile::READOUT;
        assert_eq!(
            (p.tau_s, p.min_rate, p.max_rate, p.dead_band, p.quantum, p.exact),
            (TAU_S, MIN_RATE, MAX_RATE, DEAD_BAND, 1.0, false)
        );
        assert_eq!(p.space, Space::Linear);
        assert_eq!(Odometer::new(3.0), Odometer::with_profile(3.0, Profile::READOUT));
    }

    #[test]
    fn meter_profile_counts_in_tenths() {
        let mut o = Odometer::with_profile(10.0, Profile::METER);
        let mut seen = vec![o.display()];
        while o.is_moving() || seen.len() == 1 {
            seen.push(o.step(11.0, 1.0 / 200.0));
            assert!(seen.len() < 10_000);
        }
        seen.dedup();
        let tenths: Vec<i64> = seen.iter().map(|v| (v * 10.0).round() as i64).collect();
        assert_eq!(tenths, (100..=110).collect::<Vec<i64>>());
        assert_eq!(o.shown(), 11.0);
        // ±0.03 jitter around 42.5 never changes the label
        let mut o = Odometer::with_profile(42.5, Profile::METER);
        for i in 0..200 {
            let v = o.step(if i % 2 == 0 { 42.47 } else { 42.53 }, 1.0 / 30.0);
            assert_eq!(insider_render::format::percent(v), "42.5%");
        }
    }

    #[test]
    fn rates_count_through_in_log_space() {
        let kb = 1024.0;
        // up three orders of magnitude, through every unit on the way
        let (shown, texts, o) = rate_run(kb, kb * kb * kb);
        assert_eq!(o.shown(), kb * kb * kb, "settles exactly");
        assert_eq!(texts.last().unwrap(), "1.00 GB/sec");
        for unit in ["KB/sec", "MB/sec", "GB/sec"] {
            assert!(texts.iter().any(|t| t.ends_with(unit)), "{unit}: {texts:?}");
        }
        assert!(texts.len() > 20, "counts visibly: {texts:?}");
        assert!(shown.windows(2).all(|w| w[1] >= w[0]), "monotone up");
        assert!(shown.iter().all(|v| *v <= kb * kb * kb), "no overshoot");
        // and back down to zero
        let (shown, texts, o) = rate_run(kb * kb * kb, 0.0);
        assert_eq!(o.shown(), 0.0);
        assert_eq!(texts.last().unwrap(), "0 B/sec");
        assert!(shown.windows(2).all(|w| w[1] <= w[0]), "monotone down");
        assert!(shown.iter().all(|v| *v >= 0.0), "no overshoot");
        // a big jump settles within a few seconds at 30 fps
        assert!(shown.len() < 30 * 4, "{} frames", shown.len());
    }

    #[test]
    fn rates_do_not_flicker_on_jitter() {
        // ±0.5 % around a rate: the text never changes
        for base in [1500.0, 2.5e6, 7.3e8] {
            let mut o = Odometer::with_profile(base, Profile::RATE);
            let first = fmt_rate(o.display());
            for i in 0..300 {
                let v = base * if i % 2 == 0 { 0.995 } else { 1.005 };
                assert_eq!(fmt_rate(o.step(v, 1.0 / 30.0)), first, "{base}");
                assert!(!o.is_moving(), "settles inside the band");
            }
        }
    }

    #[test]
    fn log_space_round_trips() {
        for v in [0.0, 1.0, 1023.0, 1e6, 3.3e9] {
            let o = Odometer::with_profile(v, Profile::RATE);
            assert!((o.shown() - v).abs() <= v * 1e-12 + 1e-9, "{v}");
        }
        assert_eq!(Odometer::with_profile(-5.0, Profile::RATE).shown(), 0.0);
    }

    #[test]
    fn gauges_follow_by_key() {
        let p = Profile::METER;
        let mut g = Gauges::new();
        g.begin_frame(0);
        // first sight starts at the target
        assert_eq!(g.follow("a", Some(80.0), &p), Some(80.0));
        assert_eq!(g.follow("b", Some(10.0), &p), Some(10.0));
        g.end_frame();
        assert!(!g.is_moving());
        // a jump counts over later frames
        g.begin_frame(33_000_000);
        let a = g.follow("a", Some(20.0), &p).unwrap();
        assert!(a < 80.0 && a > 20.0, "{a}");
        g.follow("b", Some(10.0), &p);
        g.end_frame();
        assert!(g.is_moving());
        // b untouched for a frame: dropped
        let mut t = 33_000_000;
        let mut frames = 0;
        while g.is_moving() {
            t += 33_000_000;
            g.begin_frame(t);
            g.follow("a", Some(20.0), &p);
            g.end_frame();
            frames += 1;
            assert!(frames < 300);
        }
        assert_eq!(g.len(), 1);
        g.begin_frame(t + 33_000_000);
        assert_eq!(g.follow("a", Some(20.0), &p), Some(20.0), "settled exactly");
        // b comes back: starts at its target again
        assert_eq!(g.follow("b", Some(55.0), &p), Some(55.0));
        // a missing value shows missing and resets the key
        assert_eq!(g.follow("a", None, &p), None);
        assert_eq!(g.len(), 1);
        assert_eq!(g.follow("a", Some(5.0), &p), Some(5.0));
        g.end_frame();
        assert!(!g.is_moving());
        // following a key twice in a draw steps it once
        g.begin_frame(t + 66_000_000);
        g.follow("a", Some(5.0), &p);
        g.end_frame();
        g.begin_frame(t + 99_000_000);
        let once = g.follow("a", Some(90.0), &p).unwrap();
        assert_eq!(g.follow("a", Some(90.0), &p), Some(once));
        g.end_frame();
    }

    #[test]
    fn gauges_rate_helper() {
        let mut g = Gauges::new();
        g.begin_frame(0);
        assert_eq!(g.rate("r", None, fmt_rate), insider_render::format::MISSING);
        assert_eq!(g.rate("r", Some(2048.0), fmt_rate), "2.00 KB/sec");
        g.end_frame();
        g.begin_frame(33_000_000);
        // a jump to 2 MB/s counts through the KB range
        let t = g.rate("r", Some(2.0 * 1024.0 * 1024.0), fmt_rate);
        assert!(t.ends_with("KB/sec") && t != "2.00 KB/sec", "{t}");
        g.end_frame();
        assert!(g.is_moving());
    }
}
