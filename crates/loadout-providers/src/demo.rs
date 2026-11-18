//! `--demo`: a made-up machine with lively but fully deterministic readings. Every tick is a function
//! of the sample index and a fixed seed (integer hashing, no clock, no randomness), so two providers
//! ticked the same number of times return identical samples, on any OS. Nothing here touches the OS.

use loadout_core::processes::ProcKey;
use loadout_core::provider::{Provider, RawSample};
use loadout_core::raw::{
    AppGroup, CpuCaches, CpuClock, CpuStatic, CpuTime, CpuTimes, DiskKind, DiskRecord, Load, MemHw, Memory,
    NetIfRecord, NetKind, ProcCategory, ProcStatus, ProcessAction, ProcessRecord, SystemInfo, VolumeRecord,
};
use loadout_core::value::{State, Value};

const SEED: u64 = 0x1D5_1DE2_DE30;
const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;
/// cpu time units one logical cpu accrues per sample
const CPU_UNITS: u64 = 10_000;
/// performance cores first, then efficiency cores
const P_CORES: usize = 6;
const E_CORES: usize = 4;
const BOOT_UNIX_S: u64 = 1_767_000_000;
const UPTIME_S: u64 = 279_120;

/// The `--demo` provider. `step_ns` is the sampling interval the readings are made for (rates are
/// per-sample amounts ÷ step).
#[derive(Clone, Debug)]
pub struct DemoProvider {
    step_ns: u64,
    k: u64,
    cpu: Vec<CpuTime>,
    disks: Vec<(u64, u64, u64)>,
    nets: Vec<(u64, u64)>,
    procs: Vec<u64>,
    current: RawSample,
}

fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Uniform 0..1 for channel `ch` at lattice point `i`.
fn hash01(ch: u64, i: u64) -> f64 {
    (splitmix(SEED ^ splitmix(ch).wrapping_add(i)) >> 11) as f64 / (1u64 << 53) as f64
}

/// Smooth value noise 0..1: hashed points `period` samples apart, smoothstep between them.
fn wave(ch: u64, k: u64, period: u64) -> f64 {
    let (i, r) = (k / period, k % period);
    let t = r as f64 / period as f64;
    let t = t * t * (3.0 - 2.0 * t);
    let (a, b) = (hash01(ch, i), hash01(ch, i + 1));
    a + (b - a) * t
}

/// A slow swell plus a faster wobble, 0..1.
fn lively(ch: u64, k: u64) -> f64 {
    (0.65 * wave(ch, k, 40) + 0.35 * wave(ch.wrapping_add(7_777), k, 6)).clamp(0.0, 1.0)
}

/// Rare short bursts: 0 most of the time, up to 1 for a few samples.
fn burst(ch: u64, k: u64) -> f64 {
    let slot = k / 12;
    if hash01(ch ^ 0xB0057, slot) < 0.3 {
        let r = (k % 12) as f64;
        (1.0 - (r - 3.0).abs() / 4.0).max(0.0) * hash01(ch ^ 0xB0058, slot)
    } else {
        0.0
    }
}

struct Proc {
    pid: u32,
    ppid: u32,
    name: &'static str,
    path: &'static str,
    user: &'static str,
    category: ProcCategory,
    group: Option<(&'static str, &'static str)>,
    /// typical cpu share of one core, 0..1
    cpu: f64,
    /// typical resident memory, MiB
    mem_mib: u64,
    threads: i64,
}

/// A [`Proc`] row: pid, ppid, name, path, user, category, cpu share, MiB, threads.
macro_rules! p {
    ($pid:expr, $ppid:expr, $name:expr, $path:expr, $user:expr, $cat:expr, $cpu:expr, $mem:expr, $threads:expr $(,)?) => {
        Proc {
            pid: $pid,
            ppid: $ppid,
            name: $name,
            path: $path,
            user: $user,
            category: $cat,
            group: None,
            cpu: $cpu,
            mem_mib: $mem,
            threads: $threads,
        }
    };
}

