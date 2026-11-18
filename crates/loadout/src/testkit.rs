//! Test fixtures shared by page and GUI tests: scripted samples run through the real engine.

use std::sync::Arc;
use std::time::Duration;

use loadout_core::engine::ManualClock;
use loadout_core::raw::{
    CpuCaches, CpuClock, CpuStatic, CpuTime, CpuTimes, DiskKind, DiskRecord, Memory, NetIfRecord, NetKind, ProcStatus,
    ProcessRecord, SystemInfo, VolumeRecord,
};
use loadout_core::{Engine, EngineConfig, FakeProvider, Frame as EngineFrame, History, RawSample, UpdateSpeed, Value};

pub const SEC: u64 = 1_000_000_000;

/// One engine frame (with the history at that point) per sample after the first, `step_ns` apart
/// on a manual clock starting at `start_ns`.
pub fn frames(samples: Vec<RawSample>, start_ns: u64, step_ns: u64) -> Vec<(EngineFrame, History)> {
    let clock = ManualClock::new(start_ns);
    let config = EngineConfig {
        speed: UpdateSpeed::Paused,
        clock: Arc::new(clock.clone()),
        ..EngineConfig::default()
    };
    let n = samples.len();
    let engine = Engine::start(Box::new(FakeProvider::new(samples)), config).unwrap();
    let wait = Duration::from_secs(10);
    engine.refresh();
    engine.recv_timeout(wait).expect("frame 1");
    let mut out = Vec::new();
    for _ in 1..n {
        clock.advance(step_ns);
        engine.refresh();
        let f = engine.recv_timeout(wait).expect("frame");
        out.push((f, engine.history().read().clone()));
    }
    engine.shutdown();
    out
}

pub fn disk(id: &str, read: u64, busy: u64) -> DiskRecord {
    DiskRecord {
        id: id.into(),
        model: Value::ok(format!("APPLE SSD {id}")),
        capacity: Value::ok(500 << 30),
        kind: Value::ok(DiskKind::Ssd),
        system: Value::ok(id == "disk0"),
        read_bytes: Value::ok(read),
        write_bytes: Value::ok(read / 2),
        reads: Value::ok(read / 4096),
        writes: Value::ok(read / 8192),
        read_time_ns: Value::ok(read),
        write_time_ns: Value::ok(read),
        busy_time_ns: Value::ok(busy),
        ..DiskRecord::default()
    }
}

pub fn iface(name: &str, kind: NetKind, rx: u64) -> NetIfRecord {
    NetIfRecord {
        name: name.into(),
        display_name: Value::ok(format!("{name} adapter")),
        kind: Value::ok(kind),
        up: Value::ok(true),
        mac: Value::ok("aa:bb:cc:dd:ee:ff".into()),
        ipv4: Value::ok(vec!["192.168.1.20".into()]),
        ipv6: Value::ok(vec!["fe80::1".into()]),
        link_speed_bps: Value::ok(1_000_000_000),
        rx_bytes: Value::ok(rx),
        tx_bytes: Value::ok(rx / 3),
        ..NetIfRecord::default()
    }
}

/// Step `k` of a four-core machine with the given disks and interfaces, constant rates.
pub fn device_sample(k: u64, disks: &[&str], nets: &[(&str, NetKind)]) -> RawSample {
    let cpu = |i: u64| {
        Value::ok(CpuTime {
            busy: k * (20 + 10 * i),
            kernel: k * 5,
            total: k * 100,
        })
    };
    RawSample {
        cpu_times: Value::ok(CpuTimes {
            per_cpu: (0..4).map(cpu).collect(),
            aggregate: Value::not_supported(),
        }),
        cpu_static: Value::ok(CpuStatic {
            logical_count: Value::ok(4),
            physical_count: Value::ok(4),
            class_hint: vec![Value::ok(2), Value::ok(2), Value::ok(1), Value::ok(1)],
            model: Value::ok("Test CPU M9".into()),
            caches: CpuCaches {
                l1i: Value::ok(128 << 10),
                l1d: Value::ok(64 << 10),
                l2: Value::ok(16 << 20),
                ..CpuCaches::default()
            },
            ..CpuStatic::default()
        }),
        cpu_clock: Value::ok(CpuClock {
            current_hz: Value::ok(3_200_000_000),
            ..CpuClock::default()
        }),
        memory: Value::ok(Memory {
            total: Value::ok(16 << 30),
            available: Value::ok(6 << 30),
            app: Value::ok(7 << 30),
            cached: Value::ok(3 << 30),
            compressed: Value::ok(1 << 30),
            wired: Value::ok(2 << 30),
            swap_used: Value::ok(1 << 29),
            swap_total: Value::ok(2 << 30),
            kernel_level: Value::ok(0),
            ..Memory::default()
        }),
        disks: Value::ok(disks.iter().map(|d| disk(d, (k * 50) << 20, k * 300_000_000)).collect()),
        volumes: Value::ok(vec![VolumeRecord {
            id: "vol0".into(),
            disk_id: Value::ok("disk0".into()),
            capacity: Value::ok(490 << 30),
            boot: true,
            ..VolumeRecord::default()
        }]),
        net_ifs: Value::ok(nets.iter().map(|(n, kind)| iface(n, *kind, k * (3 << 20))).collect()),
        system: Value::ok(SystemInfo {
            uptime_s: Value::ok(93_784),
            ..SystemInfo::default()
        }),
        ..RawSample::default()
    }
}

/// A running process with a path under `/usr/bin` and cumulative user time `cpu_ns`.
pub fn proc_record(pid: u32, ppid: u32, name: &str, mem: u64, cpu_ns: u64) -> ProcessRecord {
    ProcessRecord {
        pid,
        ppid: Value::ok(ppid),
        start_time: u64::from(pid) * 10,
        name: Value::ok(name.to_string()),
        path: Value::ok(format!("/usr/bin/{name}")),
        user: Value::ok("alice".to_string()),
        status: ProcStatus::Running,
        user_time_ns: Value::ok(cpu_ns),
        kernel_time_ns: Value::ok(0),
        mem: Value::ok(mem),
        threads: Value::ok(i64::from(pid)),
        io_read_bytes: Value::ok(u64::from(pid) * 1000),
        io_write_bytes: Value::ok(0),
        ..ProcessRecord::default()
    }
}
