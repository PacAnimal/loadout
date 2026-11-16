//! Detail fields per device.

use insider_core::raw::{CoreClass, DiskKind};
use insider_core::{Frame as EngineFrame, State, Value};
use insider_render::format::{self, MISSING};

use super::devices::{self, Device, Kind};
use crate::chrome::format_uptime;
use crate::odometer::Gauges;
use crate::settings::{Settings, ThroughputUnit};

pub type Field = (&'static str, String);

/// Text of a stated value; `None` (row hidden) for `not_supported`.
pub fn show<T>(v: &Value<T>, f: impl FnOnce(&T) -> String) -> Option<String> {
    match &v.state {
        State::Ok => Some(f(&v.value)),
        State::Stale => Some(format!("{} (stale)", f(&v.value))),
        State::NotSupported => None,
        State::NoBaseline | State::NotApplicable => Some(MISSING.to_string()),
        State::AccessDenied => Some("Access denied".into()),
        State::Unavailable => Some("Unavailable".into()),
        State::Error(_) => Some("Error".into()),
    }
}

pub fn or_missing(v: Option<String>) -> String {
    v.unwrap_or_else(|| MISSING.to_string())
}

/// A stated live rate, counting through `gauges` under `key` ([`Gauges::rate`]); other states show as
/// [`show`] does and reset the key.
pub fn live_rate(g: &mut Gauges, key: &str, v: &Value<f64>, fmt: impl FnOnce(f64) -> String) -> Option<String> {
    let live = matches!(v.state, State::Ok | State::Stale).then_some(v.value);
    let text = g.rate(key, live, fmt);
    show(v, |_| text)
}

/// A field of a record that is itself stated: the outer state wins unless it holds a value.
pub fn inner<S, T: Clone + Default>(outer: &Value<S>, f: impl FnOnce(&S) -> &Value<T>) -> Value<T> {
    match &outer.state {
        State::Ok => f(&outer.value).clone(),
        State::Stale => f(&outer.value).clone().into_stale(),
        s => Value::with_state(s.clone()),
    }
}

// clocks report 0 for "not reported"
fn nonzero(v: Value<u64>) -> Value<u64> {
    if v.shown() == Some(0) {
        Value::not_supported()
    } else {
        v
    }
}

pub fn bits(s: &Settings) -> bool {
    s.network_throughput_unit == ThroughputUnit::Bits
}

fn bytes(v: &u64) -> String {
    format::bytes(*v as f64)
}

fn pct(v: &f64) -> String {
    format::percent(*v)
}

fn count<T: ToString>(v: &T) -> String {
    v.to_string()
}

/// `a / b`; hidden only when both are `not_supported`.
fn pair<T>(a: &Value<T>, b: &Value<T>, f: impl Fn(&T) -> String) -> Option<String> {
    let (x, y) = (show(a, &f), show(b, &f));
    if x.is_none() && y.is_none() {
        return None;
    }
    Some(format!("{} / {}", or_missing(x), or_missing(y)))
}

fn sum_shown<'a>(vals: impl Iterator<Item = &'a Value<u64>>) -> Value<u64> {
    let got: Vec<u64> = vals.filter_map(Value::shown).collect();
    if got.is_empty() {
        Value::not_supported()
    } else {
        Value::ok(got.iter().fold(0u64, |a, b| a.saturating_add(*b)))
    }
}

fn push(out: &mut Vec<Field>, label: &'static str, v: Option<String>) {
    if let Some(v) = v {
        out.push((label, v));
    }
}

/// Detail fields; live rates count through `gauges`, keyed by device.
pub fn fields(dev: &Device, fr: &EngineFrame, s: &Settings, gauges: &mut Gauges) -> Vec<Field> {
    let mut r = Rates { gauges, dev };
    match dev.kind {
        Kind::Cpu => cpu(fr),
        Kind::Memory => memory(fr),
        Kind::Disk if dev.combined() => disks_combined(fr, &mut r),
        Kind::Disk => disk(&dev.id, fr, &mut r),
        Kind::Network if dev.combined() => nets_combined(fr, bits(s), &mut r),
        Kind::Network => net(&dev.id, fr, bits(s), &mut r),
    }
}

/// Key of a device's live readout in the gauge store.
pub fn gauge_key(d: &Device, part: &str, side: &str) -> String {
    format!("performance.{}.{part}.{side}", d.key())
}

/// The rate fields of one device, counting through the gauge store.
struct Rates<'a> {
    gauges: &'a mut Gauges,
    dev: &'a Device,
}

impl Rates<'_> {
    fn show(&mut self, name: &str, v: &Value<f64>, network_bits: Option<bool>) -> Option<String> {
        live_rate(self.gauges, &gauge_key(self.dev, "field", name), v, |x| {
            format::rate(x, network_bits)
        })
    }
}

