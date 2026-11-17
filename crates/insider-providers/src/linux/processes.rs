//! Process table.

use std::io;
use std::os::unix::fs::MetadataExt;

use insider_core::raw::{ProcCategory, ProcStatus, ProcessRecord};
use insider_core::value::{State, Value};

use super::procfs::{io_state, kv_space_u64, kv_u64, read_capped};
use crate::unix::UserNames;

const PID_LIMIT: usize = 131_069;
const FD_LIMIT: u64 = 131_072;
const STAT_MAX: u64 = 64 * 1024;
const STATUS_MAX: u64 = 256 * 1024;
const IO_MAX: u64 = 64 * 1024;
const CGROUP_MAX: u64 = 64 * 1024;
const PF_KTHREAD: u64 = 0x0020_0000;
const STAT_MIN_TOKENS: usize = 21;
const DELETED: &str = " (deleted)";

/// The fields kept from `/proc/<pid>/stat`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stat {
    pub comm: String,
    pub state: char,
    pub ppid: u32,
    pub flags: u64,
    pub minflt: u64,
    pub majflt: u64,
    pub utime: u64,
    pub stime: u64,
    pub priority: i32,
    pub nice: i32,
    pub threads: u32,
    pub start: u64,
    pub vsize: u64,
    pub rss: Option<u64>,
}

pub fn parse_stat(text: &str) -> Option<Stat> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let comm = text.get(open + 1..close)?.to_string();
    let tok: Vec<&str> = text[close + 1..].split_ascii_whitespace().collect();
    if tok.len() < STAT_MIN_TOKENS {
        return None;
    }
    // token k = stat(5) field k + 3
    let u = |field: usize| tok.get(field - 3)?.parse::<u64>().ok();
    let i = |field: usize| tok.get(field - 3)?.parse::<i64>().ok();
    let clamp = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let start = u(22).filter(|&s| s != 0)?;
    Some(Stat {
        comm,
        state: tok[0].chars().next()?,
        ppid: u32::try_from(u(4)?).ok()?,
        flags: u(9)?,
        minflt: u(10)?,
        majflt: u(12)?,
        utime: u(14)?,
        stime: u(15)?,
        priority: clamp(i(18)?),
        nice: clamp(i(19)?),
        threads: u32::try_from(i(20)?.max(0)).unwrap_or(u32::MAX),
        start,
        vsize: u(23)?,
        rss: u(24),
    })
}

pub fn status_char(c: char) -> ProcStatus {
    match c {
        'R' => ProcStatus::Running,
        'S' | 'D' | 'I' | 'W' => ProcStatus::Sleeping,
        'T' | 't' => ProcStatus::Stopped,
        'Z' => ProcStatus::Zombie,
        _ => ProcStatus::Unknown,
    }
}

/// Raw kB figures and uid from `/proc/<pid>/status`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusInfo {
    pub uid: Option<u32>,
    pub rss_kb: Option<u64>,
    pub hwm_kb: Option<u64>,
    pub file_kb: Option<u64>,
    pub shmem_kb: Option<u64>,
    pub swap_kb: Option<u64>,
}

impl StatusInfo {
    /// RssFile + RssShmem, one alone if the other is absent.
    pub fn shared_kb(&self) -> Option<u64> {
        match (self.file_kb, self.shmem_kb) {
            (Some(a), Some(b)) => Some(a.saturating_add(b)),
            (a, b) => a.or(b),
        }
    }
}

