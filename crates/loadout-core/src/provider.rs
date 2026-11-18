//! The provider interface a platform implements, plus `NullProvider` and the scriptable `FakeProvider`.
//!

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::processes::ProcKey;
use crate::raw::{
    CpuClock, CpuStatic, CpuTimes, DiskHealthRecord, DiskRecord, GpuRecord, HealthRecord, Load, MemHw, Memory,
    NetIfRecord, NpuRecord, PowerInfo, PressureInputs, ProcessAction, ProcessNetSample, ProcessRecord, SensorRecord,
    SystemInfo, VolumeRecord, WifiInfo,
};
use crate::value::{State, Value};

/// A platform provider. The sampling engine calls these once per tick, in declaration order, on its
/// own thread. Every call returns raw values with states; the core does all shared arithmetic.
///
/// A whole call that fails returns a non-`ok` outer [`Value`]; a single unreadable field is marked on
/// that field. Every method has a `not_supported` default, so a provider implements only what its
/// OS offers.
pub trait Provider: Send {
    /// Called once at the start of each tick before any other call.
    fn begin_tick(&mut self) {}

    /// Per logical CPU and aggregate cumulative busy / kernel / total time.
    fn cpu_times(&mut self) -> Value<CpuTimes> {
        Value::not_supported()
    }

    /// Topology, model, caches, base clock (may be cached by the provider).
    fn cpu_static(&mut self) -> Value<CpuStatic> {
        Value::not_supported()
    }

    /// Load averages and task counts (optional).
    fn load(&mut self) -> Value<Load> {
        Value::not_supported()
    }

    fn memory(&mut self) -> Value<Memory> {
        Value::not_supported()
    }

    /// Process records.
    fn processes(&mut self) -> Value<Vec<ProcessRecord>> {
        Value::not_supported()
    }

    fn disks(&mut self) -> Value<Vec<DiskRecord>> {
        Value::not_supported()
    }

    fn volumes(&mut self) -> Value<Vec<VolumeRecord>> {
        Value::not_supported()
    }

    fn net_ifs(&mut self) -> Value<Vec<NetIfRecord>> {
        Value::not_supported()
    }

    fn system(&mut self) -> Value<SystemInfo> {
        Value::not_supported()
    }

    /// Per provider: state, cause, native error, consecutive failures, data age.
    fn provider_health(&mut self) -> Vec<HealthRecord> {
        Vec::new()
    }

    /// Current clocks and processor policy (optional).
    fn cpu_clock(&mut self) -> Value<CpuClock> {
        Value::not_supported()
    }

    /// Memory hardware (optional, may be cached).
    fn mem_hw(&mut self) -> Value<MemHw> {
        Value::not_supported()
    }

    /// GPU adapters.
    fn gpus(&mut self) -> Value<Vec<GpuRecord>> {
        Value::not_supported()
    }

    /// NPUs (optional).
    fn npus(&mut self) -> Value<Vec<NpuRecord>> {
        Value::not_supported()
    }

    /// Temperatures, fans, voltages, power and energy counters (optional).
    fn sensors(&mut self) -> Value<Vec<SensorRecord>> {
        Value::not_supported()
    }

    /// Power source, batteries, system power (optional).
    fn power(&mut self) -> Value<PowerInfo> {
        Value::not_supported()
    }

    /// The platform's pressure signal set.
    fn pressure_inputs(&mut self) -> Value<PressureInputs> {
        Value::not_supported()
    }

    /// Disk health; slow, the provider runs it on a worker and returns the cached result.
    fn disk_health(&mut self) -> Value<Vec<DiskHealthRecord>> {
        Value::not_supported()
    }

    /// Wi-Fi details of the associated interface (optional).
    fn wifi(&mut self) -> Value<WifiInfo> {
        Value::not_supported()
    }

    /// Per-process network sample (optional).
    fn process_network(&mut self) -> Value<ProcessNetSample> {
        Value::not_supported()
    }

