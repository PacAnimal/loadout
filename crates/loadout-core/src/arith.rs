//! Shared arithmetic: pure functions every reading uses.
//!

use crate::value::{State, Value};

pub const NS_PER_SEC: u64 = 1_000_000_000;

/// Shortest valid delta interval.
pub const MIN_INTERVAL_NS: u64 = 1;
/// Longest valid delta interval (60 s).
pub const MAX_INTERVAL_NS: u64 = 60 * NS_PER_SEC;

/// Process CPU plausibility cut.
pub const CPU_SHARE_PLAUSIBLE_MAX: f64 = 125.0;

/// Smoothing retention per second.
pub const SMOOTHING_RETENTION: f64 = 0.72;

/// Component power above this is dropped.
pub const COMPONENT_POWER_MAX_W: f64 = 1000.0;

/// Valid raw temperature range in °C.
pub const TEMPERATURE_MIN_C: f64 = -30.0;
pub const TEMPERATURE_MAX_C: f64 = 150.0;

/// One timestamped reading of a cumulative counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CounterSample {
    pub timestamp_ns: u64,
    pub count: u64,
}

impl CounterSample {
    pub fn new(timestamp_ns: u64, count: u64) -> Self {
        CounterSample { timestamp_ns, count }
    }
}

/// `Δt` in ns if a delta may be formed: `1 ns ≤ Δt ≤ 60 s`.
pub fn interval_ns(prev_ns: u64, cur_ns: u64) -> Option<u64> {
    let dt = cur_ns.checked_sub(prev_ns)?;
    (MIN_INTERVAL_NS..=MAX_INTERVAL_NS).contains(&dt).then_some(dt)
}

/// Same as [`interval_ns`] for an optional previous timestamp.
pub fn interval_from(prev_ns: Option<u64>, cur_ns: u64) -> Option<u64> {
    interval_ns(prev_ns?, cur_ns)
}

fn finite_or_unavailable(x: f64) -> Value<f64> {
    if x.is_finite() {
        Value::ok(x)
    } else {
        Value::unavailable()
    }
}

/// Rate of a cumulative counter in units per second. Not clamped.
///
/// No previous sample, `Δt` outside the window, or a counter reset (`c₁ < c₀`) → `no_baseline`;
/// the caller keeps `cur` as the new baseline in every case.
pub fn rate(prev: Option<CounterSample>, cur: CounterSample) -> Value<f64> {
    let Some(prev) = prev else {
        return Value::no_baseline();
    };
    let Some(dt) = interval_ns(prev.timestamp_ns, cur.timestamp_ns) else {
        return Value::no_baseline();
    };
    rate_delta(prev.count, cur.count, dt)
}

/// [`rate`] with the interval already known (must be valid per [`interval_ns`]).
pub fn rate_delta(c0: u64, c1: u64, dt_ns: u64) -> Value<f64> {
    if c1 < c0 || !(MIN_INTERVAL_NS..=MAX_INTERVAL_NS).contains(&dt_ns) {
        return Value::no_baseline();
    }
    // multiply before dividing: Δc × 10⁹ / Δt keeps exact results exact
    finite_or_unavailable((c1 - c0) as f64 * NS_PER_SEC as f64 / dt_ns as f64)
}

/// `Δb × 100 / ΔT`, clamped 0..100; `ΔT ≤ 0` or `Δb < 0` → `no_baseline`, not finite → `unavailable`.
pub fn share_pct(delta_busy: f64, delta_total: f64) -> Value<f64> {
    if delta_busy.is_nan() || delta_total.is_nan() {
        return Value::unavailable();
    }
    if delta_total <= 0.0 || delta_busy < 0.0 {
        return Value::no_baseline();
    }
    let pct = delta_busy * 100.0 / delta_total;
    if !pct.is_finite() {
        return Value::unavailable();
    }
    Value::ok(pct.clamp(0.0, 100.0))
}

