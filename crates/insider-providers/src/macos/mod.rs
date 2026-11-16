//! The macOS provider.

mod actions;
mod cpu;
mod disks;
mod health;
mod iokit;
mod load;
mod memory;
mod net;
mod processes;
mod sys;
mod system;

use std::time::Duration;

use insider_core::processes::ProcKey;
use insider_core::provider::Provider;
use insider_core::raw::{
    CpuStatic, CpuTimes, DiskRecord, HealthRecord, Load, Memory, NetIfRecord, ProcessAction, ProcessRecord, SystemInfo,
    VolumeRecord,
};
use insider_core::value::State;
use insider_core::value::Value;

use health::Health;

/// Whole process sample failure → previous table republished for at most 5 s.
const PROC_STALE: Duration = Duration::from_secs(5);

pub struct MacProvider {
    cpu: cpu::CpuCollector,
    procs: processes::ProcCollector,
    net: net::NetCollector,
    system: system::SystemCollector,
    disks: disks::DiskCollector,
    h_cpu: Health<CpuTimes>,
    h_mem: Health<Memory>,
    h_procs: Health<Vec<ProcessRecord>>,
    h_disks: Health<Vec<DiskRecord>>,
    h_volumes: Health<Vec<VolumeRecord>>,
    h_net: Health<Vec<NetIfRecord>>,
}

impl MacProvider {
    pub fn new() -> Self {
        MacProvider {
            cpu: cpu::CpuCollector::new(),
            procs: processes::ProcCollector::new(),
            net: net::NetCollector::new(),
            system: system::SystemCollector::new(),
            disks: disks::DiskCollector::new(),
            h_cpu: Health::new("cpu", Duration::ZERO),
            h_mem: Health::new("memory", Duration::ZERO),
            h_procs: Health::new("processes", PROC_STALE),
            h_disks: Health::new("disks", Duration::ZERO),
            h_volumes: Health::new("volumes", Duration::ZERO),
            h_net: Health::new("network", Duration::ZERO),
        }
    }
}

impl Default for MacProvider {
    fn default() -> Self {
        MacProvider::new()
    }
}

impl Provider for MacProvider {
    fn cpu_times(&mut self) -> Value<CpuTimes> {
        let r = self.cpu.times();
        self.h_cpu.record(r)
    }

    fn cpu_static(&mut self) -> Value<CpuStatic> {
        Value::ok(self.cpu.statics())
    }

    fn load(&mut self) -> Value<Load> {
        Value::ok(load::read())
    }

    fn memory(&mut self) -> Value<Memory> {
        self.h_mem.record(memory::read())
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
        let mut out = vec![
            self.h_cpu.report(),
            self.h_mem.report(),
            self.h_procs.report(),
            self.h_disks.report(),
            self.h_volumes.report(),
            self.h_net.report(),
        ];
        if self.procs.truncated {
            out[2].cause = Some("process list may be truncated".into());
        }
        out
    }

    fn process_action(&mut self, key: ProcKey, action: ProcessAction) -> Result<(), State> {
        actions::perform(key, action)
    }
}

#[cfg(test)]
mod tests;