const fn grouped(mut proc: Proc, key: &'static str, name: &'static str) -> Proc {
    proc.group = Some((key, name));
    proc
}

use ProcCategory::{Application as App, Background as Bg, Os};

const PROCS: &[Proc] = &[
    p!(0, 0, "kernel_task", "", "root", Os, 0.22, 48, 512),
    p!(1, 0, "launchd", "/sbin/launchd", "root", Os, 0.01, 22, 5),
    p!(88, 1, "logd", "/usr/libexec/logd", "root", Os, 0.02, 31, 6),
    p!(
        91,
        1,
        "WindowServer",
        "/System/Library/WindowServer",
        "_windowserver",
        Os,
        0.18,
        610,
        24,
    ),
    p!(97, 1, "mds", "/System/Library/mds", "root", Bg, 0.03, 96, 11),
    p!(
        104,
        1,
        "coreaudiod",
        "/usr/sbin/coreaudiod",
        "_coreaudiod",
        Os,
        0.02,
        18,
        9,
    ),
    p!(118, 1, "bluetoothd", "/usr/sbin/bluetoothd", "root", Os, 0.005, 14, 4),
    p!(132, 1, "cloudd", "/usr/libexec/cloudd", "demo", Bg, 0.01, 54, 8),
    p!(140, 1, "sshd", "/usr/sbin/sshd", "root", Bg, 0.0, 6, 1),
    p!(141, 1, "cron", "/usr/sbin/cron", "root", Bg, 0.0, 3, 1),
    p!(
        402,
        1,
        "loginwindow",
        "/System/Library/loginwindow",
        "demo",
        Os,
        0.005,
        72,
        4,
    ),
    p!(
        410,
        402,
        "Dock",
        "/System/Applications/Dock.app",
        "demo",
        App,
        0.01,
        120,
        6,
    ),
    p!(
        411,
        402,
        "Finder",
        "/System/Applications/Finder.app",
        "demo",
        App,
        0.02,
        210,
        9,
    ),
    p!(
        415,
        402,
        "Spotlight",
        "/System/Applications/Spotlight.app",
        "demo",
        Bg,
        0.005,
        64,
        5,
    ),
    grouped(
        p!(
            520,
            402,
            "Browser",
            "/Applications/Browser.app",
            "demo",
            App,
            0.12,
            820,
            38,
        ),
        "browser",
        "Browser",
    ),
    grouped(
        p!(
            521,
            520,
            "Browser Helper (GPU)",
            "/Applications/Browser.app/Helpers/gpu",
            "demo",
            App,
            0.15,
            540,
            22,
        ),
        "browser",
        "Browser",
    ),
    grouped(
        p!(
            522,
            520,
            "Browser Helper (Renderer)",
            "/Applications/Browser.app/Helpers/r1",
            "demo",
            App,
            0.25,
            760,
            19,
        ),
        "browser",
        "Browser",
    ),
    grouped(
        p!(
            523,
            520,
            "Browser Helper (Renderer)",
            "/Applications/Browser.app/Helpers/r2",
            "demo",
            App,
            0.06,
            380,
            17,
        ),
        "browser",
        "Browser",
    ),
    p!(
        530,
        402,
        "Mail",
        "/System/Applications/Mail.app",
        "demo",
        App,
        0.02,
        290,
        14,
    ),
    p!(
        531,
        402,
        "Music",
        "/System/Applications/Music.app",
        "demo",
        App,
        0.04,
        330,
        21,
    ),
    p!(
        540,
        402,
        "kitty",
        "/Applications/kitty.app/Contents/MacOS/kitty",
        "demo",
        App,
        0.05,
        180,
        12,
    ),
    p!(541, 540, "zsh", "/bin/zsh", "demo", Bg, 0.0, 8, 1),
    p!(
        560,
        541,
        "cargo",
        "/Users/demo/.cargo/bin/cargo",
        "demo",
        Bg,
        0.08,
        120,
        14,
    ),
    p!(
        561,
        560,
        "rustc",
        "/Users/demo/.rustup/bin/rustc",
        "demo",
        Bg,
        0.9,
        1450,
        16,
    ),
    p!(
        562,
        560,
        "rustc",
        "/Users/demo/.rustup/bin/rustc",
        "demo",
        Bg,
        0.7,
        980,
        16,
    ),
    p!(570, 540, "zsh", "/bin/zsh", "demo", Bg, 0.0, 8, 1),
    p!(571, 570, "vim", "/usr/bin/vim", "demo", Bg, 0.005, 26, 1),
    p!(
        600,
        402,
        "Notes",
        "/System/Applications/Notes.app",
        "demo",
        App,
        0.005,
        140,
        7,
    ),
    p!(
        610,
        402,
        "Calendar",
        "/System/Applications/Calendar.app",
        "demo",
        App,
        0.003,
        120,
        6,
    ),
    p!(620, 1, "backupd", "/System/Library/backupd", "root", Bg, 0.04, 88, 7),
    p!(630, 1, "syncd", "/usr/libexec/syncd", "demo", Bg, 0.01, 41, 5),
    p!(640, 1, "postgres", "/usr/local/bin/postgres", "demo", Bg, 0.03, 260, 8),
    p!(
        641,
        640,
        "postgres: writer",
        "/usr/local/bin/postgres",
        "demo",
        Bg,
        0.01,
        40,
        1,
    ),
    p!(
        642,
        640,
        "postgres: autovacuum",
        "/usr/local/bin/postgres",
        "demo",
        Bg,
        0.005,
        36,
        1,
    ),
];

