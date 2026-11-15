//! History series: one deque of points per graphed reading.
//!

use std::collections::{BTreeMap, VecDeque};

use crate::arith::NS_PER_SEC;
use crate::engine::UpdateSpeed;
use crate::value::Value;

/// Default retention: 10 minutes.
pub const DEFAULT_RETENTION_NS: u64 = 600 * NS_PER_SEC;

/// Retention that covers the widest visible graph span, with headroom.
///
/// Span = `W · max(1, T / P) · m / 4` ns, with `T` the update interval (`normal` when paused),
/// `P = clamp(pixels_per_update, 1, 32)`, and `m = clamp(multiplier, 4, 63)` when compressed, else 4.
/// Headroom: +25 % plus two intervals. The UI sends the result with `Command::SetRetention`.
pub fn required_retention_ns(
    max_width_px: u32,
    speed: UpdateSpeed,
    pixels_per_update: u32,
    multiplier: u32,
    compressed: bool,
) -> u64 {
    let t = u64::try_from(speed.graph_interval().as_nanos()).unwrap_or(u64::MAX);
    let p = u64::from(pixels_per_update.clamp(1, 32));
    let ns_per_pixel = (t / p).max(1);
    let m = if compressed {
        u64::from(multiplier.clamp(4, 63))
    } else {
        4
    };
    let span = u128::from(max_width_px.max(1)) * u128::from(ns_per_pixel) * u128::from(m) / 4;
    let with_headroom = span + span / 4 + 2 * u128::from(t);
    u64::try_from(with_headroom).unwrap_or(u64::MAX)
}

/// One history point. A point with `has_value == false` or `brk == true` ends the current line run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub timestamp_ns: u64,
    pub value: f64,
    pub has_value: bool,
    pub brk: bool,
}

impl Point {
    pub fn value(timestamp_ns: u64, value: f64) -> Self {
        Point {
            timestamp_ns,
            value,
            has_value: true,
            brk: false,
        }
    }

    /// A gap marker: no value, ends the line run.
    pub fn gap(timestamp_ns: u64) -> Self {
        Point {
            timestamp_ns,
            value: 0.0,
            has_value: false,
            brk: true,
        }
    }

    /// True when a line may be drawn through this point.
    pub fn is_drawable(&self) -> bool {
        self.has_value && !self.brk && self.value.is_finite()
    }
}

/// A single series. Points are appended at the back in timestamp order and trimmed from the front.
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    points: VecDeque<Point>,
    retention_ns: u64,
}

impl Series {
    pub fn new(retention_ns: u64) -> Self {
        Series {
            points: VecDeque::new(),
            retention_ns,
        }
    }

    pub fn points(&self) -> &VecDeque<Point> {
        &self.points
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn last(&self) -> Option<&Point> {
        self.points.back()
    }

    pub fn retention_ns(&self) -> u64 {
        self.retention_ns
    }

    pub fn set_retention_ns(&mut self, retention_ns: u64) {
        self.retention_ns = retention_ns;
        if let Some(last) = self.points.back() {
            let now = last.timestamp_ns;
            self.trim(now);
        }
    }

    /// Appends a point and trims. A point not newer than the last one is rejected (returns false).
    pub fn push(&mut self, point: Point) -> bool {
        if self
            .points
            .back()
            .is_some_and(|last| point.timestamp_ns <= last.timestamp_ns)
        {
            return false;
        }
        self.points.push_back(point);
        self.trim(point.timestamp_ns);
        true
    }

    /// Appends a stated value: `ok` / `stale` → value point; any other state → gap point.
    pub fn push_value(&mut self, timestamp_ns: u64, value: &Value<f64>) -> bool {
        match value.shown() {
            Some(v) if v.is_finite() => self.push(Point::value(timestamp_ns, v)),
            _ => self.push(Point {
                timestamp_ns,
                value: 0.0,
                has_value: false,
                brk: false,
            }),
        }
    }

    /// Appends a break unless the series already ends in one.
    pub fn push_break(&mut self, timestamp_ns: u64) -> bool {
        if self.points.back().is_some_and(|p| p.brk) {
            return false;
        }
        self.push(Point::gap(timestamp_ns))
    }

    /// Drops points older than `now − retention` from the front, keeping the newest one of them so the
    /// segment entering at the left edge can still be drawn.
    pub fn trim(&mut self, now_ns: u64) {
        let cutoff = now_ns.saturating_sub(self.retention_ns);
        while self.points.get(1).is_some_and(|p| p.timestamp_ns < cutoff) {
            self.points.pop_front();
        }
    }

    /// Index of the first point with `timestamp_ns ≥ t` (binary search).
    pub fn first_at_or_after(&self, t: u64) -> usize {
        self.points.partition_point(|p| p.timestamp_ns < t)
    }

    /// Highest drawable value in the retained points.
    pub fn peak(&self) -> Option<f64> {
        self.points
            .iter()
            .filter(|p| p.is_drawable())
            .map(|p| p.value)
            .reduce(f64::max)
    }
}

/// All series, keyed by reading name (see [`ids`]).
#[derive(Clone, Debug)]
pub struct History {
    series: BTreeMap<String, Series>,
    retention_ns: u64,
    last_ns: Option<u64>,
}

impl Default for History {
    fn default() -> Self {
        History::new(DEFAULT_RETENTION_NS)
    }
}

impl History {
    pub fn new(retention_ns: u64) -> Self {
        History {
            series: BTreeMap::new(),
            retention_ns,
            last_ns: None,
        }
    }