pub fn parse_status(text: &str) -> StatusInfo {
    StatusInfo {
        uid: kv_u64(text, "Uid").and_then(|u| u32::try_from(u).ok()),
        rss_kb: kv_u64(text, "VmRSS"),
        hwm_kb: kv_u64(text, "VmHWM"),
        file_kb: kv_u64(text, "RssFile"),
        shmem_kb: kv_u64(text, "RssShmem"),
        swap_kb: kv_u64(text, "VmSwap"),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IoInfo {
    pub read_ops: Option<u64>,
    pub write_ops: Option<u64>,
    pub read_bytes: Option<u64>,
    pub write_bytes: Option<u64>,
}

pub fn parse_io(text: &str) -> IoInfo {
    IoInfo {
        read_ops: kv_space_u64(text, "syscr"),
        write_ops: kv_space_u64(text, "syscw"),
        read_bytes: kv_space_u64(text, "read_bytes"),
        write_bytes: kv_space_u64(text, "write_bytes"),
    }
}

/// The process's cgroup path: `0::` line, else `name=systemd`, else the first line.
pub fn cgroup_path(text: &str) -> Option<&str> {
    let lines = || text.lines().filter(|l| !l.is_empty());
    fn path(line: &str) -> Option<&str> {
        line.splitn(3, ':').nth(2)
    }
    if let Some(p) = lines().find_map(|l| l.strip_prefix("0::")) {
        return Some(p);
    }
    let systemd = lines().find(|l| {
        l.split(':')
            .nth(1)
            .is_some_and(|c| c.split(',').any(|c| c == "name=systemd"))
    });
    systemd.or_else(|| lines().next()).and_then(path)
}

/// The `<unit>.scope` component after `/app.slice/`.
pub fn app_scope(path: &str) -> Option<&str> {
    let (_, rest) = path.split_once("/app.slice/")?;
    let comp = rest.split('/').next()?;
    comp.ends_with(".scope").then_some(comp)
}

/// Clock ticks → ns, saturating.
pub fn ticks_to_ns(t: u64, hz: u64) -> u64 {
    if hz == 0 {
        return 0;
    }
    (t / hz)
        .saturating_mul(1_000_000_000)
        .saturating_add((t % hz).saturating_mul(1_000_000_000) / hz)
}

/// A PID directory name: the whole name is unsigned decimal ≠ 0.
fn pid_of(name: &str) -> Option<u32> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    name.parse().ok().filter(|&p| p != 0)
}

/// Last path component, if non-empty.
fn base_name(path: &str) -> Option<&str> {
    path.rsplit('/').next().filter(|b| !b.is_empty())
}

pub struct ProcCollector {
    hz: Option<u64>,
    page: u64,
    users: UserNames,
}

impl ProcCollector {
    pub fn new() -> Self {
        // SAFETY: sysconf has no memory preconditions.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        // SAFETY: as above.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        ProcCollector {
            hz: u64::try_from(hz).ok().filter(|&h| h > 0),
            page: u64::try_from(page).ok().filter(|&p| p > 0).unwrap_or(4096),
            users: UserNames::new(),
        }
    }

    pub fn read(&mut self) -> Result<Vec<ProcessRecord>, String> {
        let dir = std::fs::read_dir("/proc").map_err(|_| "procfs process directory enumeration failed".to_string())?;
        let mut pids = Vec::new();
        for entry in dir {
            let entry = entry.map_err(|_| "procfs process directory iteration failed".to_string())?;
            if let Some(pid) = entry.file_name().to_str().and_then(pid_of) {
                pids.push(pid);
                if pids.len() > PID_LIMIT {
                    return Err("procfs process count exceeded safety limit".into());
                }
            }
        }
        pids.sort_unstable();
        let out: Vec<ProcessRecord> = pids.into_iter().filter_map(|pid| self.read_one(pid)).collect();
        if out.is_empty() {
            return Err("No stable readable processes were observed".into());
        }
        Ok(out)
    }

    fn read_one(&mut self, pid: u32) -> Option<ProcessRecord> {
        let base = format!("/proc/{pid}");
        let stat = read_capped(format!("{base}/stat"), STAT_MAX)
            .ok()
            .and_then(|t| parse_stat(&t))?;
        let path = exe_path(&base);
        let name = path
            .get_ref()
            .and_then(|p| base_name(p))
            .map_or_else(|| stat.comm.clone(), str::to_string);

        let status = read_capped(format!("{base}/status"), STATUS_MAX).map(|t| parse_status(&t));
        let handles = fd_count(&base);
        let io = read_capped(format!("{base}/io"), IO_MAX).map(|t| parse_io(&t));
        let cgroup = read_capped(format!("{base}/cgroup"), CGROUP_MAX)
            .map_err(|e| io_state(&e))
            .and_then(|t| cgroup_path(&t).map(str::to_string).ok_or(State::Unavailable));

        // step 6: PID-reuse guard
        let again = read_capped(format!("{base}/stat"), STAT_MAX)
            .ok()
            .and_then(|t| parse_stat(&t))?;
        if again.start != stat.start {
            return None;
        }

        let st = |f: &dyn Fn(&StatusInfo) -> Option<u64>| match &status {
            Ok(s) => f(s).map_or_else(Value::unavailable, |kb| Value::ok(kb.saturating_mul(1024))),
            Err(e) => Value::with_state(io_state(e)),
        };
        let resident = match &status {
            Ok(StatusInfo { rss_kb: None, .. }) => stat
                .rss
                .map_or_else(Value::unavailable, |p| Value::ok(p.saturating_mul(self.page))),
            _ => st(&|s| s.rss_kb),
        };
        let uid = match &status {
            Ok(s) => s.uid.map_or_else(Value::unavailable, Value::ok),
            Err(e) => Value::with_state(io_state(e)),
        };
        let user = match uid.get() {
            Some(u) => self.users.get(u),
            None => Value::with_state(uid.state.clone()),
        };
        let from_io = |f: &dyn Fn(&IoInfo) -> Option<u64>| match &io {
            Ok(i) => f(i).map_or_else(Value::unavailable, Value::ok),
            Err(e) => Value::with_state(io_state(e)),
        };
        let ns = |t: u64| {
            self.hz
                .map_or_else(Value::unavailable, |hz| Value::ok(ticks_to_ns(t, hz)))
        };
        let scope = cgroup.as_ref().ok().and_then(|p| app_scope(p));

        Some(ProcessRecord {
            pid,
            ppid: Value::ok(stat.ppid),
            start_time: stat.start,
            name: Value::ok(name),
            path,
            uid,
            user,
            status: status_char(stat.state),
            user_time_ns: ns(stat.utime),
            kernel_time_ns: ns(stat.stime),
            mem: resident.clone(),
            mem_resident: resident,
            mem_peak: st(&|s| s.hwm_kb),
            mem_private: Value::not_applicable(),
            mem_commit: Value::not_applicable(),
            mem_virtual: Value::ok(stat.vsize),
            mem_shared: st(&StatusInfo::shared_kb),
            mem_swap: st(&|s| s.swap_kb),
            io_read_bytes: from_io(&|i| i.read_bytes),
            io_write_bytes: from_io(&|i| i.write_bytes),
            io_read_ops: from_io(&|i| i.read_ops),
            io_write_ops: from_io(&|i| i.write_ops),
            io_other_ops: Value::not_applicable(),
            threads: Value::ok(i64::from(stat.threads)),
            handles,
            page_faults: Value::ok(stat.minflt.saturating_add(stat.majflt)),
            priority: Value::ok(stat.priority),
            base_priority: Value::ok(stat.priority),
            nice: Value::ok(stat.nice),
            category: if scope.is_some() {
                ProcCategory::Application
            } else {
                ProcCategory::Background
            },
            cgroup: Value::from_result(cgroup),
            kernel_thread: Value::ok(stat.flags & PF_KTHREAD != 0),
            ..Default::default()
        })
    }
}