/// A short-lived worker that comes and goes: present for 16 of every 30 samples, new pid each time.
const WORKER_CYCLE: u64 = 30;
const WORKER_LIFE: u64 = 16;

impl DemoProvider {
    pub fn new(step_ns: u64) -> Self {
        DemoProvider {
            step_ns: step_ns.max(1),
            k: 0,
            cpu: vec![CpuTime::default(); P_CORES + E_CORES],
            disks: vec![(0, 0, 0); 2],
            nets: vec![(0, 0); 4],
            procs: vec![0; PROCS.len() + 1],
            current: RawSample::default(),
        }
    }

    /// Samples taken so far.
    pub fn ticks(&self) -> u64 {
        self.k
    }

    /// The sample of the current tick (what the provider calls return).
    pub fn current(&self) -> &RawSample {
        &self.current
    }

    fn step_s(&self) -> f64 {
        self.step_ns as f64 / 1e9
    }

    fn advance(&mut self) {
        self.k += 1;
        let k = self.k;
        // the machine's overall activity drives every core, scaled by class
        let busy = lively(1, k);
        for (i, c) in self.cpu.iter_mut().enumerate() {
            let e = i >= P_CORES;
            let own = lively(100 + i as u64, k);
            let share = if e { 0.08 + 0.35 * own } else { 0.05 + 0.75 * busy * own };
            let share = (share + 0.4 * burst(200 + i as u64, k)).min(1.0);
            let b = (share * CPU_UNITS as f64) as u64;
            c.busy += b;
            c.kernel += b / 5;
            c.total += CPU_UNITS;
        }
        let step_s = self.step_s();
        let step_ns = self.step_ns as f64;
        let bytes = |amount: f64| (amount * step_s) as u64;
        for (i, d) in self.disks.iter_mut().enumerate() {
            let scale = if i == 0 { 420.0 } else { 90.0 } * MIB as f64;
            let r = scale * (0.05 * lively(300 + i as u64, k) + burst(310 + i as u64, k));
            let w = scale * (0.04 * lively(320 + i as u64, k) + 0.6 * burst(330 + i as u64, k));
            d.0 += bytes(r);
            d.1 += bytes(w);
            let active = ((r + w) / scale).min(1.0);
            d.2 += (active * step_ns) as u64;
        }
        for (i, n) in self.nets.iter_mut().enumerate() {
            let scale = [6.0 * MIB as f64, 2.0 * MIB as f64, 0.2 * MIB as f64, 0.5 * MIB as f64][i];
            n.0 += bytes(scale * (0.1 + 0.6 * lively(400 + i as u64, k) + 2.0 * burst(410 + i as u64, k)));
            n.1 += bytes(scale * (0.04 + 0.2 * lively(420 + i as u64, k) + 0.5 * burst(430 + i as u64, k)));
        }
        for (i, proc) in PROCS.iter().enumerate() {
            let wobble = 0.3 + 1.4 * lively(1000 + u64::from(proc.pid), k);
            self.procs[i] += (proc.cpu * wobble * self.step_ns as f64) as u64;
        }
        let worker = PROCS.len();
        if k.is_multiple_of(WORKER_CYCLE) {
            self.procs[worker] = 0;
        }
        self.procs[worker] += (0.6 * lively(1999, k) * self.step_ns as f64) as u64;
        self.current = self.sample();
    }

