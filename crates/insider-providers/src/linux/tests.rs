//! Real-machine invariants for the Linux provider.

use std::collections::{HashMap, HashSet};
use std::ffi::CStr;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command};
use std::time::Duration;

use insider_core::processes::ProcKey;
use insider_core::provider::Provider;
use insider_core::raw::{ProcStatus, ProcessAction, ProcessRecord};
use insider_core::value::State;

use super::LinuxProvider;

/// Polls of the real condition before a wait gives up.
const POLLS: u32 = 200;
const POLL_STEP: Duration = Duration::from_millis(10);

#[test]
fn cpu_times_monotonic() {
    let mut p = LinuxProvider::new();
    let a = p.cpu_times();
    let b = p.cpu_times();
    let (a, b) = (a.get().expect("cpu_times a"), b.get().expect("cpu_times b"));
    assert!(!a.per_cpu.is_empty());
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
    let mut p = LinuxProvider::new();
    let s = p.cpu_static().get().unwrap();
    let n = s.logical_count.get().unwrap();
    assert!(n >= 1);
    // SAFETY: sysconf has no memory preconditions.
    let online = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    assert_eq!(i64::from(n), online);
    assert_eq!(s.class_hint.len(), n as usize);
    match cpuinfo_model() {
        Some(want) => assert_eq!(s.model.get(), Some(want)),
        None => assert_eq!(s.model.state, State::Unavailable),
    }
}

/// The cpu model per the key priority, parsed from `/proc/cpuinfo` independently of the provider.
fn cpuinfo_model() -> Option<String> {
    let text = std::fs::read_to_string("/proc/cpuinfo").expect("cpuinfo");
    ["model name", "Hardware", "Model", "Processor"].iter().find_map(|key| {
        text.lines()
            .filter_map(|l| l.split_once(':'))
            .filter(|(k, _)| k.trim() == *key)
            .map(|(_, v)| v.trim())
            .find(|v| !v.is_empty())
            .map(str::to_string)
    })
}

#[test]
fn load_is_sane() {
    let mut p = LinuxProvider::new();
    let l = p.load().get().expect("load");
    for v in [&l.load1, &l.load5, &l.load15] {
        let v = v.get().unwrap();
        assert!(v.is_finite() && v >= 0.0, "{v}");
    }
    assert!(l.tasks.get().unwrap() >= 1);
}

#[test]
fn memory_matches_meminfo() {
    let mut p = LinuxProvider::new();
    let m = p.memory().get().expect("memory");
    let total = m.total.get().unwrap();
    assert_eq!(total, meminfo_total_kb() * 1024);
    let avail = m.available.get().unwrap();
    assert!(avail <= total);
    assert_eq!(m.wired.state, State::NotApplicable);
}

/// `MemTotal` from `/proc/meminfo`, kB.
fn meminfo_total_kb() -> u64 {
    let text = std::fs::read_to_string("/proc/meminfo").expect("meminfo");
    let line = text
        .lines()
        .find(|l| l.starts_with("MemTotal:"))
        .expect("MemTotal line");
    line["MemTotal:".len()..]
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .expect("MemTotal number")
}

#[test]
fn processes_include_self_and_init() {
    let mut p = LinuxProvider::new();
    let procs = p.processes().get().expect("processes");
    let me = std::process::id();
    let own = procs.iter().find(|r| r.pid == me).expect("own pid");
    let exe = std::env::current_exe().unwrap();
    let exe_name = exe.file_name().unwrap().to_string_lossy();
    assert_eq!(own.name.get().as_deref(), Some(exe_name.as_ref()));
    assert_eq!(own.path.get().as_deref(), exe.to_str());
    // SAFETY: getuid has no memory preconditions.
    let uid = unsafe { libc::getuid() };
    assert_eq!(own.uid.get(), Some(uid));
    assert_eq!(own.user.get(), Some(user_name(uid)));
    assert!(
        matches!(own.status, ProcStatus::Running | ProcStatus::Sleeping),
        "{:?}",
        own.status
    );
    assert!(own.mem.get().unwrap() > 0);
    assert!(own.threads.get().unwrap() >= 1);
    assert!(own.start_time > 0);
    // SAFETY: getppid has no memory preconditions.
    let ppid = unsafe { libc::getppid() };
    assert_eq!(own.ppid.get().map(i64::from), Some(i64::from(ppid)));
    assert!(procs.iter().any(|r| r.pid == 1), "pid 1 listed");
}

/// The passwd name of `uid`.
fn user_name(uid: libc::uid_t) -> String {
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: an all-zero passwd is a valid plain C struct.
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call and `buf.len()` is its true size.
    let rc = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) };
    assert!(rc == 0 && !out.is_null(), "getpwuid_r({uid}) failed");
    // SAFETY: on success `pw_name` points to a NUL-terminated string inside `buf`.
    unsafe { CStr::from_ptr(pw.pw_name) }.to_string_lossy().into_owned()
}

#[test]
fn processes_keep_identity_across_reads() {
    let mut p = LinuxProvider::new();
    let a = p.processes().get().expect("first read");
    let b = p.processes().get().expect("second read");
    let me = std::process::id();
    let key = |v: &[ProcessRecord]| v.iter().find(|r| r.pid == me).map(|r| r.start_time);
    assert!(key(&a).is_some_and(|s| s > 0));
    assert_eq!(key(&a), key(&b));
}

/// A `sleep 30` child that is killed and reaped on drop, even when a test fails.
struct Sleeper(Child);