/// `readlink /proc/<pid>/exe`, stripping ` (deleted)` only when it names the same file.
fn exe_path(base: &str) -> Value<String> {
    let link = format!("{base}/exe");
    let target = match std::fs::read_link(&link) {
        Ok(t) => t.to_string_lossy().into_owned(),
        Err(e) => return Value::with_state(io_state(&e)),
    };
    if let Some(stripped) = target.strip_suffix(DELETED)
        && let (Ok(a), Ok(b)) = (std::fs::metadata(&link), std::fs::metadata(stripped))
        && a.dev() == b.dev()
        && a.ino() == b.ino()
    {
        return Value::ok(stripped.to_string());
    }
    Value::ok(target)
}

/// All-digit names in `/proc/<pid>/fd/`.
fn fd_count(base: &str) -> Value<u64> {
    let dir = match std::fs::read_dir(format!("{base}/fd")) {
        Ok(d) => d,
        Err(e) => return Value::with_state(io_state(&e)),
    };
    let mut n: u64 = 0;
    for entry in dir {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => return Value::with_state(io_state(&e)),
        };
        let name = entry.file_name();
        let digits = name
            .to_str()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
        if digits {
            n = n.saturating_add(1);
            if n > FD_LIMIT {
                return Value::unavailable();
            }
        }
    }
    Value::ok(n)
}

