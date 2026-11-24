//! Real-machine invariants for the Windows provider. Mirrors linux/tests.rs.

use std::collections::{HashMap, HashSet};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use loadout_core::processes::ProcKey;
use loadout_core::provider::Provider;
use loadout_core::raw::{PriorityLevel, ProcessAction, ProcessRecord};
use loadout_core::value::State;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD,
    THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenThread, ResumeThread, SuspendThread, THREAD_SUSPEND_RESUME,
};

use super::WindowsProvider;
use super::win::{OwnedHandle, filetime_100ns};

/// Bound on waiting for a real condition.
const DEADLINE: Duration = Duration::from_secs(5);
const POLL_STEP: Duration = Duration::from_millis(10);
/// `TerminateProcess(h, 1)`.
const KILL_CODE: i32 = 1;

fn logical_cpus() -> usize {
    std::thread::available_parallelism()
        .expect("available_parallelism")
        .get()
}

#[test]
fn cpu_times_monotonic() {
    let mut p = WindowsProvider::new();
    let a = p.cpu_times();
    let b = p.cpu_times();
    let (a, b) = (a.get().expect("cpu_times a"), b.get().expect("cpu_times b"));
    assert_eq!(a.per_cpu.len(), logical_cpus());
    assert_eq!(a.per_cpu.len(), b.per_cpu.len());
    for (x, y) in a.per_cpu.iter().zip(&b.per_cpu) {
        let (x, y) = (x.get().unwrap(), y.get().unwrap());
        assert!(y.busy >= x.busy && y.kernel >= x.kernel && y.total >= x.total);
        assert!(x.busy <= x.total && x.kernel <= x.busy);
    }
    let (x, y) = (a.aggregate.get().unwrap(), b.aggregate.get().unwrap());
    assert!(y.busy >= x.busy && y.kernel >= x.kernel && y.total >= x.total);
    assert!(x.busy <= x.total && x.kernel <= x.busy);
    assert!(x.total > 0);
}

#[test]
fn cpu_static_counts() {
    let mut p = WindowsProvider::new();
    let s = p.cpu_static().get().unwrap();
    let n = s.logical_count.get().unwrap();
    assert_eq!(usize::try_from(n).ok(), Some(logical_cpus()));
    assert_eq!(s.class_hint.len(), logical_cpus());
    let model = s.model.get().expect("cpu model");
    assert!(!model.trim().is_empty());
}

#[test]
fn memory_matches_global_status() {
    let mut p = WindowsProvider::new();
    let m = p.memory().get().expect("memory");
    let mut st = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `st` is a MEMORYSTATUSEX with dwLength set.
    assert_ne!(unsafe { GlobalMemoryStatusEx(&mut st) }, 0);
    let total = m.total.get().unwrap();
    assert_eq!(total, st.ullTotalPhys);
    assert!(m.available.get().unwrap() <= total);
    assert_eq!(m.wired.state, State::NotApplicable);
    let (committed, limit) = (m.committed.get().unwrap(), m.commit_limit.get().unwrap());
    assert!(committed > 0 && committed <= limit, "{committed} / {limit}");
    // no process table read yet
    assert_eq!(m.compressed.state, State::Unavailable);
}

#[test]
fn compressed_memory_from_process_table() {
    let mut p = WindowsProvider::new();
    let procs = p.processes().get().expect("processes");
    let m = p.memory().get().expect("memory");
    match procs
        .iter()
        .find(|r| r.name.get_ref().is_some_and(|n| n == "Memory Compression"))
    {
        Some(r) => assert_eq!(m.compressed, r.mem_resident),
        None => assert_eq!(m.compressed.state, State::NotSupported),
    }
}