    /// Performs an action on the process `key`. The provider re-reads the start time right before
    /// acting and maps errors: gone or PID reused → `unavailable`, refused → `access_denied`, other
    /// → `error(text)`. Not called by the sampling engine.
    fn process_action(&mut self, key: ProcKey, action: ProcessAction) -> Result<(), State> {
        let _ = (key, action);
        Err(State::NotSupported)
    }
}

impl<P: Provider + ?Sized> Provider for Box<P> {
    fn begin_tick(&mut self) {
        (**self).begin_tick()
    }
    fn cpu_times(&mut self) -> Value<CpuTimes> {
        (**self).cpu_times()
    }
    fn cpu_static(&mut self) -> Value<CpuStatic> {
        (**self).cpu_static()
    }
    fn load(&mut self) -> Value<Load> {
        (**self).load()
    }
    fn memory(&mut self) -> Value<Memory> {
        (**self).memory()
    }
    fn processes(&mut self) -> Value<Vec<ProcessRecord>> {
        (**self).processes()
    }
    fn disks(&mut self) -> Value<Vec<DiskRecord>> {
        (**self).disks()
    }
    fn volumes(&mut self) -> Value<Vec<VolumeRecord>> {
        (**self).volumes()
    }
    fn net_ifs(&mut self) -> Value<Vec<NetIfRecord>> {
        (**self).net_ifs()
    }
    fn system(&mut self) -> Value<SystemInfo> {
        (**self).system()
    }
    fn provider_health(&mut self) -> Vec<HealthRecord> {
        (**self).provider_health()
    }
    fn cpu_clock(&mut self) -> Value<CpuClock> {
        (**self).cpu_clock()
    }
    fn mem_hw(&mut self) -> Value<MemHw> {
        (**self).mem_hw()
    }
    fn gpus(&mut self) -> Value<Vec<GpuRecord>> {
        (**self).gpus()
    }
    fn npus(&mut self) -> Value<Vec<NpuRecord>> {
        (**self).npus()
    }
    fn sensors(&mut self) -> Value<Vec<SensorRecord>> {
        (**self).sensors()
    }
    fn power(&mut self) -> Value<PowerInfo> {
        (**self).power()
    }
    fn pressure_inputs(&mut self) -> Value<PressureInputs> {
        (**self).pressure_inputs()
    }
    fn disk_health(&mut self) -> Value<Vec<DiskHealthRecord>> {
        (**self).disk_health()
    }
    fn wifi(&mut self) -> Value<WifiInfo> {
        (**self).wifi()
    }
    fn process_network(&mut self) -> Value<ProcessNetSample> {
        (**self).process_network()
    }
    fn process_action(&mut self, key: ProcKey, action: ProcessAction) -> Result<(), State> {
        (**self).process_action(key, action)
    }
}

/// Reports `not_supported` for everything (platforms without a provider yet).
#[derive(Clone, Copy, Debug, Default)]
pub struct NullProvider;

impl Provider for NullProvider {}

/// Everything one tick returns: the raw content of a snapshot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawSample {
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

#[derive(Debug, Default)]
struct Script {
    queue: VecDeque<RawSample>,
    current: RawSample,
    ticks: u64,
    action_results: VecDeque<Result<(), State>>,
    action_calls: Vec<(ProcKey, ProcessAction)>,
}

/// Replays scripted [`RawSample`]s, one per tick; when the queue runs dry the last sample repeats.
///
/// Clone the [`FakeHandle`] from [`FakeProvider::handle`] to push samples while the provider is owned
/// by an engine thread.
#[derive(Debug, Default)]
pub struct FakeProvider {
    script: Arc<Mutex<Script>>,
}

/// Shared handle to a [`FakeProvider`]'s script.
#[derive(Clone, Debug)]
pub struct FakeHandle {
    script: Arc<Mutex<Script>>,
}

