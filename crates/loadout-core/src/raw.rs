//! Raw provider input records, one per provider call.
//!
//! Every field that a provider may be unable to read is a [`Value`], so it can report
//! `not_supported`, `access_denied` etc. per field. `Value::default()` is `not_supported`, so records
//! can be built with `..Default::default()`.

use crate::value::Value;

/// Cumulative CPU time counters of one logical CPU (or the aggregate).
///
/// Any unit, monotonic, same unit within one CPU. The provider decides which OS states count as busy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTime {
    pub busy: u64,
    pub kernel: u64,
    pub total: u64,
}

/// Result of `cpu_times()`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CpuTimes {
    /// One entry per logical CPU, index = logical CPU number.
    pub per_cpu: Vec<Value<CpuTime>>,
    /// OS aggregate counter set; `not_supported` → the core sums per-CPU deltas.
    pub aggregate: Value<CpuTime>,
}

/// Core class after the shared rule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CoreClass {
    Performance,
    Efficiency,
    /// Not hybrid, unknown, or a middle class.
    #[default]
    None,
}

/// Cache sizes in bytes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CpuCaches {
    pub l1i: Value<u64>,
    pub l1d: Value<u64>,
    /// Combined L1, only where the OS gives no split.
    pub l1: Value<u64>,
    pub l2: Value<u64>,
    pub l3: Value<u64>,
}

/// Result of `cpu_static()` (may be cached by the provider).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CpuStatic {
    pub logical_count: Value<u32>,
    pub physical_count: Value<u32>,
    pub package_count: Value<u32>,
    /// Raw per-CPU class value (efficiency class, capacity or a P/E tag; higher = faster).
    /// The core maps it with [`crate::derive::core_classes`].
    pub class_hint: Vec<Value<i64>>,
    pub numa_node: Vec<Value<u32>>,
    pub model: Value<String>,
    pub caches: CpuCaches,
    pub base_clock_hz: Value<u64>,
    pub virt_supported: Value<bool>,
    pub in_vm: Value<bool>,
}

/// Result of `load()`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Load {
    pub load1: Value<f64>,
    pub load5: Value<f64>,
    pub load15: Value<f64>,
    pub runnable: Value<u64>,
    pub tasks: Value<u64>,
    /// Instant ready-thread queue length.
    pub queue_length: Value<f64>,
}

/// Result of `memory()`, all in bytes unless noted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Memory {
    /// Required.
    pub total: Value<u64>,
    /// Required; memory available to new work without swapping.
    pub available: Value<u64>,
    pub app: Value<u64>,
    pub cached: Value<u64>,
    pub compressed: Value<u64>,
    pub wired: Value<u64>,
    pub buffers: Value<u64>,
    pub shared: Value<u64>,
    pub slab: Value<u64>,
    pub committed: Value<u64>,
    pub commit_limit: Value<u64>,
    pub swap_used: Value<u64>,
    pub swap_total: Value<u64>,
    pub pagefile_used: Value<u64>,
    pub pagefile_total: Value<u64>,
    /// Kernel pressure level 0 / 1 / 2.
    pub kernel_level: Value<u8>,
    /// Memory stall share of the last 10 s, %.
    pub stall_pct: Value<f64>,
    /// Cumulative page-ins / page-outs (count).
    pub page_ins: Value<u64>,
    pub page_outs: Value<u64>,
}

/// Core process status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProcStatus {
    Running,
    Sleeping,
    Stopped,
    Suspended,
    NotResponding,
    Zombie,
    Exited,
    #[default]
    Unknown,
}

impl ProcStatus {
    pub fn label(self) -> &'static str {
        match self {
            ProcStatus::Running => "Running",
            ProcStatus::Sleeping => "Sleeping",
            ProcStatus::Stopped => "Stopped",
            ProcStatus::Suspended => "Suspended",
            ProcStatus::NotResponding => "Not responding",
            ProcStatus::Zombie => "Zombie",
            ProcStatus::Exited => "Exited",
            ProcStatus::Unknown => "Unknown",
        }
    }
}

/// Section of the process page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProcCategory {
    Application,
    #[default]
    Background,
    Os,
}