    fn sample(&self) -> RawSample {
        let k = self.k;
        RawSample {
            cpu_times: Value::ok(CpuTimes {
                per_cpu: self.cpu.iter().map(|c| Value::ok(*c)).collect(),
                aggregate: Value::not_supported(),
            }),
            cpu_static: Value::ok(cpu_static()),
            load: Value::ok(Load {
                load1: Value::ok(1.5 + 6.0 * lively(1, k)),
                load5: Value::ok(2.0 + 3.0 * wave(2, k, 200)),
                load15: Value::ok(2.4 + 1.5 * wave(3, k, 600)),
                runnable: Value::ok(2 + (6.0 * lively(1, k)) as u64),
                tasks: Value::ok(612),
                ..Load::default()
            }),
            memory: Value::ok(self.memory()),
            processes: Value::ok(self.processes()),
            disks: Value::ok(self.disks()),
            volumes: Value::ok(volumes()),
            net_ifs: Value::ok(self.net_ifs()),
            system: Value::ok(SystemInfo {
                boot_time_unix_s: Value::ok(BOOT_UNIX_S),
                uptime_s: Value::ok(UPTIME_S + k * self.step_ns / 1_000_000_000),
                hostname: Value::ok("demo-machine".into()),
                os_name: Value::ok("DemoOS".into()),
                os_version: Value::ok("1.0".into()),
                kernel_version: Value::ok("demo-1.0".into()),
            }),
            cpu_clock: Value::ok(self.cpu_clock()),
            mem_hw: Value::ok(MemHw {
                speed_mts: Value::ok(7500),
                slots_used: Value::ok(1),
                slots_total: Value::ok(1),
                form_factor: Value::ok("On package".into()),
                mem_type: Value::ok("LPDDR5X".into()),
                reserved: Value::ok(256 * MIB),
            }),
            ..RawSample::default()
        }
    }

    fn memory(&self) -> Memory {
        let k = self.k;
        let total = 32 * GIB;
        let app = 10 * GIB + (4.0 * GIB as f64 * wave(500, k, 90)) as u64;
        let wired = 3 * GIB + (0.5 * GIB as f64 * wave(501, k, 120)) as u64;
        let compressed = GIB + (GIB as f64 * wave(502, k, 150)) as u64;
        let cached = 6 * GIB + (2.0 * GIB as f64 * wave(503, k, 70)) as u64;
        Memory {
            total: Value::ok(total),
            available: Value::ok(total - app - wired - compressed),
            app: Value::ok(app),
            cached: Value::ok(cached),
            compressed: Value::ok(compressed),
            wired: Value::ok(wired),
            swap_used: Value::ok(GIB + (0.4 * GIB as f64 * wave(504, k, 300)) as u64),
            swap_total: Value::ok(4 * GIB),
            kernel_level: Value::ok(0),
            page_ins: Value::ok(1_200_000 + k * 40),
            page_outs: Value::ok(30_000 + k * 2),
            ..Memory::default()
        }
    }