fn lock(script: &Mutex<Script>) -> MutexGuard<'_, Script> {
    script.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl FakeProvider {
    pub fn new(samples: impl IntoIterator<Item = RawSample>) -> Self {
        let script = Script {
            queue: samples.into_iter().collect(),
            ..Script::default()
        };
        FakeProvider {
            script: Arc::new(Mutex::new(script)),
        }
    }

    pub fn handle(&self) -> FakeHandle {
        FakeHandle {
            script: Arc::clone(&self.script),
        }
    }

    fn current<T>(&self, f: impl FnOnce(&RawSample) -> T) -> T {
        f(&lock(&self.script).current)
    }
}

impl FakeHandle {
    /// Queues a sample for a later tick.
    pub fn push(&self, sample: RawSample) {
        lock(&self.script).queue.push_back(sample);
    }

    /// Ticks taken so far (`begin_tick` calls).
    pub fn ticks(&self) -> u64 {
        lock(&self.script).ticks
    }

    /// Samples still queued.
    pub fn pending(&self) -> usize {
        lock(&self.script).queue.len()
    }

    /// Queues the result of a later `process_action` call; with none queued it returns
    /// `Err(State::NotSupported)`.
    pub fn push_action_result(&self, result: Result<(), State>) {
        lock(&self.script).action_results.push_back(result);
    }

    /// Every `process_action` call so far, in order.
    pub fn action_calls(&self) -> Vec<(ProcKey, ProcessAction)> {
        lock(&self.script).action_calls.clone()
    }
}