#[test]
fn processes_include_self_and_system() {
    let mut p = WindowsProvider::new();
    let procs = p.processes().get().expect("processes");
    let me = std::process::id();
    let own = procs.iter().find(|r| r.pid == me).expect("own pid");
    let exe = std::env::current_exe().unwrap();
    let exe_name = exe.file_name().unwrap().to_string_lossy();
    let name = own.name.get().expect("own name");
    assert!(name.eq_ignore_ascii_case(&exe_name), "{name} vs {exe_name}");
    let path = own.path.get().expect("own path");
    assert!(path.eq_ignore_ascii_case(exe.to_str().unwrap()), "{path} vs {exe:?}");
    assert!(own.user.get().is_some_and(|u| !u.is_empty()), "{:?}", own.user);
    assert!(own.mem.get().unwrap() > 0);
    assert!(own.threads.get().unwrap() >= 1);
    assert_eq!(own.start_time, own_creation_time());
    let started = own.started_at_unix_ns.get().unwrap();
    assert!(started > 0 && started <= now_unix_ns());
    assert_eq!(own.ppid.get(), Some(parent_pid(me)));
    let mut session = 0u32;
    // SAFETY: `session` is a valid out pointer.
    assert_ne!(unsafe { ProcessIdToSessionId(me, &mut session) }, 0);
    assert_eq!(own.session.get(), Some(session));
    assert!(
        own.priority.is_ok() && own.arch.is_ok(),
        "{:?} {:?}",
        own.priority,
        own.arch
    );
    let name_of = |pid| procs.iter().find(|r| r.pid == pid).and_then(|r| r.name.get());
    assert_eq!(name_of(0).as_deref(), Some("System Idle Process"));
    assert_eq!(name_of(4).as_deref(), Some("System"));
    // a running Windows always has services in a svchost
    assert!(
        procs
            .iter()
            .any(|r| r.name.get_ref().is_some_and(|n| n.starts_with("svchost.exe - "))),
        "no svchost row names its services"
    );
}

/// This process's creation time, read independently of the provider.
fn own_creation_time() -> u64 {
    let mut t = [FILETIME::default(); 4];
    let [c, e, k, u] = &mut t;
    // SAFETY: the pseudo handle needs no closing; the four out pointers are valid.
    assert_ne!(unsafe { GetProcessTimes(GetCurrentProcess(), c, e, k, u) }, 0);
    filetime_100ns(c)
}

fn now_unix_ns() -> u64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    u64::try_from(d.as_nanos()).unwrap()
}

/// The parent of `pid` per a Toolhelp snapshot.
fn parent_pid(pid: u32) -> u32 {
    // SAFETY: no memory preconditions.
    let snap = OwnedHandle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }).expect("snapshot");
    let mut e = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `snap` is a process snapshot; `e.dwSize` is set.
    let mut more = unsafe { Process32FirstW(snap.raw(), &mut e) } != 0;
    while more {
        if e.th32ProcessID == pid {
            return e.th32ParentProcessID;
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snap.raw(), &mut e) } != 0;
    }
    panic!("pid {pid} not in snapshot");
}

#[test]
fn processes_keep_identity_across_reads() {
    let mut p = WindowsProvider::new();
    let a = p.processes().get().expect("first read");
    let b = p.processes().get().expect("second read");
    let me = std::process::id();
    let key = |v: &[ProcessRecord]| v.iter().find(|r| r.pid == me).map(|r| r.start_time);
    assert!(key(&a).is_some_and(|s| s > 0));
    assert_eq!(key(&a), key(&b));
}

/// A long `ping` child that is killed and reaped on drop, even when a test fails.
struct Pinger(Child);