    fn disks(&self) -> Vec<DiskRecord> {
        let meta = [
            ("disk0", "DEMO NVMe SSD 1TB", 1_000_204_886_016u64, true),
            ("disk2", "Portable USB SSD", 2_000_398_934_016, false),
        ];
        meta.iter()
            .zip(&self.disks)
            .map(|(&(id, model, capacity, system), &(r, w, busy))| DiskRecord {
                id: id.into(),
                name: Value::ok(id.into()),
                model: Value::ok(model.into()),
                vendor: Value::ok("Demo".into()),
                bus: Value::ok(if system { "PCIe" } else { "USB" }.into()),
                capacity: Value::ok(capacity),
                kind: Value::ok(DiskKind::Ssd),
                system: Value::ok(system),
                logical_block: Value::ok(4096),
                read_bytes: Value::ok(r),
                write_bytes: Value::ok(w),
                reads: Value::ok(r / 65_536),
                writes: Value::ok(w / 32_768),
                read_time_ns: Value::ok(busy / 2),
                write_time_ns: Value::ok(busy / 2),
                busy_time_ns: Value::ok(busy),
                ..DiskRecord::default()
            })
            .collect()
    }

    fn net_ifs(&self) -> Vec<NetIfRecord> {
        let meta = [
            (
                "en0",
                "Wi-Fi",
                NetKind::Wifi,
                1_200_000_000u64,
                "10.0.1.23",
                "fe80::1c2b:3a4d:5e6f:7081",
            ),
            (
                "en1",
                "Ethernet",
                NetKind::Ethernet,
                10_000_000_000,
                "192.168.8.40",
                "fe80::aa:bb",
            ),
            ("lo0", "Loopback", NetKind::Loopback, 0, "127.0.0.1", "::1"),
            ("utun0", "VPN", NetKind::Virtual, 0, "100.64.0.7", "fd7a::7"),
        ];
        meta.iter()
            .zip(&self.nets)
            .enumerate()
            .map(|(i, (&(name, display, kind, speed, v4, v6), &(rx, tx)))| NetIfRecord {
                name: name.into(),
                display_name: Value::ok(display.into()),
                kind: Value::ok(kind),
                up: Value::ok(true),
                mac: Value::ok(format!("02:de:00:00:00:{i:02x}")),
                ipv4: Value::ok(vec![v4.into()]),
                ipv6: Value::ok(vec![v6.into()]),
                link_speed_bps: if speed > 0 {
                    Value::ok(speed)
                } else {
                    Value::not_applicable()
                },
                rx_bytes: Value::ok(rx),
                tx_bytes: Value::ok(tx),
                rx_packets: Value::ok(rx / 1200),
                tx_packets: Value::ok(tx / 800),
            })
            .collect()
    }

    fn cpu_clock(&self) -> CpuClock {
        let k = self.k;
        let per: Vec<u64> = (0..P_CORES + E_CORES)
            .map(|i| {
                let (lo, hi) = if i < P_CORES {
                    (1_400_000_000.0, 4_500_000_000.0)
                } else {
                    (1_000_000_000.0, 2_800_000_000.0)
                };
                (lo + (hi - lo) * lively(600 + i as u64, k)) as u64 / 1_000_000 * 1_000_000
            })
            .collect();
        CpuClock {
            current_hz: Value::ok(per.iter().sum::<u64>() / per.len() as u64),
            per_cpu_hz: per.iter().map(|&h| Value::ok(h)).collect(),
            per_cpu_max_hz: (0..P_CORES + E_CORES)
                .map(|i| Value::ok(if i < P_CORES { 4_500_000_000 } else { 2_800_000_000 }))
                .collect(),
            ..CpuClock::default()
        }
    }