/// App group a process belongs to (platforms with app grouping).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct AppGroup {
    pub key: String,
    pub name: String,
}

/// One process per tick.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProcessRecord {
    pub pid: u32,
    pub ppid: Value<u32>,
    /// Opaque identity part; compared and ordered only.
    pub start_time: u64,
    /// Wall-clock start for display, ns since the Unix epoch.
    pub started_at_unix_ns: Value<u64>,
    pub name: Value<String>,
    pub path: Value<String>,
    pub cmdline: Value<String>,
    pub uid: Value<u32>,
    pub user: Value<String>,
    pub status: ProcStatus,
    /// Cumulative ns.
    pub user_time_ns: Value<u64>,
    /// Cumulative ns.
    pub kernel_time_ns: Value<u64>,
    /// Main memory figure (footprint / working set / resident; provider choice), bytes.
    pub mem: Value<u64>,
    pub mem_resident: Value<u64>,
    pub mem_peak: Value<u64>,
    pub mem_private: Value<u64>,
    pub mem_commit: Value<u64>,
    pub mem_virtual: Value<u64>,
    pub mem_shared: Value<u64>,
    pub mem_swap: Value<u64>,
    /// Cumulative bytes.
    pub io_read_bytes: Value<u64>,
    /// Cumulative bytes.
    pub io_write_bytes: Value<u64>,
    pub io_read_ops: Value<u64>,
    pub io_write_ops: Value<u64>,
    pub io_other_ops: Value<u64>,
    /// Raw thread count; negative is treated as 0.
    pub threads: Value<i64>,
    /// Handles (Windows) / open descriptors (Linux).
    pub handles: Value<u64>,
    pub page_faults: Value<u64>,
    pub priority: Value<i32>,
    pub base_priority: Value<i32>,
    pub nice: Value<i32>,
    pub arch: Value<String>,
    pub session: Value<u32>,
    pub cgroup: Value<String>,
    pub category: ProcCategory,
    pub app_group: Option<AppGroup>,
    pub kernel_thread: Value<bool>,
}

/// Disk medium.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DiskKind {
    Ssd,
    Hdd,
    #[default]
    Unknown,
}

/// One disk per tick: cumulative counters plus metadata.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiskRecord {
    /// Stable device id; the key of `disk[d]`.
    pub id: String,
    pub name: Value<String>,
    pub model: Value<String>,
    pub vendor: Value<String>,
    pub serial: Value<String>,
    pub bus: Value<String>,
    pub capacity: Value<u64>,
    pub kind: Value<DiskKind>,
    /// Backs the root / system volume.
    pub system: Value<bool>,
    pub logical_block: Value<u64>,
    /// Cumulative bytes.
    pub read_bytes: Value<u64>,
    /// Cumulative bytes.
    pub write_bytes: Value<u64>,
    /// Cumulative op counts.
    pub reads: Value<u64>,
    pub writes: Value<u64>,
    /// Cumulative op times, ns.
    pub read_time_ns: Value<u64>,
    pub write_time_ns: Value<u64>,
    /// Cumulative busy time, ns (provider derives it from an idle counter where needed).
    pub busy_time_ns: Value<u64>,
}

/// One mounted volume.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VolumeRecord {
    pub id: String,
    pub name: Value<String>,
    pub mount: Value<String>,
    pub fs: Value<String>,
    /// `id` of the owning disk.
    pub disk_id: Value<String>,
    pub capacity: Value<u64>,
    pub free: Value<u64>,
    pub used: Value<u64>,
    /// The boot (root) volume.
    pub boot: bool,
}

/// Interface kind. Loopback is excluded from totals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NetKind {
    Ethernet,
    Wifi,
    Cellular,
    Loopback,
    Virtual,
    #[default]
    Other,
}

/// One network interface per tick.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NetIfRecord {
    /// OS interface name; the key of `net[if]`.
    pub name: String,
    pub display_name: Value<String>,
    pub kind: Value<NetKind>,
    pub up: Value<bool>,
    pub mac: Value<String>,
    pub ipv4: Value<Vec<String>>,
    pub ipv6: Value<Vec<String>>,
    /// Link speed in bit/s.
    pub link_speed_bps: Value<u64>,
    /// Cumulative bytes.
    pub rx_bytes: Value<u64>,
    /// Cumulative bytes.
    pub tx_bytes: Value<u64>,
    pub rx_packets: Value<u64>,
    pub tx_packets: Value<u64>,
}