/// Share-of-time rule on a busy counter over a total-time counter (same unit).
pub fn share_of_counter(b0: u64, b1: u64, t0: u64, t1: u64) -> Value<f64> {
    if b1 < b0 || t1 <= t0 {
        return Value::no_baseline();
    }
    share_pct((b1 - b0) as f64, (t1 - t0) as f64)
}

/// Share-of-time rule on a busy counter in ns over wall time `Δt`, with the validity window.
pub fn share_of_wall(prev: Option<CounterSample>, cur: CounterSample) -> Value<f64> {
    let Some(prev) = prev else {
        return Value::no_baseline();
    };
    let Some(dt) = interval_ns(prev.timestamp_ns, cur.timestamp_ns) else {
        return Value::no_baseline();
    };
    if cur.count < prev.count {
        return Value::no_baseline();
    }
    share_pct((cur.count - prev.count) as f64, dt as f64)
}

/// Power in W from a cumulative energy counter.
///
/// `scale` converts counter units to joules; `range` is the counter's wrap range when known.
/// Not finite or negative → `unavailable`.
pub fn energy_power(prev: Option<CounterSample>, cur: CounterSample, scale: f64, range: Option<u64>) -> Value<f64> {
    let Some(prev) = prev else {
        return Value::no_baseline();
    };
    let Some(dt) = interval_ns(prev.timestamp_ns, cur.timestamp_ns) else {
        return Value::no_baseline();
    };
    let delta = if cur.count >= prev.count {
        cur.count - prev.count
    } else {
        match range {
            Some(r) if r >= prev.count => (r - prev.count).saturating_add(cur.count),
            _ => return Value::no_baseline(),
        }
    };
    let watts = delta as f64 * scale * NS_PER_SEC as f64 / dt as f64;
    if !watts.is_finite() || watts < 0.0 {
        return Value::unavailable();
    }
    Value::ok(watts)
}

/// Component power sanity bound: > 1000 W → `unavailable`.
pub fn component_power(watts: Value<f64>) -> Value<f64> {
    match watts.get() {
        Some(w) if w > COMPONENT_POWER_MAX_W => Value::unavailable(),
        _ => watts,
    }
}

/// Smoothing state for one key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Smoothed {
    pub shown: f64,
    pub timestamp_ns: u64,
}

/// `a = 0.72 ^ Δt_s`; `shown = prev × a + raw × (1 − a)`.
///
/// First value → `raw`; time did not advance → previous shown value kept.
/// Callers apply it only to `ok`, finite raw values (see [`smooth_value`]).
pub fn smooth(prev: Option<Smoothed>, raw: f64, timestamp_ns: u64) -> Smoothed {
    let Some(prev) = prev else {
        return Smoothed {
            shown: raw,
            timestamp_ns,
        };
    };
    if timestamp_ns <= prev.timestamp_ns {
        return prev;
    }
    let dt_s = (timestamp_ns - prev.timestamp_ns) as f64 / NS_PER_SEC as f64;
    let a = SMOOTHING_RETENTION.powf(dt_s);
    Smoothed {
        shown: prev.shown * a + raw * (1.0 - a),
        timestamp_ns,
    }
}

/// Smooths a stated value: only `ok` (or `stale`) finite values update the state.
/// Returns the new state (unchanged when not applied) and the shown value.
pub fn smooth_value(prev: Option<Smoothed>, raw: &Value<f64>, timestamp_ns: u64) -> (Option<Smoothed>, Value<f64>) {
    match raw.shown() {
        Some(x) if x.is_finite() => {
            let next = smooth(prev, x, timestamp_ns);
            (Some(next), Value::new(next.shown, raw.state.clone()))
        }
        _ => (prev, raw.clone()),
    }
}

/// Saturating add.
pub fn sat_add(a: u64, b: u64) -> u64 {
    a.saturating_add(b)
}

/// Saturating product (pages × page size, kB × 1024, sectors × 512).
pub fn sat_mul(a: u64, b: u64) -> u64 {
    a.saturating_mul(b)
}