    pub fn retention_ns(&self) -> u64 {
        self.retention_ns
    }

    pub fn set_retention_ns(&mut self, retention_ns: u64) {
        self.retention_ns = retention_ns;
        for s in self.series.values_mut() {
            s.set_retention_ns(retention_ns);
        }
        self.series.retain(|_, s| !s.is_empty());
    }

    pub fn get(&self, id: &str) -> Option<&Series> {
        self.series.get(id)
    }

    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.series.keys().map(String::as_str)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Series)> {
        self.series.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn len(&self) -> usize {
        self.series.len()
    }

    pub fn is_empty(&self) -> bool {
        self.series.is_empty()
    }

    /// Timestamp of the newest recorded frame.
    pub fn last_timestamp_ns(&self) -> Option<u64> {
        self.last_ns
    }

    /// Records one sample frame: one point per given series. Existing series missing from the frame
    /// (device gone, call failed) get a break; such a series is removed once none of its retained
    /// points has a value. A frame not newer than the previous one is ignored.
    pub fn record<I, S>(&mut self, timestamp_ns: u64, values: I)
    where
        I: IntoIterator<Item = (S, Value<f64>)>,
        S: Into<String>,
    {
        if self.last_ns.is_some_and(|last| timestamp_ns <= last) {
            return;
        }
        self.last_ns = Some(timestamp_ns);
        let mut touched = std::collections::BTreeSet::new();
        for (id, value) in values {
            let id = id.into();
            let retention = self.retention_ns;
            self.series
                .entry(id.clone())
                .or_insert_with(|| Series::new(retention))
                .push_value(timestamp_ns, &value);
            touched.insert(id);
        }
        for (id, s) in self.series.iter_mut() {
            if !touched.contains(id) {
                s.push_break(timestamp_ns);
                s.trim(timestamp_ns);
            }
        }
        self.series
            .retain(|id, s| touched.contains(id) || s.points.iter().any(|p| p.has_value));
    }

    pub fn clear(&mut self) {
        self.series.clear();
        self.last_ns = None;
    }
}

/// Series ids.
pub mod ids {
    pub const CPU_TOTAL_UTILISATION: &str = "cpu.total.utilisation";
    pub const CPU_TOTAL_KERNEL: &str = "cpu.total.kernel";
    pub const MEM_USED_PCT: &str = "mem.used_pct";
    pub const MEM_USED: &str = "mem.used";
    pub const DISK_TOTAL_READ_RATE: &str = "disk.total.read_rate";
    pub const DISK_TOTAL_WRITE_RATE: &str = "disk.total.write_rate";
    pub const NET_TOTAL_RX_RATE: &str = "net.total.rx_rate";
    pub const NET_TOTAL_TX_RATE: &str = "net.total.tx_rate";

    pub fn cpu_utilisation(i: usize) -> String {
        format!("cpu[{i}].utilisation")
    }

    pub fn cpu_kernel(i: usize) -> String {
        format!("cpu[{i}].kernel")
    }

    pub fn disk_read_rate(d: &str) -> String {
        format!("disk[{d}].read_rate")
    }

    pub fn disk_write_rate(d: &str) -> String {
        format!("disk[{d}].write_rate")
    }

    /// `disk[d].active` (%).
    pub fn disk_active(d: &str) -> String {
        format!("disk[{d}].active")
    }

    pub fn net_rx_rate(iface: &str) -> String {
        format!("net[{iface}].rx_rate")
    }