/// Current average clock; per-CPU average when the OS gives no average.
pub fn cpu_speed(fr: &EngineFrame) -> Value<u64> {
    let c = &fr.snapshot.cpu_clock;
    let cur = inner(c, |c| &c.current_hz);
    if cur.state != State::NotSupported {
        return nonzero(cur);
    }
    let Some(clock) = c.shown_ref() else {
        return cur;
    };
    let hz: Vec<u64> = clock
        .per_cpu_hz
        .iter()
        .filter_map(Value::shown)
        .filter(|&h| h > 0)
        .collect();
    if hz.is_empty() {
        return Value::not_supported();
    }
    let avg = hz.iter().fold(0u64, |a, b| a.saturating_add(*b)) / hz.len() as u64;
    if c.state == State::Stale {
        Value::stale(avg)
    } else {
        Value::ok(avg)
    }
}

fn load_text(v: &Value<f64>) -> String {
    or_missing(show(v, |x| format::sensor_value(Some(*x), "").trim_end().to_string()))
}

fn cpu(fr: &EngineFrame) -> Vec<Field> {
    let (s, d) = (&fr.snapshot, &fr.derived);
    let st = &s.cpu_static;
    let mut out = Vec::new();
    push(&mut out, "Utilization", show(&d.cpu.total.utilisation, pct));
    let hz = |v: &u64| format::frequency(*v as f64);
    push(&mut out, "Speed", show(&cpu_speed(fr), hz));
    push(
        &mut out,
        "Base speed",
        show(&nonzero(inner(st, |c| &c.base_clock_hz)), hz),
    );
    push(&mut out, "Processes", show(&d.process_count, count));
    push(&mut out, "Threads", show(&d.thread_count, count));
    push(&mut out, "Up time", show(&d.uptime_s, |v| format_uptime(*v)));
    if devices::hybrid(Some(fr)) {
        let n = |k: CoreClass| d.cpu.classes.iter().filter(|c| **c == k).count();
        let text = format!(
            "{} performance + {} efficiency",
            n(CoreClass::Performance),
            n(CoreClass::Efficiency)
        );
        out.push(("Cores", text));
    }
    push(
        &mut out,
        "Physical cores",
        show(&inner(st, |c| &c.physical_count), count),
    );
    let logical = match s.logical_cpus() {
        Some(n) => Value::ok(n),
        None => Value::with_state(st.state.clone()),
    };
    push(&mut out, "Logical processors", show(&logical, count));
    let l1i = inner(st, |c| &c.caches.l1i);
    let l1d = inner(st, |c| &c.caches.l1d);
    let l1 = match (l1i.shown(), l1d.shown()) {
        (Some(a), Some(b)) => Value::new(a.saturating_add(b), l1i.state.clone().worst(l1d.state.clone())),
        _ => {
            let combined = inner(st, |c| &c.caches.l1);
            if combined.state != State::NotSupported {
                combined
            } else if l1i.state != State::NotSupported {
                l1i
            } else {
                l1d
            }
        }
    };
    push(&mut out, "L1 cache", show(&l1, bytes));
    push(&mut out, "L2 cache", show(&inner(st, |c| &c.caches.l2), bytes));
    push(&mut out, "L3 cache", show(&inner(st, |c| &c.caches.l3), bytes));
    if d.load1.state != State::NotSupported {
        let text = format!(
            "{} / {} / {}",
            load_text(&d.load1),
            load_text(&d.load5),
            load_text(&d.load15)
        );
        out.push(("Load average", text));
    }
    out
}

fn memory(fr: &EngineFrame) -> Vec<Field> {
    let m = &fr.derived.memory;
    let raw = &fr.snapshot.memory;
    let mut out = Vec::new();
    push(&mut out, "In use", show(&m.used, bytes));
    push(&mut out, "Available", show(&m.available, bytes));
    let limit = inner(raw, |r| &r.commit_limit);
    let committed = if limit.state == State::NotSupported {
        show(&m.committed, bytes)
    } else {
        pair(&m.committed, &limit, bytes)
    };
    push(&mut out, "Committed", committed);
    push(&mut out, "Cached", show(&m.cached, bytes));
    push(&mut out, "Compressed", show(&m.compressed, bytes));
    push(&mut out, "Wired", show(&m.wired, bytes));
    push(&mut out, "App memory", show(&m.app, bytes));
    push(&mut out, "Swap used / total", pair(&m.swap_used, &m.swap_total, bytes));
    let level = inner(raw, |r| &r.kernel_level);
    let level_text = |l: &u8| {
        match l {
            0 => "Normal",
            1 => "Warning",
            _ => "Critical",
        }
        .to_string()
    };
    push(&mut out, "Memory pressure", show(&level, level_text));
    out
}

/// Sum of the capacities of the volumes on disk `id`.
fn formatted(fr: &EngineFrame, id: &str) -> Value<u64> {
    let on_disk = fr
        .snapshot
        .volume_records()
        .iter()
        .filter(|v| v.disk_id.shown_ref().is_some_and(|d| d == id));
    sum_shown(on_disk.map(|v| &v.capacity))
}