    fn processes(&self) -> Vec<ProcessRecord> {
        let k = self.k;
        let mut out: Vec<ProcessRecord> = PROCS
            .iter()
            .zip(&self.procs)
            .map(|(proc, &cpu_ns)| {
                let mem = (proc.mem_mib as f64 * (0.9 + 0.2 * wave(2000 + u64::from(proc.pid), k, 50))) as u64 * MIB;
                let busy = proc.cpu * lively(1000 + u64::from(proc.pid), k) > 0.05;
                record(
                    proc,
                    cpu_ns,
                    mem,
                    if busy {
                        ProcStatus::Running
                    } else {
                        ProcStatus::Sleeping
                    },
                )
            })
            .collect();
        let (cycle, age) = (k / WORKER_CYCLE, k % WORKER_CYCLE);
        if age < WORKER_LIFE {
            let pid = 7000 + (cycle % 900) as u32;
            let worker = p!(
                pid,
                97,
                "mds_worker",
                "/System/Library/mds_worker",
                "demo",
                Bg,
                0.6,
                70,
                4,
            );
            let mut r = record(
                &worker,
                self.procs[PROCS.len()],
                (60 + age * 3) * MIB,
                ProcStatus::Running,
            );
            r.start_time = 1_000_000 + cycle;
            r.started_at_unix_ns = Value::ok((BOOT_UNIX_S + UPTIME_S + cycle * WORKER_CYCLE) * 1_000_000_000);
            out.push(r);
        }
        out
    }

    fn reply(&self) -> Result<(), State> {
        Err(State::Error("demo: no real processes".into()))
    }
}

fn record(proc: &Proc, cpu_ns: u64, mem: u64, status: ProcStatus) -> ProcessRecord {
    let pid = u64::from(proc.pid);
    ProcessRecord {
        pid: proc.pid,
        ppid: Value::ok(proc.ppid),
        start_time: 100 + pid,
        started_at_unix_ns: Value::ok((BOOT_UNIX_S + pid * 37) * 1_000_000_000),
        name: Value::ok(proc.name.into()),
        path: if proc.path.is_empty() {
            Value::not_applicable()
        } else {
            Value::ok(proc.path.into())
        },
        cmdline: Value::ok(if proc.path.is_empty() { proc.name } else { proc.path }.into()),
        uid: Value::ok(match proc.user {
            "root" => 0,
            "demo" => 501,
            _ => 88,
        }),
        user: Value::ok(proc.user.into()),
        status,
        user_time_ns: Value::ok(cpu_ns - cpu_ns / 4),
        kernel_time_ns: Value::ok(cpu_ns / 4),
        mem: Value::ok(mem),
        mem_resident: Value::ok(mem),
        mem_virtual: Value::ok(mem * 4 + 400 * GIB),
        io_read_bytes: Value::ok(cpu_ns / 1000),
        io_write_bytes: Value::ok(cpu_ns / 3000),
        threads: Value::ok(proc.threads),
        priority: Value::ok(31),
        nice: Value::ok(0),
        arch: Value::ok("arm64".into()),
        category: proc.category,
        app_group: proc.group.map(|(key, name)| AppGroup {
            key: key.into(),
            name: name.into(),
        }),
        kernel_thread: Value::ok(proc.pid == 0),
        ..ProcessRecord::default()
    }
}

fn cpu_static() -> CpuStatic {
    let n = (P_CORES + E_CORES) as u32;
    CpuStatic {
        logical_count: Value::ok(n),
        physical_count: Value::ok(n),
        package_count: Value::ok(1),
        class_hint: (0..P_CORES + E_CORES)
            .map(|i| Value::ok(if i < P_CORES { 2 } else { 1 }))
            .collect(),
        model: Value::ok("Demo Silicon D1 Pro".into()),
        caches: CpuCaches {
            l1i: Value::ok(192 << 10),
            l1d: Value::ok(128 << 10),
            l2: Value::ok(16 * MIB),
            ..CpuCaches::default()
        },
        base_clock_hz: Value::ok(3_200_000_000),
        virt_supported: Value::ok(true),
        in_vm: Value::ok(false),
        ..CpuStatic::default()
    }
}

fn volumes() -> Vec<VolumeRecord> {
    let vol = |id: &str, name: &str, mount: &str, fs: &str, disk: &str, cap: u64, used: u64, boot| VolumeRecord {
        id: id.into(),
        name: Value::ok(name.into()),
        mount: Value::ok(mount.into()),
        fs: Value::ok(fs.into()),
        disk_id: Value::ok(disk.into()),
        capacity: Value::ok(cap),
        free: Value::ok(cap - used),
        used: Value::ok(used),
        boot,
    };
    vec![
        vol("vol0", "System", "/", "apfs", "disk0", 994 * GIB, 612 * GIB, true),
        vol(
            "vol1",
            "Archive",
            "/Volumes/Archive",
            "exfat",
            "disk2",
            1862 * GIB,
            1210 * GIB,
            false,
        ),
    ]
}