impl Pinger {
    fn spawn() -> Self {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let child = Command::new(format!("{root}\\System32\\PING.EXE"))
            .args(["-n", "60", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn ping");
        Pinger(child)
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Pinger {
    fn drop(&mut self) {
        // already exited is fine: both calls then fail harmlessly
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Each thread's suspend count of `pid`: suspend (returns the previous count), then resume at once.
fn suspend_counts(pid: u32) -> Vec<u32> {
    // SAFETY: no memory preconditions.
    let snap = OwnedHandle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }).expect("snapshot");
    let mut e = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut out = Vec::new();
    // SAFETY: `snap` is a thread snapshot; `e.dwSize` is set.
    let mut more = unsafe { Thread32First(snap.raw(), &mut e) } != 0;
    while more {
        if e.th32OwnerProcessID == pid {
            // SAFETY: no memory preconditions; the handle is owned by the guard.
            let t = OwnedHandle::new(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, e.th32ThreadID) });
            if let Some(t) = t {
                // SAFETY: `t` is an open thread handle with THREAD_SUSPEND_RESUME.
                let prev = unsafe { SuspendThread(t.raw()) };
                if prev != u32::MAX {
                    // SAFETY: undoes the suspend above on the same handle.
                    unsafe { ResumeThread(t.raw()) };
                    out.push(prev);
                }
            }
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snap.raw(), &mut e) } != 0;
    }
    out
}

/// `Some(true)` when every thread of `pid` is suspended, `Some(false)` when none is, else `None`.
fn suspended(pid: u32) -> Option<bool> {
    let counts = suspend_counts(pid);
    if counts.is_empty() {
        None
    } else if counts.iter().all(|&c| c > 0) {
        Some(true)
    } else if counts.iter().all(|&c| c == 0) {
        Some(false)
    } else {
        None
    }
}

/// Polls until the suspension state of `pid` is `want` or the deadline passes; returns the last state seen.
fn wait_suspended(pid: u32, want: bool) -> Option<bool> {
    let end = Instant::now() + DEADLINE;
    loop {
        let now = suspended(pid);
        if now == Some(want) || Instant::now() >= end {
            return now;
        }
        std::thread::sleep(POLL_STEP);
    }
}

/// The record of `pid` from one process read.
fn record_of(p: &mut WindowsProvider, pid: u32) -> ProcessRecord {
    let procs = p.processes().get().expect("processes");
    procs.into_iter().find(|r| r.pid == pid).expect("child listed")
}

#[test]
fn suspend_resume_kill_child() {
    let mut child = Pinger::spawn();
    let pid = child.pid();
    let mut p = WindowsProvider::new();
    let r = record_of(&mut p, pid);
    let name = r.name.get().unwrap();
    assert!(name.eq_ignore_ascii_case("ping.exe"), "{name}");
    let key = ProcKey::of(&r);
    assert_eq!(wait_suspended(pid, false), Some(false), "child starts running");
    assert_eq!(p.process_action(key, ProcessAction::Suspend), Ok(()));
    assert_eq!(wait_suspended(pid, true), Some(true), "suspended");
    assert_eq!(p.process_action(key, ProcessAction::Resume), Ok(()));
    assert_eq!(wait_suspended(pid, false), Some(false), "resumed");
    assert_eq!(p.process_action(key, ProcessAction::Kill), Ok(()));
    let status = child.0.wait().expect("reap");
    assert_eq!(status.code(), Some(KILL_CODE), "{status:?}");
    // still referenced by `child`, but exited
    assert_eq!(p.process_action(key, ProcessAction::Terminate), Err(State::Unavailable));
}

#[test]
fn set_priority_reads_back() {
    let child = Pinger::spawn();
    let pid = child.pid();
    let mut p = WindowsProvider::new();
    let key = ProcKey::of(&record_of(&mut p, pid));
    // base levels of the classes.
    for (level, base) in [
        (PriorityLevel::BelowNormal, 6),
        (PriorityLevel::High, 13),
        (PriorityLevel::Normal, 8),
    ] {
        assert_eq!(
            p.process_action(key, ProcessAction::SetPriority(level)),
            Ok(()),
            "{level:?}"
        );
        assert_eq!(record_of(&mut p, pid).priority.get(), Some(base), "{level:?}");
    }
    assert_eq!(
        p.process_action(key, ProcessAction::Signal(15)),
        Err(State::NotSupported)
    );
}

#[test]
fn wrong_start_time_is_refused() {
    let mut child = Pinger::spawn();
    let pid = child.pid();
    let mut p = WindowsProvider::new();
    let key = ProcKey::of(&record_of(&mut p, pid));
    assert!(key.start_time > 0);
    let wrong = ProcKey {
        pid,
        start_time: key.start_time + 1,
    };
    assert_eq!(p.process_action(wrong, ProcessAction::Kill), Err(State::Unavailable));
    let unknown = ProcKey { pid, start_time: 0 };
    assert_eq!(p.process_action(unknown, ProcessAction::Kill), Err(State::Unavailable));
    // the child is untouched
    assert!(child.0.try_wait().expect("try_wait").is_none());
    assert_eq!(p.process_action(key, ProcessAction::Kill), Ok(()));
    let status = child.0.wait().expect("reap");
    assert_eq!(status.code(), Some(KILL_CODE), "{status:?}");
}

#[test]
fn system_pids_refused() {
    let mut p = WindowsProvider::new();
    let procs = p.processes().get().expect("processes");
    for pid in [0, 4] {
        let key = ProcKey::of(procs.iter().find(|r| r.pid == pid).expect("system pid listed"));
        assert_eq!(p.process_action(key, ProcessAction::Kill), Err(State::AccessDenied));
    }
}

#[test]
fn disks_listed_with_counters() {
    let mut p = WindowsProvider::new();
    let disks = p.disks().get().expect("disks");
    assert!(!disks.is_empty());
    let ids: HashSet<_> = disks.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids.len(), disks.len(), "disk ids unique");
    for d in &disks {
        assert!(d.read_bytes.is_ok(), "{} read_bytes {:?}", d.id, d.read_bytes.state);
        assert!(d.write_bytes.is_ok(), "{} write_bytes {:?}", d.id, d.write_bytes.state);
    }
    assert!(disks.iter().any(|d| d.system.get() == Some(true)), "system disk");
}