/// stat `starttime` ticks of `pid`.
pub fn read_start_time(pid: u32) -> Result<u64, State> {
    let text = read_capped(format!("/proc/{pid}/stat"), STAT_MAX).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => State::Unavailable,
        _ => io_state(&e),
    })?;
    parse_stat(&text).map(|s| s.start).ok_or(State::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = "1234 (we)ird) (name) S 1 1234 1234 0 -1 4194560 120 0 3 0 250 75 0 0 20 0 4 0 98765 \
                        12345678 512 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n";

    #[test]
    fn stat_fields() {
        let s = parse_stat(STAT).unwrap();
        assert_eq!(s.comm, "we)ird) (name");
        assert_eq!(s.state, 'S');
        assert_eq!(s.ppid, 1);
        assert_eq!(s.flags, 4_194_560);
        assert_eq!(s.minflt + s.majflt, 123);
        assert_eq!((s.utime, s.stime), (250, 75));
        assert_eq!((s.priority, s.nice), (20, 0));
        assert_eq!(s.threads, 4);
        assert_eq!(s.start, 98_765);
        assert_eq!(s.vsize, 12_345_678);
        assert_eq!(s.rss, Some(512));
        assert_eq!(s.flags & PF_KTHREAD, 0);
    }

    #[test]
    fn stat_rejects() {
        assert_eq!(parse_stat("1 (x) S 0 1 1"), None);
        assert_eq!(parse_stat("garbage"), None);
        // starttime 0
        let zero = "2 (kthreadd) S 0 0 0 0 -1 2129984 0 0 0 0 0 0 0 0 20 0 1 0 0 0 0";
        assert_eq!(parse_stat(zero), None);
        let k = "2 (kthreadd) S 0 0 0 0 -1 2129984 0 0 0 0 0 0 0 0 20 -5 1 0 3 0";
        let k = parse_stat(k).unwrap();
        assert_ne!(k.flags & PF_KTHREAD, 0);
        assert_eq!(k.nice, -5);
        assert_eq!(k.rss, None);
    }

    #[test]
    fn states() {
        assert_eq!(status_char('R'), ProcStatus::Running);
        for c in ['S', 'D', 'I', 'W'] {
            assert_eq!(status_char(c), ProcStatus::Sleeping);
        }
        assert_eq!(status_char('T'), ProcStatus::Stopped);
        assert_eq!(status_char('t'), ProcStatus::Stopped);
        assert_eq!(status_char('Z'), ProcStatus::Zombie);
        assert_eq!(status_char('X'), ProcStatus::Unknown);
    }

    #[test]
    fn status_fields() {
        let t = "Name:\tbash\nUid:\t1000\t1001\t1000\t1000\nVmHWM:\t  9000 kB\nVmRSS:\t  8000 kB\n\
                 RssAnon:\t 100 kB\nRssFile:\t 300 kB\nRssShmem:\t 20 kB\nVmSwap:\t 4 kB\n";
        let s = parse_status(t);
        assert_eq!(s.uid, Some(1000));
        assert_eq!(s.rss_kb, Some(8000));
        assert_eq!(s.hwm_kb, Some(9000));
        assert_eq!(s.shared_kb(), Some(320));
        assert_eq!(s.swap_kb, Some(4));
        let k = parse_status("Name:\tkworker\nUid:\t0\t0\t0\t0\nRssShmem:\t7 kB\n");
        assert_eq!(k.rss_kb, None);
        assert_eq!(k.shared_kb(), Some(7));
        assert_eq!(parse_status("Uid:\t4294967296\n").uid, None);
    }

    #[test]
    fn io_fields() {
        let t = "rchar: 1\nwchar: 2\nsyscr: 3\nsyscw: 4\nread_bytes: 4096\nwrite_bytes: 8192\n\
                 cancelled_write_bytes: 0\n";
        let i = parse_io(t);
        assert_eq!(i.read_ops, Some(3));
        assert_eq!(i.write_ops, Some(4));
        assert_eq!(i.read_bytes, Some(4096));
        assert_eq!(i.write_bytes, Some(8192));
    }

    #[test]
    fn cgroups() {
        let v2 = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-firefox-1234.scope\n";
        let p = cgroup_path(v2).unwrap();
        assert_eq!(app_scope(p), Some("app-gnome-firefox-1234.scope"));
        let mixed = "12:cpu,cpuacct:/a\n1:name=systemd:/user.slice/app.slice/x.service/y\n0::/b\n";
        assert_eq!(cgroup_path(mixed), Some("/b"));
        let v1 = "12:cpu,cpuacct:/a\n1:name=systemd:/user.slice/app.slice/x.service/y\n";
        assert_eq!(cgroup_path(v1), Some("/user.slice/app.slice/x.service/y"));
        assert_eq!(app_scope("/user.slice/app.slice/x.service/y"), None);
        assert_eq!(cgroup_path("3:memory:/m\n"), Some("/m"));
        assert_eq!(cgroup_path(""), None);
        assert_eq!(app_scope("/system.slice/sshd.service"), None);
    }

    #[test]
    fn ticks() {
        assert_eq!(ticks_to_ns(250, 100), 2_500_000_000);
        assert_eq!(ticks_to_ns(1, 3), 333_333_333);
        assert_eq!(ticks_to_ns(u64::MAX, 100), u64::MAX);
        assert_eq!(ticks_to_ns(5, 0), 0);
    }

    #[test]
    fn pid_names() {
        assert_eq!(pid_of("42"), Some(42));
        assert_eq!(pid_of("0"), None);
        assert_eq!(pid_of("+4"), None);
        assert_eq!(pid_of("self"), None);
        assert_eq!(pid_of(""), None);
    }
}
