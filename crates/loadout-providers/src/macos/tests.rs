//! Real-machine invariants for the macOS provider.

use std::process::Command;

use loadout_core::processes::ProcKey;
use loadout_core::provider::Provider;
use loadout_core::raw::{NetKind, ProcStatus, ProcessAction};
use loadout_core::value::State;

use super::MacProvider;
use super::sys::sysctl_u64;

#[test]
fn cpu_times_monotonic() {
    let mut p = MacProvider::new();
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
    assert!(x.total > 0);
}

#[test]
fn cpu_static_counts() {
    let mut p = MacProvider::new();
    let s = p.cpu_static().get().unwrap();
    let n = s.logical_count.get().unwrap();
    assert!(n >= 1);
    assert_eq!(s.class_hint.len(), n as usize);
    assert!(s.model.get().is_some_and(|m| !m.is_empty()));
}

#[test]
fn memory_matches_memsize() {
    let mut p = MacProvider::new();
    let m = p.memory().get().expect("memory");
    let total = m.total.get().unwrap();
    assert_eq!(total, sysctl_u64("hw.memsize").unwrap());
    let avail = m.available.get().unwrap();
    assert!(avail <= total);
    let used = total - avail;
    assert!(used <= total && used > 0);
    assert!(m.wired.get().unwrap() <= total);
    assert!(m.compressed.get().unwrap() <= used);
}

#[test]
fn processes_include_self_and_launchd() {
    let mut p = MacProvider::new();
    let procs = p.processes().get().expect("processes");
    let me = std::process::id();
    let own = procs.iter().find(|r| r.pid == me).expect("own pid");
    let exe = std::env::current_exe().unwrap();
    let exe_name = exe.file_name().unwrap().to_string_lossy();
    let name = own.name.get().unwrap();
    assert!(
        exe_name.starts_with(&name) || name.starts_with(exe_name.as_ref()),
        "{name} vs {exe_name}"
    );
    assert!(own.user_time_ns.get().is_some());
    assert!(own.mem.get().unwrap() > 0);
    assert!(own.threads.get().unwrap() >= 1);
    let launchd = procs.iter().find(|r| r.pid == 1).expect("launchd");
    assert_eq!(launchd.name.get().as_deref(), Some("launchd"));
    assert_eq!(launchd.uid.get(), Some(0));
}

#[test]
fn processes_keep_identity_across_reads() {
    let mut p = MacProvider::new();
    let a = p.processes().get().expect("first read");
    let b = p.processes().get().expect("second read");
    let me = std::process::id();
    let key = |v: &[loadout_core::raw::ProcessRecord]| v.iter().find(|r| r.pid == me).map(|r| r.start_time);
    assert!(key(&a).is_some_and(|s| s > 0));
    assert_eq!(key(&a), key(&b));
}

#[test]
fn suspend_resume_kill_child() {
    let mut child = Command::new("sleep").arg("30").spawn().expect("spawn sleep");
    let pid = child.id();
    let mut p = MacProvider::new();
    let key = key_of(&mut p, pid);
    assert_eq!(p.process_action(key, ProcessAction::Suspend), Ok(()));
    let st = wait_child(pid, libc::WUNTRACED);
    assert!(libc::WIFSTOPPED(st), "waitpid status {st:#x}");
    assert_eq!(status_of(&mut p, pid), Some(ProcStatus::Stopped));
    assert_eq!(p.process_action(key, ProcessAction::Resume), Ok(()));
    let st = wait_child(pid, libc::WCONTINUED);
    assert!(libc::WIFCONTINUED(st), "waitpid status {st:#x}");
    let resumed = status_of(&mut p, pid);
    assert!(resumed.is_some_and(|s| s != ProcStatus::Stopped), "{resumed:?}");
    assert_eq!(p.process_action(key, ProcessAction::Kill), Ok(()));
    let status = child.wait().expect("reap");
    assert!(!status.success());
    assert_eq!(p.process_action(key, ProcessAction::Terminate), Err(State::Unavailable));
}

#[test]
fn stale_start_time_is_refused() {
    let mut child = Command::new("sleep").arg("30").spawn().expect("spawn sleep");
    let pid = child.id();
    let mut p = MacProvider::new();
    let key = key_of(&mut p, pid);
    assert!(key.start_time > 0);
    let wrong = ProcKey {
        pid,
        start_time: key.start_time - 1,
    };
    assert_eq!(p.process_action(wrong, ProcessAction::Kill), Err(State::Unavailable));
    let unknown = ProcKey { pid, start_time: 0 };
    assert_eq!(p.process_action(unknown, ProcessAction::Kill), Err(State::Unavailable));
    // the child is untouched: no exit status is pending
    assert!(child.try_wait().expect("try_wait").is_none());
    assert_eq!(status_of(&mut p, pid).map(|s| s != ProcStatus::Zombie), Some(true));
    assert_eq!(p.process_action(key, ProcessAction::Kill), Ok(()));
    assert!(!child.wait().expect("reap").success());
}

/// The identity key of `pid` from one process read.
fn key_of(p: &mut MacProvider, pid: u32) -> ProcKey {
    let procs = p.processes().get().expect("processes");
    let r = procs.iter().find(|r| r.pid == pid).expect("child listed");
    ProcKey::of(r)
}

/// Blocks until the kernel reports a state change of child `pid` matching `flags`; does not reap.
fn wait_child(pid: u32, flags: libc::c_int) -> libc::c_int {
    let mut st: libc::c_int = 0;
    // SAFETY: `st` is a valid out pointer and `pid` is our own child.
    let rc = unsafe { libc::waitpid(pid as libc::pid_t, &mut st, flags) };
    assert_eq!(rc, pid as libc::pid_t, "waitpid failed");
    st
}

/// The provider's status for `pid` from one process read.
fn status_of(p: &mut MacProvider, pid: u32) -> Option<ProcStatus> {
    p.processes()
        .get()
        .and_then(|v| v.into_iter().find(|r| r.pid == pid))
        .map(|r| r.status)
}

#[test]
fn a_disk_has_reads() {
    let mut p = MacProvider::new();
    let disks = p.disks().get().expect("disks");
    assert!(disks.iter().any(|d| d.reads.get().unwrap_or(0) > 0));
    assert!(disks.iter().any(|d| d.system.get() == Some(true)));
    let system = disks.iter().find(|d| d.system.get() == Some(true)).unwrap();
    let vols = p.volumes().get().expect("volumes");
    let boot = vols.iter().find(|v| v.boot).expect("boot volume");
    assert_eq!(boot.disk_id.get().as_deref(), Some(system.id.as_str()));
}

#[test]
fn loopback_present() {
    let mut p = MacProvider::new();
    let ifs = p.net_ifs().get().expect("net_ifs");
    let lo = ifs.iter().find(|i| i.name == "lo0").expect("lo0");
    assert_eq!(lo.kind.get(), Some(NetKind::Loopback));
    assert!(lo.ipv4.get().unwrap().iter().any(|a| a == "127.0.0.1"));
}

#[test]
fn uptime_positive() {
    let mut p = MacProvider::new();
    let s = p.system().get().unwrap();
    assert!(s.uptime_s.get().unwrap() > 0);
    assert!(s.boot_time_unix_s.get().unwrap() > 0);
    assert!(s.os_version.get().is_some());
}