impl NetIfRecord {
    pub fn is_loopback(&self) -> bool {
        self.kind.get() == Some(NetKind::Loopback)
    }
}

/// System facts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemInfo {
    /// Boot time, seconds since the Unix epoch.
    pub boot_time_unix_s: Value<u64>,
    /// Integer seconds since boot.
    pub uptime_s: Value<u64>,
    pub hostname: Value<String>,
    pub os_name: Value<String>,
    pub os_version: Value<String>,
    pub kernel_version: Value<String>,
}

/// One provider-health record.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HealthRecord {
    /// Provider / collector name, e.g. `"processes"`.
    pub provider: String,
    pub state: crate::value::State,
    pub cause: Option<String>,
    pub native_error: Option<String>,
    pub consecutive_failures: u32,
    /// Age of the data shown, ns (for `stale` republish).
    pub data_age_ns: Option<u64>,
}

/// Result of `cpu_clock()`. A value of 0 means not reported.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CpuClock {
    /// Average current core clock, Hz; `not_supported` → the core averages `per_cpu_hz`.
    pub current_hz: Value<u64>,
    pub per_cpu_hz: Vec<Value<u64>>,
    pub per_cpu_max_hz: Vec<Value<u64>>,
    /// Windows only.
    pub per_cpu_parked: Vec<Value<bool>>,
    /// Processor policy in % of maximum performance (one OS form; the other is `not_applicable`).
    pub policy_min_perf_pct: Value<f64>,
    pub policy_max_perf_pct: Value<f64>,
    pub policy_epp_pct: Value<f64>,
    pub policy_min_clock_hz: Value<u64>,
    pub policy_max_clock_hz: Value<u64>,
    /// Energy-performance bias 0..15.
    pub policy_epb: Value<u8>,
}

/// Result of `mem_hw()` (static, may be cached).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemHw {
    /// Configured speed, MT/s.
    pub speed_mts: Value<u32>,
    pub slots_used: Value<u32>,
    pub slots_total: Value<u32>,
    pub form_factor: Value<String>,
    pub mem_type: Value<String>,
    /// Bytes reserved by firmware / hardware.
    pub reserved: Value<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GpuKind {
    Integrated,
    Discrete,
    #[default]
    Unknown,
}

/// One GPU engine: a driver percentage or a busy counter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuEngine {
    /// Engine type name ("3D", "copy", "compute", "video encode", …).
    pub name: String,
    /// Driver / summed percentage 0..100.
    pub pct: Value<f64>,
    /// Cumulative busy counter and the elapsed (or total-cycles) counter in the same unit.
    pub busy: Value<u64>,
    pub elapsed: Value<u64>,
}

/// One GPU adapter per tick.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuRecord {
    /// Stable OS id; the key of `gpu[n]`.
    pub id: String,
    pub name: Value<String>,
    pub vendor: Value<String>,
    pub kind: Value<GpuKind>,
    pub cores: Value<u32>,
    pub driver_version: Value<String>,
    pub driver_date: Value<String>,
    pub pci_location: Value<String>,
    pub pci_link: Value<String>,
    pub api_versions: Value<Vec<String>>,
    /// Overall utilisation from the driver, % (else the core takes max over engines).
    pub utilisation: Value<f64>,
    pub engines: Vec<GpuEngine>,
    pub video_encode: Value<f64>,
    pub video_decode: Value<f64>,
    pub renderer: Value<f64>,
    pub tiler: Value<f64>,
    pub mem_dedicated_used: Value<u64>,
    pub mem_dedicated_total: Value<u64>,
    pub mem_shared_used: Value<u64>,
    pub mem_shared_total: Value<u64>,
    pub mem_in_use: Value<u64>,
    pub mem_allocated: Value<u64>,
    pub clock_hz: Value<u64>,
    pub clock_max_hz: Value<u64>,
    pub mem_clock_hz: Value<u64>,
    pub mem_clock_max_hz: Value<u64>,
    pub temp_c: Value<f64>,
    pub temp_hotspot_c: Value<f64>,
    pub power_w: Value<f64>,
    pub power_limit_w: Value<f64>,
    /// Cumulative energy counter (scale to joules in `energy_scale`).
    pub energy: Value<u64>,
    pub energy_scale: Value<f64>,
    pub fan_rpm: Value<f64>,
    pub fan_pct: Value<f64>,
}