impl Sleeper {
    fn spawn() -> Self {
        Sleeper(Command::new("sleep").arg("30").spawn().expect("spawn sleep"))
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        // already reaped is fine: both calls then fail harmlessly
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn suspend_resume_kill_child() {
    let mut child = Sleeper::spawn();
    let pid = child.pid();
    let mut p = LinuxProvider::new();
    let r = record_of(&mut p, pid);
    assert_eq!(r.name.get().as_deref(), Some("sleep"));
    let key = ProcKey::of(&r);
    // the child may still be exec'ing; wait until it sleeps before stopping it
    assert_eq!(wait_state(pid, 'S'), 'S');
    assert_eq!(p.process_action(key, ProcessAction::Suspend), Ok(()));
    assert_eq!(wait_state(pid, 'T'), 'T');
    assert_eq!(status_of(&mut p, pid), Some(ProcStatus::Stopped));
    assert_eq!(p.process_action(key, ProcessAction::Resume), Ok(()));
    assert_eq!(wait_state(pid, 'S'), 'S');
    assert_eq!(p.process_action(key, ProcessAction::Kill), Ok(()));
    let status = child.0.wait().expect("reap");
    assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
    assert_eq!(p.process_action(key, ProcessAction::Terminate), Err(State::Unavailable));
}

#[test]
fn wrong_start_time_is_refused() {
    let mut child = Sleeper::spawn();
    let pid = child.pid();
    let mut p = LinuxProvider::new();
    let key = ProcKey::of(&record_of(&mut p, pid));
    assert!(key.start_time > 0);
    let wrong = ProcKey {
        pid,
        start_time: key.start_time + 1,
    };
    assert_eq!(p.process_action(wrong, ProcessAction::Kill), Err(State::Unavailable));
    let unknown = ProcKey { pid, start_time: 0 };
    assert_eq!(p.process_action(unknown, ProcessAction::Kill), Err(State::Unavailable));
    // the child is untouched: no exit status is pending
    assert!(child.0.try_wait().expect("try_wait").is_none());
    assert_ne!(stat_state(pid), Some('Z'));
    assert_eq!(p.process_action(key, ProcessAction::Kill), Ok(()));
    let status = child.0.wait().expect("reap");
    assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
}

/// The record of `pid` from one process read.
fn record_of(p: &mut LinuxProvider, pid: u32) -> ProcessRecord {
    let procs = p.processes().get().expect("processes");
    procs.into_iter().find(|r| r.pid == pid).expect("child listed")
}

/// The provider's status for `pid` from one process read.
fn status_of(p: &mut LinuxProvider, pid: u32) -> Option<ProcStatus> {
    p.processes()
        .get()
        .and_then(|v| v.into_iter().find(|r| r.pid == pid))
        .map(|r| r.status)
}

/// The state char of `/proc/<pid>/stat`, read independently of the provider.
fn stat_state(pid: u32) -> Option<char> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm may hold ") " itself, so split after the last ')'
    let (_, rest) = text.rsplit_once(')')?;
    rest.trim_start().chars().next()
}

/// Polls the state of `pid` until it is `want` or the bound runs out; returns the last state seen.
fn wait_state(pid: u32, want: char) -> char {
    let mut last = '?';
    for _ in 0..POLLS {
        last = stat_state(pid).unwrap_or('?');
        if last == want {
            break;
        }
        std::thread::sleep(POLL_STEP);
    }
    last
}

#[test]
fn disks_listed_with_counters() {
    let mut p = LinuxProvider::new();
    let disks = p.disks().get().expect("disks");
    assert!(!disks.is_empty());
    let ids: HashSet<_> = disks.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids.len(), disks.len(), "disk ids unique");
    for d in &disks {
        assert!(d.read_bytes.is_ok(), "{} read_bytes {:?}", d.id, d.read_bytes.state);
        assert!(d.write_bytes.is_ok(), "{} write_bytes {:?}", d.id, d.write_bytes.state);
    }
}

#[test]
fn root_volume_present() {
    let mut p = LinuxProvider::new();
    let vols = p.volumes().get().expect("volumes");
    let boot = vols.iter().find(|v| v.boot).expect("boot volume");
    assert_eq!(boot.mount.get().as_deref(), Some("/"));
    let cap = boot.capacity.get().unwrap();
    assert!(cap > 0);
    assert!(boot.free.get().unwrap() <= cap);
}

#[test]
fn net_ifs_monotonic_without_loopback() {
    let mut p = LinuxProvider::new();
    let a = p.net_ifs().get().expect("net_ifs a");
    let b = p.net_ifs().get().expect("net_ifs b");
    assert!(a.iter().all(|i| i.name != "lo"), "lo excluded");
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
fn system_matches_kernel() {
    let mut p = LinuxProvider::new();
    let s = p.system().get().expect("system");
    let host = proc_text("/proc/sys/kernel/hostname");
    assert_eq!(s.hostname.get().as_deref(), Some(host.as_str()));
    let release = proc_text("/proc/sys/kernel/osrelease");
    assert_eq!(s.kernel_version.get().as_deref(), Some(release.as_str()));
    assert!(s.uptime_s.get().unwrap() > 0);
}

/// A one-line `/proc` file, trimmed.
fn proc_text(path: &str) -> String {
    std::fs::read_to_string(path).expect(path).trim().to_string()
}

#[test]
fn health_ok_after_one_read_each() {
    let mut p = LinuxProvider::new();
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