/// Saturating sum of an iterator.
pub fn sat_sum(values: impl IntoIterator<Item = u64>) -> u64 {
    values.into_iter().fold(0, u64::saturating_add)
}

/// Clock ticks at `hz` to ns, saturating; `hz = 0` → `None`.
pub fn ticks_to_ns(ticks: u64, hz: u64) -> Option<u64> {
    if hz == 0 {
        return None;
    }
    let ns = ticks as u128 * NS_PER_SEC as u128 / hz as u128;
    Some(u64::try_from(ns).unwrap_or(u64::MAX))
}

/// Raw temperature validity in the default range.
pub fn temperature(raw_c: f64) -> Value<f64> {
    temperature_in(raw_c, TEMPERATURE_MIN_C, TEMPERATURE_MAX_C)
}

/// Temperature validity in a provider-narrowed range (inclusive).
pub fn temperature_in(raw_c: f64, min_c: f64, max_c: f64) -> Value<f64> {
    if raw_c.is_finite() && (min_c..=max_c).contains(&raw_c) {
        Value::ok(raw_c)
    } else {
        Value::unavailable()
    }
}

/// Invalid reading with a last valid value → that value as `stale`.
pub fn temperature_or_last(raw_c: f64, last_valid: Option<f64>) -> Value<f64> {
    let v = temperature(raw_c);
    match (v.is_ok(), last_valid) {
        (false, Some(last)) => Value::stale(last),
        _ => v,
    }
}

/// Process CPU share of the whole machine, 0..100.
///
/// `dt_ns` is `None` when there is no previous sample or it is outside the validity window.
pub fn cpu_share(delta_user_ns: i128, delta_kernel_ns: i128, dt_ns: Option<u64>, logical_cpus: u32) -> Value<f64> {
    let Some(dt) = dt_ns.filter(|d| (MIN_INTERVAL_NS..=MAX_INTERVAL_NS).contains(d)) else {
        return Value::no_baseline();
    };
    if logical_cpus < 1 || delta_user_ns < 0 || delta_kernel_ns < 0 {
        return Value::no_baseline();
    }
    let pct = (delta_user_ns + delta_kernel_ns) as f64 * 100.0 / (dt as f64 * logical_cpus as f64);
    if !pct.is_finite() || pct > CPU_SHARE_PLAUSIBLE_MAX {
        return Value::unavailable();
    }
    Value::ok(pct.min(100.0))
}

/// `part × 100 / whole`, clamped 0..100; `whole < 1` or not finite → `unavailable`.
pub fn percent_of(part: f64, whole: f64) -> Value<f64> {
    if !part.is_finite() || !whole.is_finite() || whole < 1.0 {
        return Value::unavailable();
    }
    finite_or_unavailable(part * 100.0 / whole).map(|p| p.clamp(0.0, 100.0))
}

