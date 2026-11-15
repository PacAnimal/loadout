//! Derived values computed from consecutive snapshots: utilisation, rates, scales, process metrics.
//!

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::arith::{self, CounterSample, Smoothed};
use crate::history::ids;
use crate::processes::{self, EXITED_RETENTION_NS, ProcKey, TOP_N};
use crate::raw::{CoreClass, CpuTime, DiskRecord, NetIfRecord, ProcStatus, ProcessRecord};
use crate::snapshot::Snapshot;
use crate::value::{State, Value};

/// Network meter scale floor in B/s.
pub const NET_SCALE_FLOOR: f64 = 65_536.0;
/// Disk meter scale floor in B/s: the network rule applied to disks.
pub const DISK_SCALE_FLOOR: f64 = 65_536.0;

/// Settings that change derivation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeriveOptions {
    /// `perCoreCpuStatistics`: process CPU × n (100 % = one full core).
    pub per_core_cpu: bool,
    /// `smoothProcessCPU` (default true).
    pub smooth_process_cpu: bool,
    /// Network meter "Fixed full-capacity scale": link speed ÷ 8.
    pub fixed_net_scale: bool,
    /// PID excluded from top-N lists (own PID unless `showSelfInReports`).
    pub hide_pid: Option<u32>,
}

impl Default for DeriveOptions {
    fn default() -> Self {
        DeriveOptions {
            per_core_cpu: false,
            smooth_process_cpu: true,
            fixed_net_scale: false,
            hide_pid: None,
        }
    }
}

/// Utilisation of one logical CPU or the aggregate, %.
#[derive(Clone, Debug, PartialEq)]
pub struct CpuUtil {
    pub utilisation: Value<f64>,
    /// Clamped to ≤ utilisation.
    pub kernel: Value<f64>,
    /// Utilisation − kernel.
    pub user: Value<f64>,
}

impl CpuUtil {
    fn with_state(state: State) -> Self {
        CpuUtil {
            utilisation: Value::with_state(state.clone()),
            kernel: Value::with_state(state.clone()),
            user: Value::with_state(state),
        }
    }