/// One NPU per tick.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NpuRecord {
    pub id: String,
    pub name: Value<String>,
    pub cores: Value<u32>,
    pub arch: Value<String>,
    /// Ready / Offline / Powered / Power gated.
    pub state: Value<String>,
    pub utilisation: Value<f64>,
    /// Residency counters: time in the active state and the sum over all states (same unit).
    pub residency_active: Value<u64>,
    pub residency_total: Value<u64>,
    /// Cumulative energy counter and its scale to joules.
    pub energy: Value<u64>,
    pub energy_scale: Value<f64>,
    pub mem_used: Value<u64>,
    pub mem_total: Value<u64>,
    pub temp_c: Value<f64>,
    pub clock_hz: Value<u64>,
    pub clock_max_hz: Value<u64>,
    pub mem_clock_hz: Value<u64>,
    pub mem_clock_max_hz: Value<u64>,
}

/// Device a sensor belongs to; ranks the hotspot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    CpuPackage,
    CpuCore,
    CpuCluster,
    LogicalProcessor,
    Motherboard,
    #[default]
    System,
    Memory,
    Gpu,
    Npu,
    StorageDevice,
    Volume,
    NetworkInterface,
    Battery,
}

impl DeviceKind {
    /// Hotspot rank (lower wins); `None` = excluded.
    pub fn hotspot_rank(self) -> Option<u8> {
        match self {
            DeviceKind::CpuPackage | DeviceKind::CpuCore | DeviceKind::CpuCluster | DeviceKind::LogicalProcessor => {
                Some(0)
            }
            DeviceKind::Motherboard => Some(1),
            DeviceKind::System => Some(2),
            _ => None,
        }
    }
}

/// Sensor class.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SensorClass {
    #[default]
    Temperature,
    Fan,
    Voltage,
    /// Clock sensor of a hardware monitor chip, Hz.
    Frequency,
    Power,
    Energy,
}

/// One sensor reading. Unit by class: °C, RPM, V, Hz, W, or (energy) raw counter × `energy_scale` J.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SensorRecord {
    /// Stable id; the key of `sensor[s]`.
    pub id: String,
    pub label: Value<String>,
    pub device_kind: DeviceKind,
    pub class: SensorClass,
    pub value: Value<f64>,
    /// Cumulative counter for the energy class.
    pub energy: Value<u64>,
    pub energy_scale: Value<f64>,
    /// Wrap range of the energy counter, when known.
    pub energy_range: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PowerSource {
    Ac,
    Battery,
    Ups,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BatteryRecord {
    pub id: String,
    pub charge_pct: Value<f64>,
    pub charging: Value<bool>,
    pub time_remaining_s: Value<u64>,
    pub cycle_count: Value<u32>,
    pub full_capacity: Value<u64>,
    pub design_capacity: Value<u64>,
    /// Discharge positive, W.
    pub power_w: Value<f64>,
}

/// Result of `power()`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PowerInfo {
    pub source: Value<PowerSource>,
    pub batteries: Vec<BatteryRecord>,
    /// Whole-machine power from the provider's first available source, W.
    pub system_w: Value<f64>,
    pub low_power_mode: Value<bool>,
    /// Component power (from OS telemetry; energy counters go through `sensors()`).
    pub cpu_package_w: Value<f64>,
    pub cpu_cores_w: Value<f64>,
    pub soc_w: Value<f64>,
    pub gpu_w: Value<f64>,
    pub npu_w: Value<f64>,
    pub dram_w: Value<f64>,
    pub cpu_limit_w: Value<f64>,
}