/// Sums the members that have a value (`ok` or `stale`; the total is `stale` if any summed member is).
///
/// Members without a value are ignored. Only when no member has a value does the total take the worst
/// member state, preferring a transient state (`no_baseline`, `unavailable`, …) over `not_supported` /
/// `not_applicable`. No members → `not_supported`.
pub fn sum_values<'a>(values: impl IntoIterator<Item = &'a Value<f64>>) -> Value<f64> {
    let mut total = 0.0;
    let mut summed: Option<State> = None;
    let mut transient: Option<State> = None;
    let mut absent: Option<State> = None;
    for v in values {
        if v.has_value() && v.value.is_finite() {
            total += v.value;
            summed = Some(summed.map_or(v.state.clone(), |s| s.worst(v.state.clone())));
            continue;
        }
        let state = if v.has_value() {
            State::Unavailable
        } else {
            v.state.clone()
        };
        let slot = match state {
            State::NotSupported | State::NotApplicable => &mut absent,
            _ => &mut transient,
        };
        *slot = Some(match slot.take() {
            Some(s) => s.worst(state),
            None => state,
        });
    }
    match (summed, transient, absent) {
        (Some(state), _, _) => Value::new(total, state),
        (None, Some(state), _) | (None, None, Some(state)) => Value::with_state(state),
        (None, None, None) => Value::not_supported(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cs(t: u64, c: u64) -> CounterSample {
        CounterSample::new(t, c)
    }

    #[test]
    fn validity_window_bounds() {
        assert_eq!(interval_ns(100, 100), None);
        assert_eq!(interval_ns(100, 101), Some(1));
        assert_eq!(interval_ns(0, MAX_INTERVAL_NS), Some(MAX_INTERVAL_NS));
        assert_eq!(interval_ns(0, MAX_INTERVAL_NS + 1), None);
        assert_eq!(interval_ns(10, 5), None);
        assert_eq!(interval_from(None, 5), None);
    }

    #[test]
    fn rate_basic() {
        let r = rate(Some(cs(0, 1000)), cs(500_000_000, 2000));
        assert_eq!(r, Value::ok(2000.0));
    }

    #[test]
    fn rate_first_sample_no_baseline() {
        assert_eq!(rate(None, cs(10, 10)).state, State::NoBaseline);
    }

    #[test]
    fn rate_window_edges() {
        assert!(rate(Some(cs(0, 0)), cs(1, 1)).is_ok());
        assert_eq!(rate(Some(cs(0, 0)), cs(1, 1)).value, 1e9);
        assert!(rate(Some(cs(0, 0)), cs(MAX_INTERVAL_NS, 60)).is_ok());
        assert_eq!(
            rate(Some(cs(0, 0)), cs(MAX_INTERVAL_NS + 1, 60)).state,
            State::NoBaseline
        );
        assert_eq!(rate(Some(cs(5, 0)), cs(5, 60)).state, State::NoBaseline);
    }

    #[test]
    fn rate_counter_reset_then_new_baseline() {
        let first = cs(0, 5000);
        let reset = cs(NS_PER_SEC, 100);
        assert_eq!(rate(Some(first), reset).state, State::NoBaseline);
        let next = cs(2 * NS_PER_SEC, 300);
        assert_eq!(rate(Some(reset), next), Value::ok(200.0));
    }

    #[test]
    fn rate_not_clamped_and_zero_ok() {
        assert_eq!(rate(Some(cs(0, 0)), cs(NS_PER_SEC, u64::MAX)).value, u64::MAX as f64);
        assert_eq!(rate(Some(cs(0, 7)), cs(NS_PER_SEC, 7)), Value::ok(0.0));
    }

    #[test]
    fn share_rules() {
        assert_eq!(share_pct(50.0, 200.0), Value::ok(25.0));
        assert_eq!(share_pct(300.0, 200.0), Value::ok(100.0));
        assert_eq!(share_pct(1.0, 0.0).state, State::NoBaseline);
        assert_eq!(share_pct(1.0, -1.0).state, State::NoBaseline);
        assert_eq!(share_pct(-1.0, 10.0).state, State::NoBaseline);
        assert_eq!(share_pct(f64::NAN, 10.0).state, State::Unavailable);
        assert_eq!(share_pct(f64::INFINITY, 10.0).state, State::Unavailable);
        assert_eq!(share_pct(0.0, 10.0), Value::ok(0.0));
    }

    #[test]
    fn share_of_counter_backwards() {
        assert_eq!(share_of_counter(10, 20, 100, 140), Value::ok(25.0));
        assert_eq!(share_of_counter(20, 10, 100, 140).state, State::NoBaseline);
        assert_eq!(share_of_counter(10, 20, 140, 100).state, State::NoBaseline);
        assert_eq!(share_of_counter(10, 20, 100, 100).state, State::NoBaseline);
    }

    #[test]
    fn share_of_wall_clamps_parallel_io() {
        let v = share_of_wall(Some(cs(0, 0)), cs(NS_PER_SEC, 3 * NS_PER_SEC));
        assert_eq!(v, Value::ok(100.0));
        let v = share_of_wall(Some(cs(0, 0)), cs(NS_PER_SEC, NS_PER_SEC / 4));
        assert_eq!(v, Value::ok(25.0));
        assert_eq!(share_of_wall(None, cs(1, 1)).state, State::NoBaseline);
    }

    #[test]
    fn energy_power_rules() {
        let p = energy_power(Some(cs(0, 1000)), cs(NS_PER_SEC / 2, 3000), 0.001, None);
        assert_eq!(p, Value::ok(4.0));
        assert_eq!(energy_power(None, cs(1, 1), 1.0, None).state, State::NoBaseline);
        assert_eq!(
            energy_power(Some(cs(0, 10)), cs(NS_PER_SEC, 5), 1.0, None).state,
            State::NoBaseline
        );
        // wrap: (100 - 90) + 5 = 15 units in 1 s
        let p = energy_power(Some(cs(0, 90)), cs(NS_PER_SEC, 5), 1.0, Some(100));
        assert_eq!(p, Value::ok(15.0));
        assert_eq!(
            energy_power(Some(cs(0, 90)), cs(NS_PER_SEC, 5), 1.0, Some(80)).state,
            State::NoBaseline
        );
        assert_eq!(
            energy_power(Some(cs(0, 0)), cs(NS_PER_SEC, 5), -1.0, None).state,
            State::Unavailable
        );
        assert_eq!(
            energy_power(Some(cs(0, 0)), cs(NS_PER_SEC, 5), f64::NAN, None).state,
            State::Unavailable
        );
    }

    #[test]
    fn component_power_bound() {
        assert_eq!(component_power(Value::ok(1000.0)), Value::ok(1000.0));
        assert_eq!(component_power(Value::ok(1000.5)).state, State::Unavailable);
    }

    #[test]
    fn smoothing_first_value_and_formula() {
        let s0 = smooth(None, 50.0, 0);
        assert_eq!(s0.shown, 50.0);
        let s1 = smooth(Some(s0), 100.0, NS_PER_SEC);
        // a = 0.72 → 50 × 0.72 + 100 × 0.28 = 64
        assert!((s1.shown - 64.0).abs() < 1e-9);
        let s2 = smooth(
            Some(Smoothed {
                shown: 0.0,
                timestamp_ns: 0,
            }),
            100.0,
            2 * NS_PER_SEC,
        );
        assert!((s2.shown - 100.0 * (1.0 - 0.72f64.powi(2))).abs() < 1e-9);
    }

    #[test]
    fn smoothing_time_not_advancing() {
        let s = Smoothed {
            shown: 10.0,
            timestamp_ns: 5,
        };
        assert_eq!(smooth(Some(s), 99.0, 5), s);
        assert_eq!(smooth(Some(s), 99.0, 4), s);
    }

    #[test]
    fn smoothing_skips_non_ok() {
        let s = Smoothed {
            shown: 10.0,
            timestamp_ns: 0,
        };
        let (state, shown) = smooth_value(Some(s), &Value::unavailable(), NS_PER_SEC);
        assert_eq!(state, Some(s));
        assert_eq!(shown.state, State::Unavailable);
        let (state, _) = smooth_value(Some(s), &Value::ok(f64::NAN), NS_PER_SEC);
        assert_eq!(state, Some(s));
        let (state, shown) = smooth_value(None, &Value::ok(30.0), 7);
        assert_eq!(
            state,
            Some(Smoothed {
                shown: 30.0,
                timestamp_ns: 7
            })
        );
        assert_eq!(shown, Value::ok(30.0));
    }

    #[test]
    fn saturation() {
        assert_eq!(sat_add(u64::MAX, 1), u64::MAX);
        assert_eq!(sat_mul(u64::MAX / 2, 4096), u64::MAX);
        assert_eq!(sat_mul(3, 512), 1536);
        assert_eq!(sat_sum([u64::MAX, 5, 6]), u64::MAX);
        assert_eq!(sat_sum([1, 2, 3]), 6);
        assert_eq!(ticks_to_ns(100, 100), Some(NS_PER_SEC));
        assert_eq!(ticks_to_ns(u64::MAX, 1), Some(u64::MAX));
        assert_eq!(ticks_to_ns(1, 0), None);
    }

    #[test]
    fn temperature_range() {
        assert!(temperature(-30.0).is_ok());
        assert!(temperature(150.0).is_ok());
        assert_eq!(temperature(-30.1).state, State::Unavailable);
        assert_eq!(temperature(150.1).state, State::Unavailable);
        assert_eq!(temperature(f64::NAN).state, State::Unavailable);
        assert_eq!(temperature(f64::INFINITY).state, State::Unavailable);
        assert_eq!(temperature_in(5.0, 10.0, 100.0).state, State::Unavailable);
        assert_eq!(temperature_or_last(200.0, Some(42.0)), Value::stale(42.0));
        assert_eq!(temperature_or_last(200.0, None).state, State::Unavailable);
        assert_eq!(temperature_or_last(40.0, Some(42.0)), Value::ok(40.0));
    }

    #[test]
    fn cpu_share_rules() {
        let s = NS_PER_SEC;
        // 1 core-second over 1 s on 4 CPUs = 25 %
        assert_eq!(cpu_share(600_000_000, 400_000_000, Some(s), 4), Value::ok(25.0));
        assert_eq!(cpu_share(0, 0, Some(s), 4), Value::ok(0.0));
        assert_eq!(cpu_share(1, 0, None, 4).state, State::NoBaseline);
        assert_eq!(cpu_share(1, 0, Some(0), 4).state, State::NoBaseline);
        assert_eq!(cpu_share(1, 0, Some(MAX_INTERVAL_NS + 1), 4).state, State::NoBaseline);
        assert_eq!(cpu_share(1, 0, Some(s), 0).state, State::NoBaseline);
        assert_eq!(cpu_share(-1, 0, Some(s), 1).state, State::NoBaseline);
        assert_eq!(cpu_share(0, -1, Some(s), 1).state, State::NoBaseline);
        // 110 % → clamped to 100; 126 % → unavailable; exactly 125 % → 100
        assert_eq!(cpu_share(1_100_000_000, 0, Some(s), 1), Value::ok(100.0));
        assert_eq!(cpu_share(1_250_000_000, 0, Some(s), 1), Value::ok(100.0));
        assert_eq!(cpu_share(1_260_000_000, 0, Some(s), 1).state, State::Unavailable);
    }

    #[test]
    fn percent_of_rules() {
        assert_eq!(percent_of(25.0, 100.0), Value::ok(25.0));
        assert_eq!(percent_of(250.0, 100.0), Value::ok(100.0));
        assert_eq!(percent_of(-5.0, 100.0), Value::ok(0.0));
        assert_eq!(percent_of(1.0, 0.5).state, State::Unavailable);
        assert_eq!(percent_of(f64::NAN, 100.0).state, State::Unavailable);
    }

    #[test]
    fn sum_values_ignores_members_without_value() {
        let a = Value::ok(1.0);
        let b = Value::stale(2.0);
        let nb: Value<f64> = Value::no_baseline();
        let ns: Value<f64> = Value::not_supported();
        let na: Value<f64> = Value::not_applicable();
        let ad: Value<f64> = Value::access_denied();
        assert_eq!(sum_values([&a, &b]), Value::new(3.0, State::Stale));
        // a new device in no_baseline does not punch a gap in the total
        assert_eq!(sum_values([&a, &nb]), Value::ok(1.0));
        // not_supported / not_applicable members are ignored
        assert_eq!(sum_values([&a, &ns, &na]), Value::ok(1.0));
        // no member has a value → worst member state, transient before absent
        assert_eq!(sum_values([&nb, &ns]).state, State::NoBaseline);
        assert_eq!(sum_values([&nb, &ad]).state, State::AccessDenied);
        assert_eq!(sum_values([&ns, &na]).state, State::NotSupported);
        assert_eq!(sum_values([&Value::ok(f64::NAN)]).state, State::Unavailable);
        assert_eq!(sum_values([]).state, State::NotSupported);
    }
}