    fn from_shares(utilisation: Value<f64>, kernel: Value<f64>) -> Self {
        let kernel = match (utilisation.get(), kernel.get()) {
            (Some(u), Some(k)) => Value::ok(k.min(u)),
            _ => kernel,
        };
        let user = match (utilisation.get(), kernel.get()) {
            (Some(u), Some(k)) => Value::ok((u - k).max(0.0)),
            _ => Value::with_state(utilisation.state.clone().worst(kernel.state.clone())),
        };
        CpuUtil {
            utilisation,
            kernel,
            user,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CpuDerived {
    /// Aggregate; in per-core mode (`perCoreCpuStatistics`) scaled × `logical_count` (0..100 × n).
    pub total: CpuUtil,
    /// Per logical CPU, always 0..100.
    pub per_cpu: Vec<CpuUtil>,
    /// Logical CPU count used for divisions, ≥ 1.
    pub logical_count: u32,
    /// Core class per CPU after the shared rule.
    pub classes: Vec<CoreClass>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemoryDerived {
    pub total: Value<u64>,
    pub available: Value<u64>,
    pub used: Value<u64>,
    pub used_pct: Value<f64>,
    /// Capped at total.
    pub app: Value<u64>,
    pub cached: Value<u64>,
    pub wired: Value<u64>,
    /// Capped at used.
    pub compressed: Value<u64>,
    pub footprint_pct: Value<f64>,
    /// The fields below are capped at total.
    pub buffers: Value<u64>,
    pub shared: Value<u64>,
    pub slab: Value<u64>,
    pub committed: Value<u64>,
    pub swap_used: Value<u64>,
    pub swap_total: Value<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiskDerived {
    pub id: String,
    pub read_rate: Value<f64>,
    pub write_rate: Value<f64>,
    /// Active time %.
    pub active: Value<f64>,
    /// ms per op; 0 with no I/O.
    pub avg_response_ms: Value<f64>,
    /// Meter full scale, B/s.
    pub scale: f64,
}

/// Combined row: sums over devices.
#[derive(Clone, Debug, PartialEq)]
pub struct DiskTotals {
    pub read_rate: Value<f64>,
    pub write_rate: Value<f64>,
    pub scale: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VolumeDerived {
    pub id: String,
    pub used_pct: Value<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NetDerived {
    pub name: String,
    pub rx_rate: Value<f64>,
    pub tx_rate: Value<f64>,
    /// Link utilisation %.
    pub utilisation: Value<f64>,
    /// Meter full scale, B/s.
    pub scale: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NetTotals {
    pub rx_rate: Value<f64>,
    pub tx_rate: Value<f64>,
    pub utilisation: Value<f64>,
    pub scale: f64,
}

/// Derived per-process values, aligned with the snapshot's process records.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcMetrics {
    pub key: ProcKey,
    /// Share of the machine 0..100 (× n in per-core mode).
    pub cpu: Value<f64>,
    /// Sort / display CPU; equals `cpu` when smoothing is off.
    pub cpu_smoothed: Value<f64>,
    /// User + kernel, saturating.
    pub cpu_time_ns: Value<u64>,
    pub disk_read_rate: Value<f64>,
    pub disk_write_rate: Value<f64>,
    /// Negative raw counts → 0.
    pub threads: Value<u64>,
    /// First seen this tick (row glow).
    pub new: bool,
}

impl ProcMetrics {
    /// All rates `no_baseline`.
    pub fn empty(key: ProcKey) -> Self {
        ProcMetrics {
            key,
            cpu: Value::no_baseline(),
            cpu_smoothed: Value::no_baseline(),
            cpu_time_ns: Value::no_baseline(),
            disk_read_rate: Value::no_baseline(),
            disk_write_rate: Value::no_baseline(),
            threads: Value::no_baseline(),
            new: false,
        }
    }
}

/// A process gone from the table, kept 5 s as "Exited".
#[derive(Clone, Debug, PartialEq)]
pub struct ExitedProc {
    pub record: ProcessRecord,
    pub metrics: ProcMetrics,
    pub exited_at_ns: u64,
}

/// All values derived for one snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct Derived {
    pub generation: u64,
    pub timestamp_ns: u64,
    pub cpu: CpuDerived,
    pub memory: MemoryDerived,
    pub load1: Value<f64>,
    pub load5: Value<f64>,
    pub load15: Value<f64>,
    pub disks: Vec<DiskDerived>,
    pub disk_total: DiskTotals,
    pub volumes: Vec<VolumeDerived>,
    /// Free share of the boot volume.
    pub boot_free_pct: Value<f64>,
    /// Non-loopback interfaces.
    pub nets: Vec<NetDerived>,
    pub net_total: NetTotals,
    /// Same order as `snapshot.process_records()`.
    pub processes: Vec<ProcMetrics>,
    pub exited: Vec<ExitedProc>,
    /// Top 15 by shown CPU, `(key, %)`.
    pub top_cpu: Vec<(ProcKey, f64)>,
    /// Top 15 by memory, `(key, bytes)`.
    pub top_mem: Vec<(ProcKey, f64)>,
    pub process_count: Value<u64>,
    pub thread_count: Value<u64>,
    pub handle_count: Value<u64>,
    pub uptime_s: Value<u64>,
}

impl Derived {
    /// One `(series id, value)` per graphed reading, for [`crate::history::History::record`].
    pub fn history_values(&self) -> Vec<(String, Value<f64>)> {
        let mut out = vec![
            (
                ids::CPU_TOTAL_UTILISATION.to_string(),
                self.cpu.total.utilisation.clone(),
            ),
            (ids::CPU_TOTAL_KERNEL.to_string(), self.cpu.total.kernel.clone()),
            (ids::MEM_USED_PCT.to_string(), self.memory.used_pct.clone()),
            (ids::MEM_USED.to_string(), self.memory.used.clone().map(|b| b as f64)),
            (ids::DISK_TOTAL_READ_RATE.to_string(), self.disk_total.read_rate.clone()),
            (
                ids::DISK_TOTAL_WRITE_RATE.to_string(),
                self.disk_total.write_rate.clone(),
            ),
            (ids::NET_TOTAL_RX_RATE.to_string(), self.net_total.rx_rate.clone()),
            (ids::NET_TOTAL_TX_RATE.to_string(), self.net_total.tx_rate.clone()),
        ];
        for (i, c) in self.cpu.per_cpu.iter().enumerate() {
            out.push((ids::cpu_utilisation(i), c.utilisation.clone()));
            out.push((ids::cpu_kernel(i), c.kernel.clone()));
        }
        for d in &self.disks {
            out.push((ids::disk_read_rate(&d.id), d.read_rate.clone()));
            out.push((ids::disk_write_rate(&d.id), d.write_rate.clone()));
            out.push((ids::disk_active(&d.id), d.active.clone()));
        }
        for n in &self.nets {
            out.push((ids::net_rx_rate(&n.name), n.rx_rate.clone()));
            out.push((ids::net_tx_rate(&n.name), n.tx_rate.clone()));
        }
        out
    }

    pub fn process(&self, key: &ProcKey) -> Option<&ProcMetrics> {
        self.processes
            .iter()
            .find(|m| m.key == *key)
            .or_else(|| self.exited.iter().map(|e| &e.metrics).find(|m| m.key == *key))
    }
}

/// Maps raw per-CPU class hints to core classes: highest → performance, lowest → efficiency, middle →
/// none; one distinct value or any CPU without a value → all none.
pub fn core_classes(hints: &[Value<i64>]) -> Vec<CoreClass> {
    let values: Option<Vec<i64>> = hints.iter().map(Value::get).collect();
    let Some(values) = values.filter(|v| !v.is_empty()) else {
        return vec![CoreClass::None; hints.len()];
    };
    let (lo, hi) = (*values.iter().min().unwrap_or(&0), *values.iter().max().unwrap_or(&0));
    if lo == hi {
        return vec![CoreClass::None; hints.len()];
    }
    values
        .iter()
        .map(|&v| match v {
            v if v == hi => CoreClass::Performance,
            v if v == lo => CoreClass::Efficiency,
            _ => CoreClass::None,
        })
        .collect()
}

/// Load average validity: finite and ≥ 0.
pub fn load_value(v: &Value<f64>) -> Value<f64> {
    match v.shown() {
        Some(x) if !(x.is_finite() && x >= 0.0) => Value::unavailable(),
        _ => v.clone(),
    }
}

/// Meter scale update: `max(floor, previous, current)`; only grows while the device exists.
///
/// A "device peak" term (highest retained rate) never exceeds a scale that already took every
/// past rate, so it is subsumed.
pub fn meter_scale(floor: f64, prev: Option<f64>, current: &Value<f64>) -> f64 {
    let cur = current.shown().filter(|x| x.is_finite()).unwrap_or(0.0);
    floor.max(prev.unwrap_or(floor)).max(cur)
}

/// Link utilisation %: `(rx + tx) × 8 / link_speed × 100`, clamped.
pub fn link_utilisation(rx: f64, tx: f64, link_speed_bps: f64) -> Value<f64> {
    let valid = rx.is_finite() && rx >= 0.0 && tx.is_finite() && tx >= 0.0;
    if !valid || !link_speed_bps.is_finite() || link_speed_bps <= 0.0 {
        return Value::unavailable();
    }
    let pct = (rx + tx) * 8.0 * 100.0 / link_speed_bps;
    if pct.is_finite() {
        Value::ok(pct.clamp(0.0, 100.0))
    } else {
        Value::unavailable()
    }
}

/// Stateful deriver: owns per-category baselines, smoothing state, meter scales and exited rows.
/// Feed it every published snapshot in order.
#[derive(Debug, Default)]
pub struct Deriver {
    opts: DeriveOptions,
    // baselines: the last snapshot in which each category was `ok`
    prev_cpu: Option<Arc<Snapshot>>,
    prev_disks: Option<Arc<Snapshot>>,
    prev_nets: Option<Arc<Snapshot>>,
    prev_procs: Option<Arc<Snapshot>>,
    smoothing: HashMap<ProcKey, Smoothed>,
    disk_scales: HashMap<String, f64>,
    net_scales: HashMap<String, f64>,
    disk_total_scale: Option<f64>,
    net_total_scale: Option<f64>,
    exited: Vec<ExitedProc>,
    last: Option<Arc<Derived>>,
}

impl Deriver {
    pub fn new(opts: DeriveOptions) -> Self {
        Deriver {
            opts,
            ..Deriver::default()
        }
    }

    pub fn options(&self) -> DeriveOptions {
        self.opts
    }

    pub fn set_options(&mut self, opts: DeriveOptions) {
        self.opts = opts;
    }

    /// The last result.
    pub fn last(&self) -> Option<&Derived> {
        self.last.as_deref()
    }

    /// Derives values for `cur` against the stored baselines, then makes `cur` the new baseline.
    /// Returns an owned copy; [`Deriver::update_shared`] avoids the copy.
    pub fn update(&mut self, cur: &Arc<Snapshot>) -> Derived {
        (*self.update_shared(cur)).clone()
    }

    /// Same as [`Deriver::update`], returning the shared result the deriver keeps as its last value.
    pub fn update_shared(&mut self, cur: &Arc<Snapshot>) -> Arc<Derived> {
        let t = cur.timestamp_ns;
        let last = self.last.take();
        let last = last.as_deref();
        let logical = cur.logical_cpus().unwrap_or(0);

        let cpu = match cur.cpu_times.state {
            State::Ok => {
                let out = derive_cpu(self.prev_cpu.as_deref(), cur, logical);
                self.prev_cpu = Some(Arc::clone(cur));
                if self.opts.per_core_cpu {
                    per_core_total(out)
                } else {
                    out
                }
            }
            // already scaled when it was derived
            State::Stale => match last {
                Some(l) => stale_cpu(&l.cpu),
                None => empty_cpu(State::Stale, logical, cur),
            },
            ref s => {
                self.prev_cpu = None;
                empty_cpu(s.clone(), logical, cur)
            }
        };

        let (disks, disk_total) = self.derive_disks(cur, last);
        let (nets, net_total) = self.derive_nets(cur, last);
        let (procs, exited) = self.derive_processes(cur, last, logical);

        let (volumes, boot_free_pct) = derive_volumes(cur);
        let memory = derive_memory(cur);
        let load = cur.load.shown_ref();
        let load_of = |f: fn(&crate::raw::Load) -> &Value<f64>| match load {
            Some(l) => load_value(f(l)),
            None => Value::with_state(cur.load.state.clone()),
        };

        let records = cur.process_records();
        let visible = |pid: u32| Some(pid) != self.opts.hide_pid;
        let top_cpu = processes::top_n(
            procs
                .iter()
                .zip(records)
                .filter(|(_, r)| visible(r.pid))
                .map(|(m, _)| (m.key, m.cpu_smoothed.clone())),
            TOP_N,
        );
        let top_mem = processes::top_n(
            records
                .iter()
                .filter(|r| visible(r.pid))
                .map(|r| (ProcKey::of(r), r.mem.clone().map(|b| b as f64))),
            TOP_N,
        );
        let table_state = cur.processes.state.clone();
        let (process_count, thread_count, handle_count) = if cur.processes.has_value() {
            let threads = arith::sat_sum(procs.iter().filter_map(|m| m.threads.shown()));
            let handles = arith::sat_sum(records.iter().filter_map(|r| r.handles.shown()));
            let any_handles = records.iter().any(|r| r.handles.has_value());
            (
                Value::new(records.len() as u64, table_state.clone()),
                Value::new(threads, table_state.clone()),
                if any_handles {
                    Value::new(handles, table_state)
                } else {
                    Value::not_supported()
                },
            )
        } else {
            (
                Value::with_state(table_state.clone()),
                Value::with_state(table_state.clone()),
                Value::with_state(table_state),
            )
        };
        let uptime_s = match cur.system.shown_ref() {
            Some(s) => s.uptime_s.clone(),
            None => Value::with_state(cur.system.state.clone()),
        };

        let derived = Derived {
            generation: cur.generation,
            timestamp_ns: t,
            cpu,
            memory,
            load1: load_of(|l| &l.load1),
            load5: load_of(|l| &l.load5),
            load15: load_of(|l| &l.load15),
            disks,
            disk_total,
            volumes,
            boot_free_pct,
            nets,
            net_total,
            processes: procs,
            exited,
            top_cpu,
            top_mem,
            process_count,
            thread_count,
            handle_count,
            uptime_s,
        };
        let derived = Arc::new(derived);
        self.last = Some(Arc::clone(&derived));
        derived
    }

    fn derive_disks(&mut self, cur: &Arc<Snapshot>, last: Option<&Derived>) -> (Vec<DiskDerived>, DiskTotals) {
        let disks: Vec<DiskDerived> = match cur.disks.state {
            State::Ok => {
                let prev = self.prev_disks.as_deref();
                let prev_map: HashMap<&str, &DiskRecord> = prev
                    .map(|p| p.disk_records().iter().map(|d| (d.id.as_str(), d)).collect())
                    .unwrap_or_default();
                let prev_t = prev.map(|p| p.timestamp_ns);
                let out = cur
                    .disk_records()
                    .iter()
                    .map(|d| disk_rates(prev_map.get(d.id.as_str()).copied(), prev_t, d, cur.timestamp_ns))
                    .collect();
                self.prev_disks = Some(Arc::clone(cur));
                out
            }
            State::Stale => last
                .map(|l| l.disks.iter().map(stale_disk).collect())
                .unwrap_or_default(),
            _ => {
                self.prev_disks = None;
                Vec::new()
            }
        };
        // scales; devices that disappear start again at the floor
        let present: HashSet<&str> = disks.iter().map(|d| d.id.as_str()).collect();
        self.disk_scales.retain(|k, _| present.contains(k.as_str()));
        let disks: Vec<DiskDerived> = disks
            .into_iter()
            .map(|mut d| {
                let cur_rate = max_rate(&d.read_rate, &d.write_rate);
                d.scale = meter_scale(DISK_SCALE_FLOOR, self.disk_scales.get(&d.id).copied(), &cur_rate);
                self.disk_scales.insert(d.id.clone(), d.scale);
                d
            })
            .collect();
        let read_rate = combined(&disks, cur.disks.state.clone(), |d| &d.read_rate);
        let write_rate = combined(&disks, cur.disks.state.clone(), |d| &d.write_rate);
        let scale = meter_scale(
            DISK_SCALE_FLOOR,
            self.disk_total_scale,
            &max_rate(&read_rate, &write_rate),
        );
        self.disk_total_scale = Some(scale);
        (
            disks,
            DiskTotals {
                read_rate,
                write_rate,
                scale,
            },
        )
    }

    fn derive_nets(&mut self, cur: &Arc<Snapshot>, last: Option<&Derived>) -> (Vec<NetDerived>, NetTotals) {
        // loopback and interfaces reported down are not counted; an unknown up state counts
        let counted = |n: &&NetIfRecord| !n.is_loopback() && n.up.shown() != Some(false);
        let nets: Vec<NetDerived> = match cur.net_ifs.state {
            State::Ok => {
                let prev = self.prev_nets.as_deref();
                let prev_map: HashMap<&str, &NetIfRecord> = prev
                    .map(|p| p.net_if_records().iter().map(|n| (n.name.as_str(), n)).collect())
                    .unwrap_or_default();
                let prev_t = prev.map(|p| p.timestamp_ns);
                let out = cur
                    .net_if_records()
                    .iter()
                    .filter(counted)
                    .map(|n| net_rates(prev_map.get(n.name.as_str()).copied(), prev_t, n, cur.timestamp_ns))
                    .collect();
                self.prev_nets = Some(Arc::clone(cur));
                out
            }
            State::Stale => last.map(|l| l.nets.iter().map(stale_net).collect()).unwrap_or_default(),
            _ => {
                self.prev_nets = None;
                Vec::new()
            }
        };
        let links: HashMap<&str, &Value<u64>> = cur
            .net_if_records()
            .iter()
            .map(|n| (n.name.as_str(), &n.link_speed_bps))
            .collect();
        let present: HashSet<&str> = nets.iter().map(|n| n.name.as_str()).collect();
        self.net_scales.retain(|k, _| present.contains(k.as_str()));
        let fixed = self.opts.fixed_net_scale;
        let nets: Vec<NetDerived> = nets
            .into_iter()
            .map(|mut n| {
                let fixed_scale = links
                    .get(n.name.as_str())
                    .and_then(|l| l.shown())
                    .filter(|&b| fixed && b > 0);
                n.scale = match fixed_scale {
                    Some(bps) => bps as f64 / 8.0,
                    None => {
                        let cur_rate = max_rate(&n.rx_rate, &n.tx_rate);
                        let s = meter_scale(NET_SCALE_FLOOR, self.net_scales.get(&n.name).copied(), &cur_rate);
                        self.net_scales.insert(n.name.clone(), s);
                        s
                    }
                };
                n
            })
            .collect();
        let rx_rate = combined(&nets, cur.net_ifs.state.clone(), |n| &n.rx_rate);
        let tx_rate = combined(&nets, cur.net_ifs.state.clone(), |n| &n.tx_rate);
        // combined utilisation: Σ rx, Σ tx over Σ link speed of members with ok/stale rates; with no such
        // member, the worst member state.
        let mut sum = (0.0, 0.0, 0.0);
        let mut link_total = 0.0;
        let mut state = State::Ok;
        let mut missing: Option<State> = None;
        for n in &nets {
            let Some(l) = links.get(n.name.as_str()).and_then(|l| l.shown()).filter(|&b| b > 0) else {
                continue;
            };
            link_total += l as f64;
            match (n.rx_rate.shown(), n.tx_rate.shown()) {
                (Some(rx), Some(tx)) => {
                    sum = (sum.0 + rx, sum.1 + tx, sum.2 + l as f64);
                    state = state.worst(n.rx_rate.state.clone()).worst(n.tx_rate.state.clone());
                }
                _ => {
                    let s = n.rx_rate.state.clone().worst(n.tx_rate.state.clone());
                    missing = Some(missing.map_or(s.clone(), |m| m.worst(s)));
                }
            }
        }
        let utilisation = if sum.2 > 0.0 {
            let u = link_utilisation(sum.0, sum.1, sum.2);
            if u.is_ok() { Value::new(u.value, state) } else { u }
        } else {
            Value::with_state(missing.unwrap_or(State::NotSupported))
        };
        // the fixed scale depends only on link speeds, so it holds on the first tick too
        let total_scale = match fixed.then_some(link_total).filter(|&l| l > 0.0) {
            Some(l) => l / 8.0,
            None => {
                let s = meter_scale(NET_SCALE_FLOOR, self.net_total_scale, &max_rate(&rx_rate, &tx_rate));
                self.net_total_scale = Some(s);
                s
            }
        };
        (
            nets,
            NetTotals {
                rx_rate,
                tx_rate,
                utilisation,
                scale: total_scale,
            },
        )
    }

    fn derive_processes(
        &mut self,
        cur: &Arc<Snapshot>,
        last: Option<&Derived>,
        logical: u32,
    ) -> (Vec<ProcMetrics>, Vec<ExitedProc>) {
        let t = cur.timestamp_ns;
        let state = cur.processes.state.clone();
        let mut exited: Vec<ExitedProc> = self
            .exited
            .drain(..)
            .filter(|e| t.saturating_sub(e.exited_at_ns) < EXITED_RETENTION_NS)
            .collect();
        let metrics = match state {
            State::Ok => {
                let prev_snap = self.prev_procs.take();
                let prev = prev_snap.as_deref();
                let prev_t = prev.map(|p| p.timestamp_ns);
                let prev_map: HashMap<ProcKey, &ProcessRecord> = prev
                    .map(|p| p.process_records().iter().map(|r| (ProcKey::of(r), r)).collect())
                    .unwrap_or_default();
                let records = cur.process_records();
                // with no baseline table (first tick, after a failure) nothing counts as newly seen
                let has_baseline = prev.is_some();
                let metrics: Vec<ProcMetrics> = records
                    .iter()
                    .map(|r| {
                        let mut m = self.proc_metrics(prev_map.get(&ProcKey::of(r)).copied(), prev_t, r, t, logical);
                        m.new &= has_baseline;
                        m
                    })
                    .collect();
                let live: HashSet<ProcKey> = metrics.iter().map(|m| m.key).collect();
                // gone from the table → exited; baselines pruned at once
                for (key, rec) in &prev_map {
                    if !live.contains(key) {
                        let mut record = (*rec).clone();
                        record.status = ProcStatus::Exited;
                        let mut m = ProcMetrics::empty(*key);
                        m.cpu_time_ns = cpu_time(rec);
                        m.threads = threads(rec);
                        exited.push(ExitedProc {
                            record,
                            metrics: m,
                            exited_at_ns: t,
                        });
                    }
                }
                exited.retain(|e| !live.contains(&e.metrics.key));
                exited.sort_by_key(|e| e.metrics.key);
                self.smoothing.retain(|k, _| live.contains(k));
                self.prev_procs = Some(Arc::clone(cur));
                metrics
            }
            State::Stale => {
                let by_key: HashMap<ProcKey, &ProcMetrics> = last
                    .map(|l| l.processes.iter().map(|m| (m.key, m)).collect())
                    .unwrap_or_default();
                cur.process_records()
                    .iter()
                    .map(|r| {
                        let key = ProcKey::of(r);
                        by_key
                            .get(&key)
                            .map_or_else(|| stale_metrics(&ProcMetrics::empty(key)), |m| stale_metrics(m))
                    })
                    .collect()
            }
            _ => {
                self.prev_procs = None;
                self.smoothing.clear();
                Vec::new()
            }
        };
        self.exited = exited.clone();
        (metrics, exited)
    }

    fn proc_metrics(
        &mut self,
        prev: Option<&ProcessRecord>,
        prev_t: Option<u64>,
        r: &ProcessRecord,
        t: u64,
        logical: u32,
    ) -> ProcMetrics {
        let key = ProcKey::of(r);
        let dt = prev_t.and_then(|p| arith::interval_ns(p, t));
        let cpu = match prev {
            None => Value::no_baseline(),
            Some(p) => match (
                r.user_time_ns.get(),
                r.kernel_time_ns.get(),
                p.user_time_ns.get(),
                p.kernel_time_ns.get(),
            ) {
                (Some(u1), Some(k1), Some(u0), Some(k0)) => {
                    arith::cpu_share(u1 as i128 - u0 as i128, k1 as i128 - k0 as i128, dt, logical)
                }
                _ => Value::with_state(worse_of(&r.user_time_ns, &r.kernel_time_ns).unwrap_or(State::NoBaseline)),
            },
        };
        // running / sleeping rows, plus rows whose state the provider could not map
        let smoothable = matches!(
            r.status,
            ProcStatus::Running | ProcStatus::Sleeping | ProcStatus::Unknown
        );
        let cpu_smoothed = if self.opts.smooth_process_cpu && smoothable {
            let (state, shown) = arith::smooth_value(self.smoothing.get(&key).copied(), &cpu, t);
            if let Some(s) = state {
                self.smoothing.insert(key, s);
            }
            shown
        } else {
            cpu.clone()
        };
        let factor = if self.opts.per_core_cpu {
            logical.max(1) as f64
        } else {
            1.0
        };
        let io = |cur: &Value<u64>, prev: Option<&Value<u64>>| match (cur.get(), prev.and_then(Value::get)) {
            (Some(c1), Some(c0)) => match dt {
                Some(dt) => arith::rate_delta(c0, c1, dt),
                None => Value::no_baseline(),
            },
            (Some(_), None) => Value::no_baseline(),
            (None, _) => Value::with_state(cur.state.clone()),
        };
        ProcMetrics {
            key,
            cpu: cpu.map(|c| c * factor),
            cpu_smoothed: cpu_smoothed.map(|c| c * factor),
            cpu_time_ns: cpu_time(r),
            disk_read_rate: io(&r.io_read_bytes, prev.map(|p| &p.io_read_bytes)),
            disk_write_rate: io(&r.io_write_bytes, prev.map(|p| &p.io_write_bytes)),
            threads: threads(r),
            new: prev.is_none(),
        }
    }
}

fn worse_of<A, B>(a: &Value<A>, b: &Value<B>) -> Option<State> {
    let s = a.state.clone().worst(b.state.clone());
    (!s.is_ok()).then_some(s)
}

fn cpu_time(r: &ProcessRecord) -> Value<u64> {
    match (r.user_time_ns.shown(), r.kernel_time_ns.shown()) {
        (Some(u), Some(k)) => Value::new(
            arith::sat_add(u, k),
            r.user_time_ns.state.clone().worst(r.kernel_time_ns.state.clone()),
        ),
        _ => Value::with_state(worse_of(&r.user_time_ns, &r.kernel_time_ns).unwrap_or(State::Unavailable)),
    }
}

fn threads(r: &ProcessRecord) -> Value<u64> {
    r.threads.clone().map(|n| n.max(0) as u64)
}

fn per_core_total(mut cpu: CpuDerived) -> CpuDerived {
    let n = f64::from(cpu.logical_count.max(1));
    let scale = |v: Value<f64>| v.map(|x| x * n);
    cpu.total = CpuUtil {
        utilisation: scale(cpu.total.utilisation),
        kernel: scale(cpu.total.kernel),
        user: scale(cpu.total.user),
    };
    cpu
}

fn classes_of(s: &Snapshot) -> Vec<CoreClass> {
    s.cpu_static
        .shown_ref()
        .map(|c| core_classes(&c.class_hint))
        .unwrap_or_default()
}

fn empty_cpu(state: State, logical: u32, cur: &Snapshot) -> CpuDerived {
    let n = cur.cpu_times.shown_ref().map_or(0, |t| t.per_cpu.len());
    CpuDerived {
        total: CpuUtil::with_state(state.clone()),
        per_cpu: vec![CpuUtil::with_state(state); n],
        logical_count: logical.max(1),
        classes: classes_of(cur),
    }
}

fn stale_util(u: &CpuUtil) -> CpuUtil {
    CpuUtil {
        utilisation: u.utilisation.clone().into_stale(),
        kernel: u.kernel.clone().into_stale(),
        user: u.user.clone().into_stale(),
    }
}

fn stale_cpu(c: &CpuDerived) -> CpuDerived {
    CpuDerived {
        total: stale_util(&c.total),
        per_cpu: c.per_cpu.iter().map(stale_util).collect(),
        ..c.clone()
    }
}

fn cpu_delta(prev: &Value<CpuTime>, cur: &Value<CpuTime>) -> Option<(u64, u64, u64)> {
    let (p, c) = (prev.get()?, cur.get()?);
    if c.busy < p.busy || c.kernel < p.kernel || c.total <= p.total {
        return None;
    }
    Some((c.busy - p.busy, c.kernel - p.kernel, c.total - p.total))
}

fn derive_cpu(prev: Option<&Snapshot>, cur: &Snapshot, logical: u32) -> CpuDerived {
    let times = &cur.cpu_times.value;
    let n = times.per_cpu.len();
    let prev_times = prev
        .and_then(|p| p.cpu_times.get_ref())
        .filter(|p| p.per_cpu.len() == n);
    let in_window = prev.is_some_and(|p| arith::interval_ns(p.timestamp_ns, cur.timestamp_ns).is_some());
    let Some(prev_times) = prev_times.filter(|_| in_window) else {
        // first sample, CPU set changed, or interval outside the window
        return empty_cpu(State::NoBaseline, logical, cur);
    };
    let mut sum = (0u64, 0u64, 0u64);
    let mut any = false;
    let per_cpu = prev_times
        .per_cpu
        .iter()
        .zip(&times.per_cpu)
        .map(|(p, c)| {
            if !c.is_ok() {
                return CpuUtil::with_state(c.state.clone());
            }
            match cpu_delta(p, c) {
                Some((db, dk, dt)) => {
                    any = true;
                    sum = (
                        arith::sat_add(sum.0, db),
                        arith::sat_add(sum.1, dk),
                        arith::sat_add(sum.2, dt),
                    );
                    CpuUtil::from_shares(
                        arith::share_pct(db as f64, dt as f64),
                        arith::share_pct(dk as f64, dt as f64),
                    )
                }
                None => CpuUtil::with_state(State::NoBaseline),
            }
        })
        .collect();
    let total = match cpu_delta(&prev_times.aggregate, &times.aggregate) {
        Some((db, dk, dt)) => CpuUtil::from_shares(
            arith::share_pct(db as f64, dt as f64),
            arith::share_pct(dk as f64, dt as f64),
        ),
        None if any => CpuUtil::from_shares(
            arith::share_pct(sum.0 as f64, sum.2 as f64),
            arith::share_pct(sum.1 as f64, sum.2 as f64),
        ),
        None => CpuUtil::with_state(State::NoBaseline),
    };
    CpuDerived {
        total,
        per_cpu,
        logical_count: logical.max(1),
        classes: classes_of(cur),
    }
}

fn derive_memory(cur: &Snapshot) -> MemoryDerived {
    let unavailable = |state: State| {
        let v = || Value::with_state(state.clone());
        MemoryDerived {
            total: v(),
            available: v(),
            used: v(),
            used_pct: Value::with_state(state.clone()),
            app: v(),
            cached: v(),
            wired: v(),
            compressed: v(),
            footprint_pct: Value::with_state(state.clone()),
            buffers: v(),
            shared: v(),
            slab: v(),
            committed: v(),
            swap_used: v(),
            swap_total: v(),
        }
    };
    let Some(m) = cur.memory.shown_ref() else {
        return unavailable(cur.memory.state.clone());
    };
    let outer = cur.memory.state.clone();
    let (Some(total), Some(avail)) = (m.total.shown(), m.available.shown()) else {
        return unavailable(State::Unavailable);
    };
    if avail > total {
        return unavailable(State::Unavailable);
    }
    let state = outer
        .clone()
        .worst(m.total.state.clone())
        .worst(m.available.state.clone());
    let used = total - avail;
    // an outer `stale` (whole call republished) marks every field that holds a value
    let cap = |v: &Value<u64>, max: u64| {
        let v = v.clone().map(|b| b.min(max));
        if outer == State::Stale { v.into_stale() } else { v }
    };
    let used_pct = if total == 0 {
        Value::unavailable()
    } else {
        Value::new(used as f64 * 100.0 / total as f64, state.clone())
    };
    let app = cap(&m.app, total);
    let wired = cap(&m.wired, total);
    let compressed = cap(&m.compressed, used);
    let footprint_pct = match (app.shown(), wired.shown(), compressed.shown()) {
        (Some(a), Some(w), Some(c)) if total > 0 => {
            let pct = arith::sat_sum([a, w, c]) as f64 * 100.0 / total as f64;
            let fp_state = outer
                .clone()
                .worst(app.state.clone())
                .worst(wired.state.clone())
                .worst(compressed.state.clone());
            if pct.is_finite() {
                Value::new(pct.min(100.0), fp_state)
            } else {
                Value::unavailable()
            }
        }
        _ => Value::unavailable(),
    };
    MemoryDerived {
        total: Value::new(total, state.clone()),
        available: Value::new(avail, state.clone()),
        used: Value::new(used, state),
        used_pct,
        app,
        cached: cap(&m.cached, total),
        wired,
        compressed,
        footprint_pct,
        buffers: cap(&m.buffers, total),
        shared: cap(&m.shared, total),
        slab: cap(&m.slab, total),
        committed: cap(&m.committed, total),
        swap_used: cap(&m.swap_used, total),
        swap_total: cap(&m.swap_total, total),
    }
}

fn counter_rate(prev: Option<&Value<u64>>, prev_t: Option<u64>, cur: &Value<u64>, t: u64) -> Value<f64> {
    let Some(c1) = cur.get() else {
        return Value::with_state(cur.state.clone());
    };
    match (prev.and_then(Value::get), prev_t) {
        (Some(c0), Some(t0)) => arith::rate(Some(CounterSample::new(t0, c0)), CounterSample::new(t, c1)),
        _ => Value::no_baseline(),
    }
}

fn disk_rates(prev: Option<&DiskRecord>, prev_t: Option<u64>, d: &DiskRecord, t: u64) -> DiskDerived {
    let prev_t = prev.and(prev_t);
    let active = match d.busy_time_ns.get() {
        Some(b1) => match (prev.and_then(|p| p.busy_time_ns.get()), prev_t) {
            (Some(b0), Some(t0)) => arith::share_of_wall(Some(CounterSample::new(t0, b0)), CounterSample::new(t, b1)),
            _ => Value::no_baseline(),
        },
        None => Value::with_state(d.busy_time_ns.state.clone()),
    };
    let avg_response_ms = avg_response(prev, d, prev_t.and_then(|t0| arith::interval_ns(t0, t)).is_some());
    DiskDerived {
        id: d.id.clone(),
        read_rate: counter_rate(prev.map(|p| &p.read_bytes), prev_t, &d.read_bytes, t),
        write_rate: counter_rate(prev.map(|p| &p.write_bytes), prev_t, &d.write_bytes, t),
        active,
        avg_response_ms,
        scale: DISK_SCALE_FLOOR,
    }
}

fn avg_response(prev: Option<&DiskRecord>, d: &DiskRecord, in_window: bool) -> Value<f64> {
    let worst = [&d.reads, &d.writes, &d.read_time_ns, &d.write_time_ns]
        .into_iter()
        .map(|v| v.state.clone())
        .fold(State::Ok, State::worst);
    if !worst.is_ok() {
        return Value::with_state(worst);
    }
    let fields = |r: &DiskRecord| {
        Some((
            r.reads.get()?,
            r.writes.get()?,
            r.read_time_ns.get()?,
            r.write_time_ns.get()?,
        ))
    };
    let Some(cur) = fields(d) else {
        return Value::unavailable();
    };
    let Some(p) = prev.and_then(fields).filter(|_| in_window) else {
        return Value::no_baseline();
    };
    if cur.0 < p.0 || cur.1 < p.1 || cur.2 < p.2 || cur.3 < p.3 {
        return Value::no_baseline();
    }
    let ops = (cur.0 - p.0).saturating_add(cur.1 - p.1);
    if ops == 0 {
        return Value::ok(0.0);
    }
    let ns = (cur.2 - p.2).saturating_add(cur.3 - p.3);
    let ms = ns as f64 / (ops as f64 * 1e6);
    if ms.is_finite() {
        Value::ok(ms)
    } else {
        Value::unavailable()
    }
}

fn stale_disk(d: &DiskDerived) -> DiskDerived {
    DiskDerived {
        read_rate: d.read_rate.clone().into_stale(),
        write_rate: d.write_rate.clone().into_stale(),
        active: d.active.clone().into_stale(),
        avg_response_ms: d.avg_response_ms.clone().into_stale(),
        ..d.clone()
    }
}

fn net_rates(prev: Option<&NetIfRecord>, prev_t: Option<u64>, n: &NetIfRecord, t: u64) -> NetDerived {
    let prev_t = prev.and(prev_t);
    let rx_rate = counter_rate(prev.map(|p| &p.rx_bytes), prev_t, &n.rx_bytes, t);
    let tx_rate = counter_rate(prev.map(|p| &p.tx_bytes), prev_t, &n.tx_bytes, t);
    let utilisation = match (rx_rate.get(), tx_rate.get(), n.link_speed_bps.shown()) {
        (Some(rx), Some(tx), Some(link)) => link_utilisation(rx, tx, link as f64),
        (_, _, None) => Value::with_state(n.link_speed_bps.state.clone()),
        _ => Value::with_state(rx_rate.state.clone().worst(tx_rate.state.clone())),
    };
    NetDerived {
        name: n.name.clone(),
        rx_rate,
        tx_rate,
        utilisation,
        scale: NET_SCALE_FLOOR,
    }
}

fn stale_net(n: &NetDerived) -> NetDerived {
    NetDerived {
        rx_rate: n.rx_rate.clone().into_stale(),
        tx_rate: n.tx_rate.clone().into_stale(),
        utilisation: n.utilisation.clone().into_stale(),
        ..n.clone()
    }
}

fn stale_metrics(m: &ProcMetrics) -> ProcMetrics {
    ProcMetrics {
        cpu: m.cpu.clone().into_stale(),
        cpu_smoothed: m.cpu_smoothed.clone().into_stale(),
        cpu_time_ns: m.cpu_time_ns.clone().into_stale(),
        disk_read_rate: m.disk_read_rate.clone().into_stale(),
        disk_write_rate: m.disk_write_rate.clone().into_stale(),
        threads: m.threads.clone().into_stale(),
        new: false,
        key: m.key,
    }
}

fn max_rate(a: &Value<f64>, b: &Value<f64>) -> Value<f64> {
    match (a.shown(), b.shown()) {
        (Some(x), Some(y)) => Value::ok(x.max(y)),
        (Some(x), None) | (None, Some(x)) => Value::ok(x),
        _ => Value::with_state(a.state.clone()),
    }
}

/// Combined row of a device list; empty list → the call's state (or `not_supported`).
fn combined<T>(items: &[T], call_state: State, f: impl Fn(&T) -> &Value<f64>) -> Value<f64> {
    if items.is_empty() {
        return Value::with_state(if call_state.is_ok() {
            State::NotSupported
        } else {
            call_state
        });
    }
    arith::sum_values(items.iter().map(f))
}

fn derive_volumes(cur: &Snapshot) -> (Vec<VolumeDerived>, Value<f64>) {
    let pct = |num: Option<f64>, cap: Option<u64>| match (num, cap) {
        (Some(n), Some(c)) => arith::percent_of(n, c as f64),
        _ => Value::unavailable(),
    };
    let vols = cur
        .volume_records()
        .iter()
        .map(|v| {
            let cap = v.capacity.shown();
            let used = match (cap, v.free.shown()) {
                (Some(c), Some(f)) => Some(c as f64 - f as f64),
                _ => None,
            };
            VolumeDerived {
                id: v.id.clone(),
                used_pct: pct(used, cap),
            }
        })
        .collect();
    let boot = cur
        .volume_records()
        .iter()
        .find(|v| v.boot)
        .map_or_else(Value::not_supported, |v| {
            pct(v.free.shown().map(|f| f as f64), v.capacity.shown())
        });
    (vols, boot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arith::NS_PER_SEC;
    use crate::provider::RawSample;
    use crate::raw::{CpuStatic, CpuTimes, Memory};

    fn cpu(busy: u64, kernel: u64, total: u64) -> Value<CpuTime> {
        Value::ok(CpuTime { busy, kernel, total })
    }

    fn snap(generation: u64, t: u64, raw: RawSample) -> Arc<Snapshot> {
        Arc::new(Snapshot::from_raw(generation, t, raw))
    }

    fn proc(pid: u32, start: u64, user: u64, kernel: u64, read: u64, mem: u64) -> ProcessRecord {
        ProcessRecord {
            pid,
            start_time: start,
            status: ProcStatus::Running,
            user_time_ns: Value::ok(user),
            kernel_time_ns: Value::ok(kernel),
            io_read_bytes: Value::ok(read),
            io_write_bytes: Value::ok(0),
            mem: Value::ok(mem),
            threads: Value::ok(-3),
            ..ProcessRecord::default()
        }
    }

    fn sample(cpus: Vec<Value<CpuTime>>, procs: Vec<ProcessRecord>, disk_read: u64, rx: u64) -> RawSample {
        RawSample {
            cpu_times: Value::ok(CpuTimes {
                per_cpu: cpus,
                aggregate: Value::not_supported(),
            }),
            cpu_static: Value::ok(CpuStatic {
                logical_count: Value::ok(2),
                ..CpuStatic::default()
            }),
            memory: Value::ok(Memory {
                total: Value::ok(1000),
                available: Value::ok(250),
                compressed: Value::ok(900),
                ..Memory::default()
            }),
            processes: Value::ok(procs),
            disks: Value::ok(vec![DiskRecord {
                id: "disk0".into(),
                read_bytes: Value::ok(disk_read),
                write_bytes: Value::ok(0),
                busy_time_ns: Value::ok(disk_read * 1000),
                ..DiskRecord::default()
            }]),
            net_ifs: Value::ok(vec![
                NetIfRecord {
                    name: "en0".into(),
                    rx_bytes: Value::ok(rx),
                    tx_bytes: Value::ok(0),
                    link_speed_bps: Value::ok(8_000_000),
                    ..NetIfRecord::default()
                },
                NetIfRecord {
                    name: "lo0".into(),
                    kind: Value::ok(crate::raw::NetKind::Loopback),
                    rx_bytes: Value::ok(rx * 10),
                    tx_bytes: Value::ok(0),
                    ..NetIfRecord::default()
                },
            ]),
            ..RawSample::default()
        }
    }

    #[test]
    fn first_sample_is_no_baseline_then_values() {
        let mut d = Deriver::new(DeriveOptions::default());
        let s1 = snap(
            1,
            NS_PER_SEC,
            sample(vec![cpu(0, 0, 0), cpu(0, 0, 0)], vec![proc(10, 1, 0, 0, 0, 500)], 0, 0),
        );
        let d1 = d.update(&s1);
        assert_eq!(d1.cpu.total.utilisation.state, State::NoBaseline);
        assert_eq!(d1.cpu.per_cpu[0].utilisation.state, State::NoBaseline);
        assert_eq!(d1.disks[0].read_rate.state, State::NoBaseline);
        assert_eq!(d1.nets.len(), 1, "loopback excluded");
        assert_eq!(d1.nets[0].rx_rate.state, State::NoBaseline);
        assert_eq!(d1.processes[0].cpu.state, State::NoBaseline);
        assert!(!d1.processes[0].new, "first tick: nothing is newly seen");
        assert_eq!(d1.memory.used, Value::ok(750));
        assert_eq!(d1.memory.used_pct, Value::ok(75.0));
        assert_eq!(d1.memory.compressed, Value::ok(750), "capped at used");

        // 1 s later: cpu0 50 % busy (10 % kernel), cpu1 100 % busy with kernel > busy
        let s2 = snap(
            2,
            2 * NS_PER_SEC,
            sample(
                vec![cpu(50, 10, 100), cpu(100, 120, 100)],
                vec![proc(10, 1, 300_000_000, 100_000_000, 4096, 500)],
                2048,
                65_536 * 4,
            ),
        );
        let d2 = d.update(&s2);
        assert_eq!(d2.cpu.per_cpu[0].utilisation, Value::ok(50.0));
        assert_eq!(d2.cpu.per_cpu[0].kernel, Value::ok(10.0));
        assert_eq!(d2.cpu.per_cpu[0].user, Value::ok(40.0));
        assert_eq!(
            d2.cpu.per_cpu[1].kernel,
            Value::ok(100.0),
            "kernel clamped to ≤ utilisation"
        );
        assert_eq!(d2.cpu.total.utilisation, Value::ok(75.0));
        // 0.4 core-s over 1 s on 2 CPUs = 20 %
        assert_eq!(d2.processes[0].cpu, Value::ok(20.0));
        assert_eq!(d2.processes[0].disk_read_rate, Value::ok(4096.0));
        assert_eq!(d2.processes[0].threads, Value::ok(0));
        assert!(!d2.processes[0].new);
        assert_eq!(d2.disks[0].read_rate, Value::ok(2048.0));
        // busy 2 048 000 ns over 1 s
        assert!((d2.disks[0].active.value - 0.2048).abs() < 1e-9);
        assert_eq!(d2.disk_total.read_rate, Value::ok(2048.0));
        assert_eq!(d2.nets[0].rx_rate, Value::ok(262_144.0));
        assert_eq!(d2.net_total.rx_rate, Value::ok(262_144.0));
        assert_eq!(d2.nets[0].scale, 262_144.0);
        // 262 144 B/s × 8 / 8 Mbit/s × 100 = 26.2144 %
        assert!((d2.nets[0].utilisation.value - 26.2144).abs() < 1e-9);
        assert_eq!(d2.process_count, Value::ok(1));
        assert_eq!(d2.top_mem.len(), 1);
    }

    #[test]
    fn cpu_set_change_drops_baseline() {
        let mut d = Deriver::default();
        d.update(&snap(1, 0, sample(vec![cpu(0, 0, 0)], vec![], 0, 0)));
        let d2 = d.update(&snap(
            2,
            NS_PER_SEC,
            sample(vec![cpu(5, 0, 10), cpu(5, 0, 10)], vec![], 0, 0),
        ));
        assert_eq!(d2.cpu.total.utilisation.state, State::NoBaseline);
        assert_eq!(d2.cpu.per_cpu.len(), 2);
        let d3 = d.update(&snap(
            3,
            2 * NS_PER_SEC,
            sample(vec![cpu(10, 0, 20), cpu(15, 0, 20)], vec![], 0, 0),
        ));
        assert_eq!(d3.cpu.total.utilisation, Value::ok(75.0));
    }

    #[test]
    fn counter_reset_then_new_baseline() {
        let mut d = Deriver::default();
        d.update(&snap(1, 0, sample(vec![], vec![], 5000, 5000)));
        let d2 = d.update(&snap(2, NS_PER_SEC, sample(vec![], vec![], 100, 100)));
        assert_eq!(d2.disks[0].read_rate.state, State::NoBaseline);
        assert_eq!(d2.nets[0].rx_rate.state, State::NoBaseline);
        let d3 = d.update(&snap(3, 2 * NS_PER_SEC, sample(vec![], vec![], 300, 300)));
        assert_eq!(d3.disks[0].read_rate, Value::ok(200.0));
        assert_eq!(d3.nets[0].rx_rate, Value::ok(200.0));
        assert_eq!(d3.nets[0].scale, NET_SCALE_FLOOR);
    }

    #[test]
    fn gap_over_60s_is_no_baseline() {
        let mut d = Deriver::default();
        d.update(&snap(
            1,
            0,
            sample(vec![cpu(0, 0, 0)], vec![proc(1, 1, 0, 0, 0, 0)], 0, 0),
        ));
        let d2 = d.update(&snap(
            2,
            61 * NS_PER_SEC,
            sample(vec![cpu(1, 0, 2)], vec![proc(1, 1, 10, 0, 10, 0)], 10, 10),
        ));
        assert_eq!(d2.cpu.total.utilisation.state, State::NoBaseline);
        assert_eq!(d2.processes[0].cpu.state, State::NoBaseline);
        assert_eq!(d2.processes[0].disk_read_rate.state, State::NoBaseline);
        assert_eq!(d2.disks[0].read_rate.state, State::NoBaseline);
    }

    #[test]
    fn pid_reuse_is_new_process_and_exited_retained() {
        let mut d = Deriver::default();
        d.update(&snap(1, 0, sample(vec![], vec![proc(7, 1, 0, 0, 0, 0)], 0, 0)));
        let d2 = d.update(&snap(
            2,
            NS_PER_SEC,
            sample(vec![], vec![proc(7, 2, 10, 0, 0, 0)], 0, 0),
        ));
        assert_eq!(d2.processes[0].cpu.state, State::NoBaseline);
        assert_eq!(d2.exited.len(), 1);
        assert_eq!(d2.exited[0].record.status, ProcStatus::Exited);
        assert_eq!(d2.exited[0].metrics.key, ProcKey { pid: 7, start_time: 1 });
        let d3 = d.update(&snap(
            3,
            NS_PER_SEC + EXITED_RETENTION_NS - 1,
            sample(vec![], vec![proc(7, 2, 10, 0, 0, 0)], 0, 0),
        ));
        assert_eq!(d3.exited.len(), 1);
        let d4 = d.update(&snap(
            4,
            NS_PER_SEC + EXITED_RETENTION_NS,
            sample(vec![], vec![proc(7, 2, 10, 0, 0, 0)], 0, 0),
        ));
        assert!(d4.exited.is_empty());
    }

    #[test]
    fn smoothing_and_per_core() {
        let opts = DeriveOptions {
            per_core_cpu: true,
            ..DeriveOptions::default()
        };
        let mut d = Deriver::new(opts);
        d.update(&snap(1, 0, sample(vec![], vec![proc(1, 1, 0, 0, 0, 0)], 0, 0)));
        // 50 % of machine in 1 s (1 core-s on 2 cpus)
        let d2 = d.update(&snap(
            2,
            NS_PER_SEC,
            sample(vec![], vec![proc(1, 1, NS_PER_SEC, 0, 0, 0)], 0, 0),
        ));
        assert_eq!(d2.processes[0].cpu, Value::ok(100.0), "× n in per-core mode");
        assert_eq!(
            d2.processes[0].cpu_smoothed,
            Value::ok(100.0),
            "first smoothed value = raw"
        );
        // then 0 %: smoothed 50 × 0.72 = 36 % machine → 72 per-core
        let d3 = d.update(&snap(
            3,
            2 * NS_PER_SEC,
            sample(vec![], vec![proc(1, 1, NS_PER_SEC, 0, 0, 0)], 0, 0),
        ));
        assert_eq!(d3.processes[0].cpu, Value::ok(0.0));
        assert!((d3.processes[0].cpu_smoothed.value - 72.0).abs() < 1e-9);
    }

    #[test]
    fn stale_table_republishes_previous_metrics() {
        let mut d = Deriver::default();
        d.update(&snap(1, 0, sample(vec![], vec![proc(1, 1, 0, 0, 0, 0)], 0, 0)));
        d.update(&snap(
            2,
            NS_PER_SEC,
            sample(vec![], vec![proc(1, 1, NS_PER_SEC / 2, 0, 0, 0)], 0, 0),
        ));
        let mut raw = sample(vec![], vec![proc(1, 1, NS_PER_SEC / 2, 0, 0, 0)], 0, 0);
        raw.processes = raw.processes.into_stale();
        let d3 = d.update(&snap(3, 2 * NS_PER_SEC, raw));
        assert_eq!(d3.processes[0].cpu, Value::stale(25.0));
    }

    #[test]
    fn memory_rules() {
        let mut raw = RawSample {
            memory: Value::ok(Memory {
                total: Value::ok(100),
                available: Value::ok(101),
                ..Memory::default()
            }),
            ..RawSample::default()
        };
        assert_eq!(
            derive_memory(&Snapshot::from_raw(1, 0, raw.clone())).used.state,
            State::Unavailable
        );
        raw.memory.value.available = Value::not_supported();
        assert_eq!(
            derive_memory(&Snapshot::from_raw(1, 0, raw)).used_pct.state,
            State::Unavailable
        );
        let null = derive_memory(&Snapshot::default());
        assert_eq!(null.total.state, State::NotSupported);
    }

    #[test]
    fn core_class_rule() {
        use CoreClass::*;
        let v = |xs: &[i64]| xs.iter().map(|&x| Value::ok(x)).collect::<Vec<_>>();
        assert_eq!(
            core_classes(&v(&[2, 2, 1, 1])),
            vec![Performance, Performance, Efficiency, Efficiency]
        );
        assert_eq!(core_classes(&v(&[3, 2, 1])), vec![Performance, None, Efficiency]);
        assert_eq!(core_classes(&v(&[1, 1])), vec![None, None]);
        let mut partial = v(&[2, 1]);
        partial[1] = Value::unavailable();
        assert_eq!(core_classes(&partial), vec![None, None]);
    }

    #[test]
    fn meter_scale_grows_and_restarts() {
        assert_eq!(meter_scale(NET_SCALE_FLOOR, None, &Value::ok(10.0)), NET_SCALE_FLOOR);
        assert_eq!(
            meter_scale(NET_SCALE_FLOOR, Some(100_000.0), &Value::ok(10.0)),
            100_000.0
        );
        assert_eq!(
            meter_scale(NET_SCALE_FLOOR, Some(100_000.0), &Value::ok(200_000.0)),
            200_000.0
        );
        assert_eq!(
            meter_scale(NET_SCALE_FLOOR, Some(100_000.0), &Value::no_baseline()),
            100_000.0
        );
    }

    #[test]
    fn link_utilisation_rules() {
        assert_eq!(link_utilisation(1e6, 0.0, 8e6), Value::ok(100.0));
        assert_eq!(link_utilisation(-1.0, 0.0, 8e6).state, State::Unavailable);
        assert_eq!(link_utilisation(1.0, 0.0, 0.0).state, State::Unavailable);
    }

    #[test]
    fn load_validity() {
        assert_eq!(load_value(&Value::ok(-0.1)).state, State::Unavailable);
        assert_eq!(load_value(&Value::ok(f64::NAN)).state, State::Unavailable);
        assert_eq!(load_value(&Value::ok(1.5)), Value::ok(1.5));
    }

    #[test]
    fn history_values_names() {
        let mut d = Deriver::default();
        let out = d.update(&snap(1, 0, sample(vec![cpu(0, 0, 0)], vec![], 0, 0)));
        let ids: Vec<String> = out.history_values().into_iter().map(|(k, _)| k).collect();
        for want in [
            "cpu.total.utilisation",
            "cpu[0].utilisation",
            "disk[disk0].read_rate",
            "net[en0].rx_rate",
            "mem.used_pct",
        ] {
            assert!(ids.iter().any(|k| k == want), "{want}");
        }
        assert!(!ids.iter().any(|k| k.contains("lo0")));
    }

    #[test]
    fn new_flag_only_with_baseline_table() {
        let mut d = Deriver::default();
        let d1 = d.update(&snap(1, 0, sample(vec![], vec![proc(1, 1, 0, 0, 0, 0)], 0, 0)));
        assert!(!d1.processes[0].new);
        let d2 = d.update(&snap(
            2,
            NS_PER_SEC,
            sample(vec![], vec![proc(1, 1, 0, 0, 0, 0), proc(2, 1, 0, 0, 0, 0)], 0, 0),
        ));
        assert!(!d2.processes[0].new);
        assert!(d2.processes[1].new, "appeared after the baseline");
        // provider failure, then recovery: no glow storm
        let mut failed = sample(vec![], vec![], 0, 0);
        failed.processes = Value::unavailable();
        d.update(&snap(3, 2 * NS_PER_SEC, failed));
        let d4 = d.update(&snap(
            4,
            3 * NS_PER_SEC,
            sample(vec![], vec![proc(3, 1, 0, 0, 0, 0)], 0, 0),
        ));
        assert!(!d4.processes[0].new);
    }

    #[test]
    fn unknown_status_is_smoothed() {
        let mut d = Deriver::default();
        let mut p = proc(1, 1, 0, 0, 0, 0);
        p.status = ProcStatus::Unknown;
        d.update(&snap(1, 0, sample(vec![], vec![p.clone()], 0, 0)));
        p.user_time_ns = Value::ok(NS_PER_SEC);
        d.update(&snap(2, NS_PER_SEC, sample(vec![], vec![p.clone()], 0, 0)));
        let d3 = d.update(&snap(3, 2 * NS_PER_SEC, sample(vec![], vec![p.clone()], 0, 0)));
        assert_eq!(d3.processes[0].cpu, Value::ok(0.0));
        assert!((d3.processes[0].cpu_smoothed.value - 36.0).abs() < 1e-9);
        // a stopped row is not smoothed
        p.status = ProcStatus::Stopped;
        let d4 = d.update(&snap(4, 3 * NS_PER_SEC, sample(vec![], vec![p], 0, 0)));
        assert_eq!(d4.processes[0].cpu_smoothed, d4.processes[0].cpu);
    }

    #[test]
    fn per_core_scales_system_cpu_total() {
        let opts = DeriveOptions {
            per_core_cpu: true,
            ..DeriveOptions::default()
        };
        let mut d = Deriver::new(opts);
        d.update(&snap(1, 0, sample(vec![cpu(0, 0, 0), cpu(0, 0, 0)], vec![], 0, 0)));
        let d2 = d.update(&snap(
            2,
            NS_PER_SEC,
            sample(vec![cpu(50, 10, 100), cpu(100, 0, 100)], vec![], 0, 0),
        ));
        // 75 % of the machine × 2 cpus
        assert_eq!(d2.cpu.total.utilisation, Value::ok(150.0));
        assert_eq!(d2.cpu.total.kernel, Value::ok(10.0));
        assert_eq!(d2.cpu.per_cpu[1].utilisation, Value::ok(100.0), "per-cpu stays 0..100");
        // a stale republish is not scaled twice
        let mut raw = sample(vec![cpu(50, 10, 100), cpu(100, 0, 100)], vec![], 0, 0);
        raw.cpu_times = raw.cpu_times.into_stale();
        let d3 = d.update(&snap(3, 2 * NS_PER_SEC, raw));
        assert_eq!(d3.cpu.total.utilisation, Value::stale(150.0));
    }

    #[test]
    fn totals_first_tick_show_no_baseline() {
        let mut d = Deriver::default();
        let d1 = d.update(&snap(1, 0, sample(vec![], vec![], 0, 0)));
        assert_eq!(d1.disk_total.read_rate.state, State::NoBaseline);
        assert_eq!(d1.net_total.rx_rate.state, State::NoBaseline);
        assert_eq!(d1.net_total.utilisation.state, State::NoBaseline);
    }

    #[test]
    fn fixed_total_scale_holds_on_first_tick() {
        let opts = DeriveOptions {
            fixed_net_scale: true,
            ..DeriveOptions::default()
        };
        let mut d = Deriver::new(opts);
        let d1 = d.update(&snap(1, 0, sample(vec![], vec![], 0, 0)));
        // en0 link 8 Mbit/s → 1 MB/s
        assert_eq!(d1.nets[0].scale, 1_000_000.0);
        assert_eq!(d1.net_total.scale, 1_000_000.0);
    }

    #[test]
    fn new_device_does_not_gap_total() {
        let mut d = Deriver::default();
        d.update(&snap(1, 0, sample(vec![], vec![], 0, 0)));
        let mut raw = sample(vec![], vec![], 1000, 1000);
        raw.disks.value.push(DiskRecord {
            id: "disk1".into(),
            read_bytes: Value::ok(5),
            write_bytes: Value::ok(5),
            ..DiskRecord::default()
        });
        let d2 = d.update(&snap(2, NS_PER_SEC, raw));
        assert_eq!(d2.disks[1].read_rate.state, State::NoBaseline);
        assert_eq!(d2.disk_total.read_rate, Value::ok(1000.0));
    }

    #[test]
    fn down_interfaces_not_counted() {
        let mut raw = sample(vec![], vec![], 0, 0);
        raw.net_ifs.value.push(NetIfRecord {
            name: "en1".into(),
            up: Value::ok(false),
            ..NetIfRecord::default()
        });
        raw.net_ifs.value[0].up = Value::ok(true);
        let mut d = Deriver::default();
        let d1 = d.update(&snap(1, 0, raw));
        let names: Vec<&str> = d1.nets.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["en0"]);
    }

    #[test]
    fn avg_response_propagates_state() {
        let mut d = DiskRecord {
            reads: Value::ok(1),
            writes: Value::access_denied(),
            read_time_ns: Value::ok(1),
            write_time_ns: Value::not_supported(),
            ..DiskRecord::default()
        };
        assert_eq!(avg_response(None, &d, true).state, State::AccessDenied);
        d.writes = Value::ok(1);
        assert_eq!(avg_response(None, &d, true).state, State::NotSupported);
        d.write_time_ns = Value::ok(1);
        assert_eq!(avg_response(None, &d, true).state, State::NoBaseline);
        let mut later = d.clone();
        later.reads = Value::ok(3);
        later.read_time_ns = Value::ok(4_000_001);
        // 4 ms over 2 ops
        assert_eq!(avg_response(Some(&d), &later, true), Value::ok(2.0));
    }

    #[test]
    fn memory_extra_fields_and_stale() {
        let raw = RawSample {
            memory: Value::stale(Memory {
                total: Value::ok(1000),
                available: Value::ok(400),
                app: Value::ok(300),
                wired: Value::ok(100),
                compressed: Value::ok(100),
                swap_used: Value::ok(5000),
                swap_total: Value::ok(800),
                buffers: Value::ok(10),
                ..Memory::default()
            }),
            ..RawSample::default()
        };
        let m = derive_memory(&Snapshot::from_raw(1, 0, raw));
        assert_eq!(m.used, Value::stale(600));
        assert_eq!(m.app, Value::stale(300));
        assert_eq!(m.footprint_pct, Value::stale(50.0));
        assert_eq!(m.swap_used, Value::stale(1000), "capped at total");
        assert_eq!(m.swap_total, Value::stale(800));
        assert_eq!(m.buffers, Value::stale(10));
        assert_eq!(m.slab.state, State::NotSupported);
    }

    #[test]
    fn update_shared_keeps_last() {
        let mut d = Deriver::default();
        let a = d.update_shared(&snap(7, 0, sample(vec![], vec![], 0, 0)));
        assert_eq!(d.last().map(|l| l.generation), Some(7));
        assert_eq!(a.generation, 7);
    }
}