#[test]
fn system_volume_is_boot() {
    let mut p = WindowsProvider::new();
    let vols = p.volumes().get().expect("volumes");
    let root = std::env::var("SystemRoot").expect("SystemRoot");
    let drive = format!("{}\\", &root[..2]);
    let boot: Vec<_> = vols.iter().filter(|v| v.boot).collect();
    assert_eq!(boot.len(), 1, "one boot volume");
    let mount = boot[0].mount.get().expect("boot mount");
    assert!(mount.eq_ignore_ascii_case(&drive), "{mount} vs {drive}");
    let cap = boot[0].capacity.get().unwrap();
    assert!(cap > 0);
    assert!(boot[0].free.get().unwrap() <= cap);
}

#[test]
fn net_ifs_monotonic_without_loopback() {
    let mut p = WindowsProvider::new();
    let a = p.net_ifs().get().expect("net_ifs a");
    let b = p.net_ifs().get().expect("net_ifs b");
    assert!(!a.is_empty(), "at least one interface");
    assert!(a.iter().all(|i| !i.is_loopback()), "loopback excluded");
    assert!(a.iter().all(|i| i.up.get() == Some(true)), "only up interfaces");
    let names: HashSet<_> = a.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names.len(), a.len(), "interface names unique");
    let before: HashMap<_, _> = a.iter().map(|i| (i.name.as_str(), i)).collect();
    for y in &b {
        let Some(x) = before.get(y.name.as_str()) else {
            continue;
        };
        let name = &y.name;
        assert!(x.rx_bytes.is_ok() && y.rx_bytes.is_ok(), "{name} rx state");
        assert!(x.tx_bytes.is_ok() && y.tx_bytes.is_ok(), "{name} tx state");
        let (rx0, rx1) = (x.rx_bytes.value, y.rx_bytes.value);
        let (tx0, tx1) = (x.tx_bytes.value, y.tx_bytes.value);
        assert!(rx1 >= rx0, "{name} rx {rx0} → {rx1}");
        assert!(tx1 >= tx0, "{name} tx {tx0} → {tx1}");
    }
}

#[test]
fn system_info_sane() {
    let mut p = WindowsProvider::new();
    let s = p.system().get().expect("system");
    let os = s.os_name.get().expect("os name");
    assert!(os.starts_with("Windows"), "{os}");
    assert!(s.hostname.get().is_some_and(|h| !h.is_empty()));
    assert!(s.kernel_version.get().is_some_and(|k| !k.is_empty()));
    assert!(s.uptime_s.get().unwrap() > 0);
}

#[test]
fn health_ok_after_one_read_each() {
    let mut p = WindowsProvider::new();
    let _ = p.cpu_times();
    let _ = p.cpu_static();
    let _ = p.load();
    let _ = p.memory();
    let _ = p.processes();
    let _ = p.disks();
    let _ = p.volumes();
    let _ = p.net_ifs();
    let _ = p.system();
    let health = p.provider_health();
    assert!(!health.is_empty());
    for h in &health {
        assert_eq!(h.state, State::Ok, "{} {:?}", h.provider, h.cause);
        assert_eq!(h.consecutive_failures, 0, "{}", h.provider);
    }
}
