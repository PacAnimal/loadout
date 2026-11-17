//! The Windows provider.

mod actions;
mod cpu;
mod disks;
mod load;
mod memory;
mod net;
mod processes;
mod system;
mod win;

use std::time::Duration;

use insider_core::processes::ProcKey;
use insider_core::provider::Provider;
use insider_core::raw::{
    CpuStatic, CpuTimes, DiskRecord, HealthRecord, Load, Memory, NetIfRecord, ProcessAction, ProcessRecord, SystemInfo,
    VolumeRecord,
};
use insider_core::value::{State, Value};

use crate::health::Health;

/// Last good interface rows kept this long when a read fails.
const NET_STALE: Duration = Duration::from_secs(12);

pub struct WindowsProvider {
    cpu: cpu::CpuCollector,
    procs: processes::ProcCollector,
    net: net::NetCollector,
    system: system::SystemCollector,
    disks: disks::DiskCollector,
    h_cpu: Health<CpuTimes>,
    h_load: Health<Load>,
    h_mem: Health<Memory>,
    h_procs: Health<Vec<ProcessRecord>>,
    h_disks: Health<Vec<DiskRecord>>,
    h_volumes: Health<Vec<VolumeRecord>>,
    h_net: Health<Vec<NetIfRecord>>,
}

impl WindowsProvider {
    pub fn new() -> Self {
        WindowsProvider {
            cpu: cpu::CpuCollector::new(),
            procs: processes::ProcCollector::new(),
            net: net::NetCollector::new(),
            system: system::SystemCollector::new(),
            disks: disks::DiskCollector::new(),
            h_cpu: Health::new("cpu", Duration::ZERO),
            h_load: Health::new("load", Duration::ZERO),
            h_mem: Health::new("memory", Duration::ZERO),
            h_procs: Health::new("processes", Duration::ZERO),
            h_disks: Health::new("disks", Duration::ZERO),
            h_volumes: Health::new("volumes", Duration::ZERO),
            h_net: Health::new("network", NET_STALE),
        }
    }
}

impl Default for WindowsProvider {
    fn default() -> Self {
        WindowsProvider::new()
    }
}

impl Provider for WindowsProvider {
    fn cpu_times(&mut self) -> Value<CpuTimes> {
        let r = self.cpu.times();
        self.h_cpu.record(r)
    }

    fn cpu_static(&mut self) -> Value<CpuStatic> {
        Value::ok(self.cpu.statics())
    }

    fn load(&mut self) -> Value<Load> {
        self.h_load.record(load::read())
    }

    fn memory(&mut self) -> Value<Memory> {
        // `compressed` comes from the process table. The engine reads memory
        // before processes in a tick, so this is the previous tick's value (stale by one tick).
        let compressed = self.procs.compressed();
        let r = memory::read().map(|m| Memory { compressed, ..m });
        self.h_mem.record(r)
    }

    fn processes(&mut self) -> Value<Vec<ProcessRecord>> {
        let r = self.procs.read();
        self.h_procs.record(r)
    }

    fn disks(&mut self) -> Value<Vec<DiskRecord>> {
        let r = self.disks.disks();
        self.h_disks.record(r)
    }

    fn volumes(&mut self) -> Value<Vec<VolumeRecord>> {
        let r = self.disks.volumes();
        self.h_volumes.record(r)
    }

    fn net_ifs(&mut self) -> Value<Vec<NetIfRecord>> {
        let r = self.net.read();
        self.h_net.record(r)
    }

    fn system(&mut self) -> Value<SystemInfo> {
        Value::ok(self.system.read())
    }

    fn provider_health(&mut self) -> Vec<HealthRecord> {
        vec![
            self.h_cpu.report(),
            self.h_load.report(),
            self.h_mem.report(),
            self.h_procs.report(),
            self.h_disks.report(),
            self.h_volumes.report(),
            self.h_net.report(),
        ]
    }

    fn process_action(&mut self, key: ProcKey, action: ProcessAction) -> Result<(), State> {
        actions::perform(key, action)
    }
}

#[cfg(test)]
mod tests;