impl Provider for DemoProvider {
    fn begin_tick(&mut self) {
        self.advance();
    }
    fn cpu_times(&mut self) -> Value<CpuTimes> {
        self.current.cpu_times.clone()
    }
    fn cpu_static(&mut self) -> Value<CpuStatic> {
        self.current.cpu_static.clone()
    }
    fn load(&mut self) -> Value<Load> {
        self.current.load.clone()
    }
    fn memory(&mut self) -> Value<Memory> {
        self.current.memory.clone()
    }
    fn processes(&mut self) -> Value<Vec<ProcessRecord>> {
        self.current.processes.clone()
    }
    fn disks(&mut self) -> Value<Vec<DiskRecord>> {
        self.current.disks.clone()
    }
    fn volumes(&mut self) -> Value<Vec<VolumeRecord>> {
        self.current.volumes.clone()
    }
    fn net_ifs(&mut self) -> Value<Vec<NetIfRecord>> {
        self.current.net_ifs.clone()
    }
    fn system(&mut self) -> Value<SystemInfo> {
        self.current.system.clone()
    }
    fn cpu_clock(&mut self) -> Value<CpuClock> {
        self.current.cpu_clock.clone()
    }
    fn mem_hw(&mut self) -> Value<MemHw> {
        self.current.mem_hw.clone()
    }
    fn process_action(&mut self, key: ProcKey, action: ProcessAction) -> Result<(), State> {
        let _ = (key, action);
        self.reply()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: u64 = 500_000_000;

    fn ticked(n: u64) -> DemoProvider {
        let mut d = DemoProvider::new(STEP);
        for _ in 0..n {
            d.begin_tick();
        }
        d
    }

    #[test]
    fn same_index_same_sample() {
        for n in [1, 2, 17, 31, 300] {
            let (a, b) = (ticked(n), ticked(n));
            assert_eq!(a.ticks(), n);
            assert_eq!(a.current(), b.current(), "sample {n}");
        }
        assert_ne!(ticked(5).current(), ticked(6).current());
    }

    #[test]
    fn counters_never_go_back_and_cpus_stay_in_range() {
        let mut d = DemoProvider::new(STEP);
        let mut prev: Option<RawSample> = None;
        for _ in 0..400 {
            d.begin_tick();
            let s = d.current().clone();
            let cpus = &s.cpu_times.value.per_cpu;
            assert_eq!(cpus.len(), P_CORES + E_CORES);
            if let Some(p) = &prev {
                for (c, q) in cpus.iter().zip(&p.cpu_times.value.per_cpu) {
                    let (db, dt) = (c.value.busy - q.value.busy, c.value.total - q.value.total);
                    assert!(db <= dt && dt == CPU_UNITS);
                }
                for (a, b) in s.disks.value.iter().zip(&p.disks.value) {
                    assert!(a.read_bytes.value >= b.read_bytes.value);
                    assert!(a.busy_time_ns.value - b.busy_time_ns.value <= STEP);
                }
            }
            let m = &s.memory.value;
            assert!(m.available.value < m.total.value);
            prev = Some(s);
        }
    }

    #[test]
    fn the_worker_comes_and_goes() {
        let has = |n| {
            ticked(n)
                .current()
                .processes
                .value
                .iter()
                .any(|r| r.name.value == "mds_worker")
        };
        assert!(has(1));
        assert!(!has(WORKER_LIFE + 1));
        assert!(has(WORKER_CYCLE + 1));
    }

    #[test]
    fn actions_never_act() {
        let mut d = ticked(1);
        let key = ProcKey {
            pid: 561,
            start_time: 661,
        };
        assert!(matches!(d.process_action(key, ProcessAction::Kill), Err(State::Error(t)) if t.starts_with("demo")));
    }
}