/// Result of `pressure_inputs()`: the platform's signal set.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PressureInputs {
    /// Load-like demand (1-min load or smoothed queue length), before ÷ logical CPUs.
    pub cpu_demand: Value<f64>,
    pub mem_footprint_pct: Value<f64>,
    /// Kernel memory-pressure level 0 / 1 / 2.
    pub mem_level: Value<u8>,
    pub mem_stall_pct: Value<f64>,
    /// Highest per-disk busy %.
    pub storage_busy_pct: Value<f64>,
    /// Pages/s, shown only.
    pub hard_faults_rate: Value<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DiskHealthStatus {
    Healthy,
    Warning,
    Unhealthy,
    Errors,
    #[default]
    Unknown,
}

/// One disk's health. Missing properties are `not_supported`, not zero.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiskHealthRecord {
    /// `id` of the disk.
    pub disk_id: String,
    pub health: Value<DiskHealthStatus>,
    pub temp_c: Value<f64>,
    pub temp_max_c: Value<f64>,
    pub life_used_pct: Value<f64>,
    pub spare_pct: Value<f64>,
    pub spare_threshold_pct: Value<f64>,
    pub power_on_s: Value<u64>,
    pub power_cycles: Value<u64>,
    pub unsafe_shutdowns: Value<u64>,
    pub media_errors: Value<u64>,
    pub error_log_entries: Value<u64>,
    pub read_errors_total: Value<u64>,
    pub read_errors_uncorrected: Value<u64>,
    pub write_errors_total: Value<u64>,
    pub write_errors_uncorrected: Value<u64>,
    pub data_read: Value<u64>,
    pub data_written: Value<u64>,
    pub host_reads: Value<u64>,
    pub host_writes: Value<u64>,
    /// NVMe temperature sensors 1..8, °C.
    pub temp_sensors_c: Vec<Value<f64>>,
    /// Named ATA attributes: (name, raw value).
    pub ata: Vec<(String, Value<u64>)>,
}

/// Result of `wifi()` for the associated interface.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WifiInfo {
    pub interface: String,
    pub ssid: Value<String>,
    /// Signal, %.
    pub signal_pct: Value<f64>,
    pub rssi_dbm: Value<f64>,
    pub noise_dbm: Value<f64>,
    pub frequency_hz: Value<u64>,
    pub channel: Value<u32>,
    pub phy_mode: Value<String>,
    /// Link transmit rate, bit/s.
    pub tx_rate_bps: Value<u64>,
}

/// Qualifiers of an `ok` network sample (bitset).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NetFlags(pub u8);

impl NetFlags {
    pub const PARTIAL_COVERAGE: NetFlags = NetFlags(1);
    pub const LOSSY: NetFlags = NetFlags(2);
    pub const DEGRADED: NetFlags = NetFlags(4);
    pub const CLOSED_CONNECTIONS_PARTIAL: NetFlags = NetFlags(8);

    pub fn contains(self, other: NetFlags) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn with(self, other: NetFlags) -> NetFlags {
        NetFlags(self.0 | other.0)
    }
}

/// Cumulative per-process network bytes since the collector started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcNetBytes {
    pub pid: u32,
    pub start_time: u64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

/// Result of `process_network()`; the outer `Value` state carries the collector state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProcessNetSample {
    /// Monotonic ns when the totals were taken.
    pub timestamp_ns: u64,
    pub flags: NetFlags,
    pub mechanism: String,
    pub coverage_tcp: bool,
    pub coverage_udp: bool,
    pub coverage_other_ip: bool,
    /// Only the caller's own processes are visible.
    pub own_user_only: bool,
    /// Bytes include the IP header (`l3`) rather than socket payload.
    pub l3_bytes: bool,
    pub procs: Vec<ProcNetBytes>,
    pub unattributed_rx: u64,
    pub unattributed_tx: u64,
    pub hint: Option<String>,
}

/// Abstract process actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProcessAction {
    /// Polite end ("End task", SIGTERM-like).
    Terminate,
    /// Forced end.
    Kill,
    Suspend,
    Resume,
    /// POSIX signal number (range per provider).
    Signal(i32),
    SetPriority(PriorityLevel),
}

/// Core priority levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PriorityLevel {
    Realtime,
    High,
    AboveNormal,
    Normal,
    BelowNormal,
    Low,
}