    pub fn net_tx_rate(iface: &str) -> String {
        format!("net[{iface}].tx_rate")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;

    #[test]
    fn series_trims_from_front_by_span() {
        let mut s = Series::new(10);
        for t in [1, 5, 10, 15, 20] {
            assert!(s.push(Point::value(t, t as f64)));
        }
        // cutoff = 20 − 10 = 10: point 1 dropped, point 5 kept as the one point before the cutoff
        let ts: Vec<u64> = s.points().iter().map(|p| p.timestamp_ns).collect();
        assert_eq!(ts, vec![5, 10, 15, 20]);
    }

    #[test]
    fn trim_keeps_one_point_before_cutoff() {
        let mut s = Series::new(10);
        s.push(Point::value(0, 1.0));
        s.push(Point::value(100, 2.0));
        // cutoff 90: nothing is older than the point before it, both kept
        assert_eq!(s.len(), 2);
        s.trim(1000);
        assert_eq!(s.len(), 1);
        assert_eq!(s.points()[0].timestamp_ns, 100);
    }

    #[test]
    fn required_retention_formula() {
        use crate::engine::UpdateSpeed;
        // W = 400, T = 1 s, P = 2 → nsPerPixel 0.5 s, S = 200 s; compressed m = 15 → 750 s shown
        let r = required_retention_ns(400, UpdateSpeed::Normal, 2, 15, true);
        assert!(r >= 750 * NS_PER_SEC);
        assert!(r <= 1000 * NS_PER_SEC);
        // not compressed: m = 4 → 200 s
        let r = required_retention_ns(400, UpdateSpeed::Normal, 2, 15, false);
        assert!((200 * NS_PER_SEC..300 * NS_PER_SEC).contains(&r));
        // paused uses the normal interval; multiplier clamped to 63
        assert_eq!(
            required_retention_ns(400, UpdateSpeed::Paused, 2, 99, true),
            required_retention_ns(400, UpdateSpeed::Normal, 2, 63, true)
        );
        // nsPerPixel ≥ 1 and width 0 still yields a positive span
        assert!(required_retention_ns(0, UpdateSpeed::High, 32, 4, false) > 0);
    }

    #[test]
    fn series_rejects_non_monotonic() {
        let mut s = Series::new(100);
        assert!(s.push(Point::value(5, 1.0)));
        assert!(!s.push(Point::value(5, 2.0)));
        assert!(!s.push(Point::value(4, 2.0)));
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn push_value_maps_states() {
        let mut s = Series::new(100);
        s.push_value(1, &Value::ok(1.0));
        s.push_value(2, &Value::stale(2.0));
        s.push_value(3, &Value::no_baseline());
        s.push_value(4, &Value::ok(f64::NAN));
        let p = s.points();
        assert!(p[0].is_drawable() && p[1].is_drawable());
        assert!(!p[2].has_value && !p[2].is_drawable());
        assert!(!p[3].has_value);
    }

    #[test]
    fn break_not_duplicated() {
        let mut s = Series::new(100);
        s.push(Point::value(1, 1.0));
        assert!(s.push_break(2));
        assert!(!s.push_break(3));
        assert!(s.points()[1].brk);
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn binary_search_and_peak() {
        let mut s = Series::new(100);
        for t in [10, 20, 30] {
            s.push(Point::value(t, t as f64));
        }
        s.push_break(40);
        assert_eq!(s.first_at_or_after(0), 0);
        assert_eq!(s.first_at_or_after(20), 1);
        assert_eq!(s.first_at_or_after(21), 2);
        assert_eq!(s.first_at_or_after(99), 4);
        assert_eq!(s.peak(), Some(30.0));
    }

    #[test]
    fn history_breaks_missing_series_and_drops_dead_ones() {
        let mut h = History::new(10);
        h.record(1, [("a", Value::ok(1.0)), ("b", Value::ok(2.0))]);
        h.record(2, [("a", Value::ok(1.5))]);
        let b = h.get("b").unwrap();
        assert!(b.last().unwrap().brk);
        h.record(3, [("a", Value::ok(1.5))]);
        assert_eq!(h.get("b").unwrap().len(), 2);
        // b's value point (t=1) is the one kept before the cutoff until its break (t=2) ages out too
        h.record(12, [("a", Value::ok(1.0))]);
        assert!(h.get("b").is_some());
        h.record(13, [("a", Value::ok(1.0))]);
        assert!(h.get("b").is_none());
        assert!(h.get("a").is_some());
    }

    #[test]
    fn history_ignores_old_frames() {
        let mut h = History::new(100);
        h.record(5, [("a", Value::ok(1.0))]);
        h.record(5, [("a", Value::ok(2.0))]);
        assert_eq!(h.get("a").unwrap().len(), 1);
    }

    #[test]
    fn retention_shrink_trims() {
        let mut h = History::new(100);
        for t in 1..=10 {
            h.record(t * 10, [("a", Value::ok(t as f64))]);
        }
        h.set_retention_ns(20);
        // cutoff 80: 80, 90, 100 plus the one point before it (70)
        assert_eq!(h.get("a").unwrap().len(), 4);
    }

    #[test]
    fn id_format() {
        assert_eq!(ids::cpu_utilisation(3), "cpu[3].utilisation");
        assert_eq!(ids::net_rx_rate("en0"), "net[en0].rx_rate");
        assert_eq!(ids::disk_active("disk0"), "disk[disk0].active");
    }
}