fn disk(id: &str, fr: &EngineFrame, r: &mut Rates) -> Vec<Field> {
    let mut out = Vec::new();
    if let Some(d) = fr.derived.disks.iter().find(|d| d.id == id) {
        push(&mut out, "Active time", show(&d.active, pct));
        let ms = |v: &f64| format::millis(Some(*v));
        push(&mut out, "Average response time", show(&d.avg_response_ms, ms));
        push(&mut out, "Read speed", r.show("read", &d.read_rate, None));
        push(&mut out, "Write speed", r.show("write", &d.write_rate, None));
    }
    if let Some(r) = fr.snapshot.disk_records().iter().find(|r| r.id == id) {
        push(&mut out, "Capacity", show(&r.capacity, bytes));
        push(&mut out, "Formatted", show(&formatted(fr, id), bytes));
        let yes_no = |b: &bool| if *b { "Yes" } else { "No" }.to_string();
        push(&mut out, "System disk", show(&r.system, yes_no));
        let kind = |k: &DiskKind| {
            match k {
                DiskKind::Ssd => "SSD",
                DiskKind::Hdd => "HDD",
                DiskKind::Unknown => "Unknown",
            }
            .to_string()
        };
        push(&mut out, "Type", show(&r.kind, kind));
    }
    out
}

/// Highest active time over the disks; `None` when no disk reports one.
pub fn max_active(fr: &EngineFrame) -> Option<f64> {
    fr.derived
        .disks
        .iter()
        .filter_map(|d| d.active.shown())
        .reduce(f64::max)
}

fn disks_combined(fr: &EngineFrame, r: &mut Rates) -> Vec<Field> {
    let t = &fr.derived.disk_total;
    let mut out = Vec::new();
    if let Some(a) = max_active(fr) {
        out.push(("Active time (highest)", format::percent(a)));
    }
    push(&mut out, "Read speed", r.show("read", &t.read_rate, None));
    push(&mut out, "Write speed", r.show("write", &t.write_rate, None));
    let caps = sum_shown(fr.snapshot.disk_records().iter().map(|r| &r.capacity));
    push(&mut out, "Capacity", show(&caps, bytes));
    out.push(("Disks", fr.derived.disks.len().to_string()));
    out
}

fn net(name: &str, fr: &EngineFrame, bits: bool, rt: &mut Rates) -> Vec<Field> {
    let mut out = Vec::new();
    if let Some(n) = fr.derived.nets.iter().find(|n| n.name == name) {
        push(&mut out, "Send", rt.show("send", &n.tx_rate, Some(bits)));
        push(&mut out, "Receive", rt.show("receive", &n.rx_rate, Some(bits)));
    }
    let Some(r) = fr.snapshot.net_if_records().iter().find(|r| r.name == name) else {
        return out;
    };
    push(&mut out, "Total sent / received", pair(&r.tx_bytes, &r.rx_bytes, bytes));
    let adapter = show(&r.display_name, String::clone).unwrap_or_else(|| r.name.clone());
    out.push(("Adapter name", adapter));
    let kind = |k: &insider_core::raw::NetKind| devices::net_kind_label(Some(*k)).to_string();
    push(&mut out, "Connection type", show(&r.kind, kind));
    let link = |b: &u64| format::link_speed(*b as f64);
    push(&mut out, "Link speed", show(&r.link_speed_bps, link));
    let addrs = |v: &Vec<String>| {
        if v.is_empty() {
            MISSING.to_string()
        } else {
            v.join(", ")
        }
    };
    push(&mut out, "IPv4", show(&r.ipv4, addrs));
    push(&mut out, "IPv6", show(&r.ipv6, addrs));
    push(&mut out, "Hardware address", show(&r.mac, String::clone));
    let up = |u: &bool| if *u { "Up" } else { "Down" }.to_string();
    push(&mut out, "Operational state", show(&r.up, up));
    out
}

fn nets_combined(fr: &EngineFrame, bits: bool, r: &mut Rates) -> Vec<Field> {
    let t = &fr.derived.net_total;
    let mut out = Vec::new();
    push(&mut out, "Send", r.show("send", &t.tx_rate, Some(bits)));
    push(&mut out, "Receive", r.show("receive", &t.rx_rate, Some(bits)));
    let counted: Vec<_> = fr
        .snapshot
        .net_if_records()
        .iter()
        .filter(|r| fr.derived.nets.iter().any(|n| n.name == r.name))
        .collect();
    let tx = sum_shown(counted.iter().map(|r| &r.tx_bytes));
    let rx = sum_shown(counted.iter().map(|r| &r.rx_bytes));
    push(&mut out, "Total sent / received", pair(&tx, &rx, bytes));
    out.push(("Adapters", fr.derived.nets.len().to_string()));
    out
}
