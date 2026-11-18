//! Immutable record of one tick.

use crate::provider::RawSample;
use crate::raw::{
    CpuClock, CpuStatic, CpuTimes, DiskHealthRecord, DiskRecord, GpuRecord, HealthRecord, Load, MemHw, Memory,
    NetIfRecord, NpuRecord, PowerInfo, PressureInputs, ProcessNetSample, ProcessRecord, SensorRecord, SystemInfo,
    VolumeRecord, WifiInfo,
};
use crate::value::Value;

/// One published tick. Built once by the engine and shared as `Arc<Snapshot>`.
///
/// Fields mirror [`RawSample`] (kept flat so readers write `snapshot.cpu_times`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// +1 per published snapshot, starting at 1.
    pub generation: u64,
    /// Monotonic ns since the engine epoch, taken at the start of the tick; all deltas use it.
    pub timestamp_ns: u64,
    pub cpu_times: Value<CpuTimes>,
    pub cpu_static: Value<CpuStatic>,
    pub load: Value<Load>,
    pub memory: Value<Memory>,
    pub processes: Value<Vec<ProcessRecord>>,
    pub disks: Value<Vec<DiskRecord>>,
    pub volumes: Value<Vec<VolumeRecord>>,
    pub net_ifs: Value<Vec<NetIfRecord>>,
    pub system: Value<SystemInfo>,
    pub health: Vec<HealthRecord>,
    pub cpu_clock: Value<CpuClock>,
    pub mem_hw: Value<MemHw>,
    pub gpus: Value<Vec<GpuRecord>>,
    pub npus: Value<Vec<NpuRecord>>,
    pub sensors: Value<Vec<SensorRecord>>,
    pub power: Value<PowerInfo>,
    pub pressure_inputs: Value<PressureInputs>,
    pub disk_health: Value<Vec<DiskHealthRecord>>,
    pub wifi: Value<WifiInfo>,
    pub process_network: Value<ProcessNetSample>,
}

impl Snapshot {
    pub fn from_raw(generation: u64, timestamp_ns: u64, raw: RawSample) -> Self {
        Snapshot {
            generation,
            timestamp_ns,
            cpu_times: raw.cpu_times,
            cpu_static: raw.cpu_static,
            load: raw.load,
            memory: raw.memory,
            processes: raw.processes,
            disks: raw.disks,
            volumes: raw.volumes,
            net_ifs: raw.net_ifs,
            system: raw.system,
            health: raw.health,
            cpu_clock: raw.cpu_clock,
            mem_hw: raw.mem_hw,
            gpus: raw.gpus,
            npus: raw.npus,
            sensors: raw.sensors,
            power: raw.power,
            pressure_inputs: raw.pressure_inputs,
            disk_health: raw.disk_health,
            wifi: raw.wifi,
            process_network: raw.process_network,
        }
    }

    /// Process records when the call delivered any (`ok` or `stale`), else empty.
    pub fn process_records(&self) -> &[ProcessRecord] {
        self.processes.shown_ref().map_or(&[], Vec::as_slice)
    }

    pub fn disk_records(&self) -> &[DiskRecord] {
        self.disks.shown_ref().map_or(&[], Vec::as_slice)
    }

    pub fn volume_records(&self) -> &[VolumeRecord] {
        self.volumes.shown_ref().map_or(&[], Vec::as_slice)
    }

    pub fn net_if_records(&self) -> &[NetIfRecord] {
        self.net_ifs.shown_ref().map_or(&[], Vec::as_slice)
    }

    /// Online logical CPUs — the one rule used everywhere in the core.
    ///
    /// `cpu_static.logical_count` when delivered (a value < 1 is treated as 1), else the number of
    /// per-CPU time entries; `None` when neither is known.
    pub fn logical_cpus(&self) -> Option<u32> {
        let from_static = self
            .cpu_static
            .shown_ref()
            .and_then(|s| s.logical_count.shown())
            .map(|n| n.max(1));
        let from_times = self
            .cpu_times
            .shown_ref()
            .map(|t| t.per_cpu.len() as u32)
            .filter(|&n| n >= 1);
        from_static.or(from_times)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::CpuTime;

    #[test]
    fn logical_cpu_rule() {
        let mut s = Snapshot::default();
        assert_eq!(s.logical_cpus(), None);
        s.cpu_times = Value::ok(CpuTimes {
            per_cpu: vec![Value::ok(CpuTime::default()); 3],
            aggregate: Value::not_supported(),
        });
        assert_eq!(s.logical_cpus(), Some(3));
        s.cpu_static = Value::ok(CpuStatic {
            logical_count: Value::ok(8),
            ..CpuStatic::default()
        });
        assert_eq!(s.logical_cpus(), Some(8));
        s.cpu_static.value.logical_count = Value::ok(0);
        assert_eq!(s.logical_cpus(), Some(1));
    }
}