impl Provider for FakeProvider {
    fn begin_tick(&mut self) {
        let mut script = lock(&self.script);
        script.ticks += 1;
        if let Some(next) = script.queue.pop_front() {
            script.current = next;
        }
    }
    fn cpu_times(&mut self) -> Value<CpuTimes> {
        self.current(|s| s.cpu_times.clone())
    }
    fn cpu_static(&mut self) -> Value<CpuStatic> {
        self.current(|s| s.cpu_static.clone())
    }
    fn load(&mut self) -> Value<Load> {
        self.current(|s| s.load.clone())
    }
    fn memory(&mut self) -> Value<Memory> {
        self.current(|s| s.memory.clone())
    }
    fn processes(&mut self) -> Value<Vec<ProcessRecord>> {
        self.current(|s| s.processes.clone())
    }
    fn disks(&mut self) -> Value<Vec<DiskRecord>> {
        self.current(|s| s.disks.clone())
    }
    fn volumes(&mut self) -> Value<Vec<VolumeRecord>> {
        self.current(|s| s.volumes.clone())
    }
    fn net_ifs(&mut self) -> Value<Vec<NetIfRecord>> {
        self.current(|s| s.net_ifs.clone())
    }
    fn system(&mut self) -> Value<SystemInfo> {
        self.current(|s| s.system.clone())
    }
    fn provider_health(&mut self) -> Vec<HealthRecord> {
        self.current(|s| s.health.clone())
    }
    fn cpu_clock(&mut self) -> Value<CpuClock> {
        self.current(|s| s.cpu_clock.clone())
    }
    fn mem_hw(&mut self) -> Value<MemHw> {
        self.current(|s| s.mem_hw.clone())
    }
    fn gpus(&mut self) -> Value<Vec<GpuRecord>> {
        self.current(|s| s.gpus.clone())
    }
    fn npus(&mut self) -> Value<Vec<NpuRecord>> {
        self.current(|s| s.npus.clone())
    }
    fn sensors(&mut self) -> Value<Vec<SensorRecord>> {
        self.current(|s| s.sensors.clone())
    }
    fn power(&mut self) -> Value<PowerInfo> {
        self.current(|s| s.power.clone())
    }
    fn pressure_inputs(&mut self) -> Value<PressureInputs> {
        self.current(|s| s.pressure_inputs.clone())
    }
    fn disk_health(&mut self) -> Value<Vec<DiskHealthRecord>> {
        self.current(|s| s.disk_health.clone())
    }
    fn wifi(&mut self) -> Value<WifiInfo> {
        self.current(|s| s.wifi.clone())
    }
    fn process_network(&mut self) -> Value<ProcessNetSample> {
        self.current(|s| s.process_network.clone())
    }
    fn process_action(&mut self, key: ProcKey, action: ProcessAction) -> Result<(), State> {
        let mut script = lock(&self.script);
        script.action_calls.push((key, action));
        script.action_results.pop_front().unwrap_or(Err(State::NotSupported))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::Memory;

    #[test]
    fn new_calls_default_not_supported() {
        let mut p = NullProvider;
        assert_eq!(p.cpu_clock().state, State::NotSupported);
        assert_eq!(p.mem_hw().state, State::NotSupported);
        assert_eq!(p.gpus().state, State::NotSupported);
        assert_eq!(p.npus().state, State::NotSupported);
        assert_eq!(p.sensors().state, State::NotSupported);
        assert_eq!(p.power().state, State::NotSupported);
        assert_eq!(p.pressure_inputs().state, State::NotSupported);
        assert_eq!(p.disk_health().state, State::NotSupported);
        assert_eq!(p.wifi().state, State::NotSupported);
        assert_eq!(p.process_network().state, State::NotSupported);
        let key = ProcKey { pid: 1, start_time: 9 };
        assert_eq!(
            p.process_action(key, ProcessAction::Terminate),
            Err(State::NotSupported)
        );
        let mut boxed: Box<dyn Provider> = Box::new(NullProvider);
        assert_eq!(boxed.process_action(key, ProcessAction::Kill), Err(State::NotSupported));
    }

    #[test]
    fn fake_replays_new_calls() {
        use crate::raw::{GpuRecord, NetFlags};
        let s = RawSample {
            gpus: Value::ok(vec![GpuRecord {
                id: "gpu0".into(),
                ..GpuRecord::default()
            }]),
            ..RawSample::default()
        };
        let mut p = FakeProvider::new([s]);
        p.begin_tick();
        assert_eq!(p.gpus().value[0].id, "gpu0");
        assert_eq!(p.wifi().state, State::NotSupported);
        let f = NetFlags::LOSSY.with(NetFlags::DEGRADED);
        assert!(f.contains(NetFlags::LOSSY) && !f.contains(NetFlags::PARTIAL_COVERAGE));
    }

    #[test]
    fn fake_scripts_process_actions() {
        let mut p = FakeProvider::default();
        let h = p.handle();
        h.push_action_result(Ok(()));
        let (a, b) = (ProcKey { pid: 5, start_time: 50 }, ProcKey { pid: 6, start_time: 60 });
        assert_eq!(p.process_action(a, ProcessAction::Terminate), Ok(()));
        assert_eq!(p.process_action(b, ProcessAction::Kill), Err(State::NotSupported));
        // the recorded calls carry the full identity key
        assert_eq!(
            h.action_calls(),
            vec![(a, ProcessAction::Terminate), (b, ProcessAction::Kill)]
        );
    }

    #[test]
    fn null_provider_is_not_supported() {
        let mut p = NullProvider;
        assert_eq!(p.cpu_times().state, State::NotSupported);
        assert_eq!(p.processes().state, State::NotSupported);
        assert_eq!(p.system().state, State::NotSupported);
        assert!(p.provider_health().is_empty());
    }

    #[test]
    fn fake_replays_then_repeats_last() {
        let mem = |total| RawSample {
            memory: Value::ok(Memory {
                total: Value::ok(total),
                ..Memory::default()
            }),
            ..RawSample::default()
        };
        let mut p = FakeProvider::new([mem(1), mem(2)]);
        let h = p.handle();
        p.begin_tick();
        assert_eq!(p.memory().value.total, Value::ok(1));
        p.begin_tick();
        assert_eq!(p.memory().value.total, Value::ok(2));
        p.begin_tick();
        assert_eq!(p.memory().value.total, Value::ok(2));
        h.push(mem(3));
        p.begin_tick();
        assert_eq!(p.memory().value.total, Value::ok(3));
        assert_eq!(h.ticks(), 4);
    }
}
