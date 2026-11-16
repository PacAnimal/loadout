//! Speedometer-style readout: a displayed value that counts towards its target.
//!
//! the Summary CPU readout counts up and down instead of jumping. The value follows the
//! target as a critically damped (non-overshooting) first-order lag with a 350 ms time constant,
//! its speed clamped to 1–120 units/s while away from the target, so it passes through the integers
//! it crosses and settles exactly. The integer shown has a dead band: it only changes once the value
//! is more than 0.5 + 0.3 away from it, so jittering input never flickers between neighbours.

/// follow time constant, seconds
pub const TAU_S: f64 = 0.35;
/// fastest count, units per second
pub const MAX_RATE: f64 = 120.0;
/// slowest count while away from the target, units per second
pub const MIN_RATE: f64 = 1.0;
/// margin past the half-way point before the shown integer changes
pub const DEAD_BAND: f64 = 0.3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Odometer {
    shown: f64,
    target: f64,
    int: i64,
}

impl Default for Odometer {
    fn default() -> Self {
        Self::new(0.0)
    }
}

impl Odometer {
    pub fn new(v: f64) -> Self {
        let v = if v.is_finite() { v } else { 0.0 };
        Self {
            shown: v,
            target: v,
            int: round_half_up(v),
        }
    }

    pub fn set_target(&mut self, target: f64) {
        if target.is_finite() {
            self.target = target;
        }
    }

    /// Moves `dt` seconds towards `target`; returns the integer to show.
    pub fn update(&mut self, target: f64, dt: f64) -> u32 {
        self.set_target(target);
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        let d = self.target - self.shown;
        let speed = (d.abs() / TAU_S).clamp(MIN_RATE, MAX_RATE);
        // exact first-order step, but never slower than MIN_RATE or faster than MAX_RATE
        let step = (d.abs() * (1.0 - (-dt / TAU_S).exp())).clamp(MIN_RATE * dt, speed * dt);
        if step >= d.abs() {
            self.shown = self.target;
        } else {
            self.shown += step.copysign(d);
        }
        if (self.shown - self.int as f64).abs() > 0.5 + DEAD_BAND {
            self.int = round_half_up(self.shown);
        }
        // both inside the current integer's dead band: the shown integer cannot change, so settle
        let near = |v: f64| (v - self.int as f64).abs() <= 0.5 + DEAD_BAND;
        if near(self.shown) && near(self.target) {
            self.shown = self.target;
        }
        self.value()
    }

    /// The integer shown (negative values show 0).
    pub fn value(&self) -> u32 {
        u32::try_from(self.int.max(0)).unwrap_or(u32::MAX)
    }

    /// The continuous displayed value.
    pub fn shown(&self) -> f64 {
        self.shown
    }

    /// Still counting towards the target.
    pub fn is_moving(&self) -> bool {
        self.shown != self.target
    }
}

fn round_half_up(v: f64) -> i64 {
    (v + 0.5).floor() as i64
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
}
