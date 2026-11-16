//! Process table.

use std::collections::HashMap;
use std::ffi::c_void;

use insider_core::raw::{AppGroup, ProcCategory, ProcStatus, ProcessRecord};
use insider_core::value::{State, Value};

use super::sys::{abs_to_ns, c_chars_to_string, errno, errno_state, timebase};

const PID_LIMIT: i32 = 130_945;
const PID_SLACK: usize = 128;
const TASKALLINFO_SIZE: usize = 232;
const _: () = assert!(TASKALLINFO_SIZE == std::mem::size_of::<libc::proc_taskallinfo>());
const BSDINFO_SIZE: usize = std::mem::size_of::<libc::proc_bsdinfo>();
/// rusage retry period after a failure.
const RUSAGE_RETRY: u64 = 16;
const PROC_PIDARCHINFO: i32 = 19;
const CPU_TYPE_X86_64: i32 = 7 | 0x0100_0000;
const CPU_TYPE_ARM64: i32 = 12 | 0x0100_0000;

/// `pbi_status` / `p_stat` → core status.
pub fn status_from(stat: u32) -> ProcStatus {
    match stat {
        libc::SRUN => ProcStatus::Running,
        libc::SSLEEP => ProcStatus::Sleeping,
        libc::SSTOP => ProcStatus::Stopped,
        libc::SZOMB => ProcStatus::Zombie,
        _ => ProcStatus::Unknown,
    }
}

/// Start time in µs, saturating.
pub fn start_us(sec: u64, usec: u64) -> u64 {
    sec.saturating_mul(1_000_000).saturating_add(usec)
}

/// The outermost `*.app` directory of an executable path.
pub fn app_bundle(path: &str) -> Option<(&str, &str)> {
    let mut pos = 0;
    for comp in path.split('/') {
        let end = pos + comp.len();
        if let Some(name) = comp.strip_suffix(".app").filter(|n| !n.is_empty()) {
            return Some((&path[..end], name));
        }
        pos = end + 1;
    }
    None
}

pub fn arch_name(cputype: i32) -> Option<&'static str> {
    match cputype {
        CPU_TYPE_ARM64 => Some("arm64"),
        CPU_TYPE_X86_64 => Some("x86_64"),
        _ => None,
    }
}

/// Per-key state kept across ticks.
struct Cached {
    path: Value<String>,
    arch: Value<String>,
    app: Option<AppGroup>,
    rusage_fail: Option<State>,
    offset: u64,
    seen: u64,
}

pub struct ProcCollector {
    tick: u64,
    pids: Vec<i32>,
    cache: HashMap<(u32, u64), Cached>,
    users: HashMap<u32, Value<String>>,
    pw_buf: Vec<libc::c_char>,
    path_buf: Vec<u8>,
    /// a possibly truncated pid list on the last read
    pub truncated: bool,
}

impl ProcCollector {
    pub fn new() -> Self {
        ProcCollector {
            tick: 0,
            pids: Vec::new(),
            cache: HashMap::new(),
            users: HashMap::new(),
            pw_buf: vec![0; 4096],
            path_buf: vec![0; libc::PROC_PIDPATHINFO_MAXSIZE as usize],
            truncated: false,
        }
    }

    pub fn read(&mut self) -> Result<Vec<ProcessRecord>, String> {
        self.tick += 1;
        self.list_pids()?;
        let tb = timebase();
        let mut out = Vec::with_capacity(self.pids.len());
        let pids = std::mem::take(&mut self.pids);
        for &pid in &pids {
            if pid < 0 {
                continue;
            }
            if let Some(r) = self.read_one(pid, tb) {
                out.push(r);
            }
        }
        self.pids = pids;
        let tick = self.tick;
        self.cache.retain(|_, c| c.seen == tick);
        if out.is_empty() {
            return Err("no valid process identifiers".into());
        }
        Ok(out)
    }

    fn list_pids(&mut self) -> Result<(), String> {
        // SAFETY: size query with a null buffer.
        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if n <= 0 {
            let e = errno();
            return Err(format!(
                "proc_listallpids failed (errno {})",
                if e == 0 { libc::EIO } else { e }
            ));
        }
        if n >= PID_LIMIT {
            return Err("exceeded process limits".into());
        }
        let cap = n as usize + PID_SLACK;
        self.pids.clear();
        self.pids.resize(cap, 0);
        let bytes = (cap * std::mem::size_of::<i32>()) as i32;
        // SAFETY: `pids` has `cap` writable i32 slots, `bytes` is their size.
        let got = unsafe { libc::proc_listallpids(self.pids.as_mut_ptr().cast::<c_void>(), bytes) };
        if got <= 0 {
            return Err(format!("proc_listallpids failed (errno {})", errno()));
        }
        let got = (got as usize).min(cap);
        self.truncated = got == cap;
        self.pids.truncate(got);
        Ok(())
    }

    fn read_one(&mut self, pid: i32, tb: Option<(u32, u32)>) -> Option<ProcessRecord> {
        // SAFETY: an all-zero proc_taskallinfo is a valid value of this plain C struct.
        let mut tai: libc::proc_taskallinfo = unsafe { std::mem::zeroed() };
        // SAFETY: `tai` has exactly TASKALLINFO_SIZE writable bytes.
        let n = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTASKALLINFO,
                0,
                (&mut tai as *mut libc::proc_taskallinfo).cast::<c_void>(),
                TASKALLINFO_SIZE as i32,
            )
        };
        let task_err = if n as usize == TASKALLINFO_SIZE && tai.pbsd.pbi_pid == pid as u32 {
            None
        } else {
            let e = errno();
            Some(if n <= 0 { errno_state(e) } else { State::Unavailable })
        };
        let (start, ppid, uid, status, nice, bsd_name) = if task_err.is_none() {
            let b = &tai.pbsd;
            let name = c_chars_to_string(&b.pbi_name);
            let name = if name.is_empty() {
                c_chars_to_string(&b.pbi_comm)
            } else {
                name
            };
            (
                Value::ok(start_us(b.pbi_start_tvsec, b.pbi_start_tvusec)),
                b.pbi_ppid,
                b.pbi_uid,
                status_from(b.pbi_status),
                Value::ok(b.pbi_nice),
                name,
            )
        } else {
            // restricted row: the short bsd info is still readable.
            let s = short_info(pid)?;
            let denied = task_err.clone().unwrap_or(State::Unavailable);
            (
                Value::with_state(denied.clone()),
                s.pbsi_ppid,
                s.pbsi_uid,
                status_from(s.pbsi_status),
                Value::with_state(denied),
                c_chars_to_string(&s.pbsi_comm),
            )
        };
        let started_at = start.clone().map(|us| us.saturating_mul(1000));
        // identity needs a start time; a restricted row without one keys on pid alone (start 0)
        let start = start.get().unwrap_or(0);

        let key = (pid as u32, start);
        let tick = self.tick;
        if !self.cache.contains_key(&key) {
            let path = self.pidpath(pid);
            let arch = arch_of(pid);
            let app = path.get_ref().and_then(|p| app_bundle(p)).map(|(key, name)| AppGroup {
                key: key.to_string(),
                name: name.to_string(),
            });
            self.cache.insert(
                key,
                Cached {
                    path,
                    arch,
                    app,
                    rusage_fail: None,
                    offset: u64::from(pid as u32) % RUSAGE_RETRY,
                    seen: tick,
                },
            );
        }
        let user = self.user_name(uid);
        let c = self.cache.get_mut(&key)?;
        c.seen = tick;

        // pbi_name / p_comm are truncated; the path basename completes a truncated name
        let name = match c.path.get_ref().and_then(|p| p.rsplit('/').next()) {
            Some(base) if base.len() > bsd_name.len() && !bsd_name.is_empty() && base.starts_with(&bsd_name) => {
                base.to_string()
            }
            _ if bsd_name.is_empty() => c
                .path
                .get_ref()
                .and_then(|p| p.rsplit('/').next())
                .unwrap_or("")
                .to_string(),
            _ => bsd_name,
        };

        let skip = c.rusage_fail.is_some() && !(tick + c.offset).is_multiple_of(RUSAGE_RETRY);
        let ru = if skip {
            Err(c.rusage_fail.clone().unwrap_or(State::Unavailable))
        } else {
            rusage(pid)
        };
        c.rusage_fail = ru.as_ref().err().cloned();

        let to_ns = |abs: u64| tb.map_or_else(Value::unavailable, |tb| Value::ok(abs_to_ns(abs, tb)));
        let from_task = |f: &dyn Fn(&libc::proc_taskinfo) -> Value<u64>| match &task_err {
            None => f(&tai.ptinfo),
            Some(s) => Value::with_state(s.clone()),
        };
        let (user_ns, kernel_ns) = match (&ru, &task_err) {
            (Ok(r), _) => (to_ns(r.ri_user_time), to_ns(r.ri_system_time)),
            (Err(_), None) => (to_ns(tai.ptinfo.pti_total_user), to_ns(tai.ptinfo.pti_total_system)),
            (Err(s), Some(_)) => (Value::with_state(s.clone()), Value::with_state(s.clone())),
        };
        let from_ru = |f: &dyn Fn(&libc::rusage_info_v4) -> u64| match &ru {
            Ok(r) => Value::ok(f(r)),
            Err(s) => Value::with_state(s.clone()),
        };
        let task_i32 = |v: i32| match &task_err {
            None => Value::ok(v),
            Some(s) => Value::with_state(s.clone()),
        };

        Some(ProcessRecord {
            pid: pid as u32,
            ppid: Value::ok(ppid),
            start_time: start,
            started_at_unix_ns: started_at,
            name: Value::ok(name),
            path: c.path.clone(),
            cmdline: Value::not_supported(),
            uid: Value::ok(uid),
            user,
            status,
            user_time_ns: user_ns,
            kernel_time_ns: kernel_ns,
            mem: from_task(&|t| Value::ok(t.pti_resident_size)),
            mem_resident: from_task(&|t| Value::ok(t.pti_resident_size)),
            mem_peak: from_ru(&|r| r.ri_lifetime_max_phys_footprint),
            mem_private: from_ru(&|r| r.ri_phys_footprint),
            mem_commit: Value::not_supported(),
            mem_virtual: from_task(&|t| Value::ok(t.pti_virtual_size)),
            mem_shared: Value::not_supported(),
            mem_swap: Value::not_supported(),
            io_read_bytes: from_ru(&|r| r.ri_diskio_bytesread),
            io_write_bytes: from_ru(&|r| r.ri_diskio_byteswritten),
            io_read_ops: Value::not_supported(),
            io_write_ops: Value::not_supported(),
            io_other_ops: Value::not_supported(),
            threads: task_i32(tai.ptinfo.pti_threadnum).map(i64::from),
            handles: Value::not_supported(),
            page_faults: from_task(&|t| u64::try_from(t.pti_faults).map_or_else(|_| Value::unavailable(), Value::ok)),
            priority: Value::not_supported(),
            base_priority: task_i32(tai.ptinfo.pti_priority),
            nice,
            arch: c.arch.clone(),
            session: Value::not_supported(),
            cgroup: Value::not_applicable(),
            category: if c.app.is_some() {
                ProcCategory::Application
            } else {
                ProcCategory::Background
            },
            app_group: c.app.clone(),
            kernel_thread: Value::not_applicable(),
        })
    }

    fn pidpath(&mut self, pid: i32) -> Value<String> {
        let len = self.path_buf.len() as u32;
        // SAFETY: `path_buf` has `len` writable bytes.
        let n = unsafe { libc::proc_pidpath(pid, self.path_buf.as_mut_ptr().cast::<c_void>(), len) };
        if n <= 0 {
            return Value::with_state(errno_state(errno()));
        }
        Value::ok(String::from_utf8_lossy(&self.path_buf[..n as usize]).into_owned())
    }

    /// uid → passwd name, cached.
    fn user_name(&mut self, uid: u32) -> Value<String> {
        if let Some(v) = self.users.get(&uid) {
            return v.clone();
        }
        let v = loop {
            // SAFETY: an all-zero passwd is a valid out value; pointers in it are only read on success.
            let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            // SAFETY: all pointers are valid; `pw_buf` has `len` writable bytes for the strings.
            let rc =
                unsafe { libc::getpwuid_r(uid, &mut pw, self.pw_buf.as_mut_ptr(), self.pw_buf.len(), &mut result) };
            if rc == libc::ERANGE && self.pw_buf.len() < 1 << 20 {
                let len = self.pw_buf.len() * 2;
                self.pw_buf.resize(len, 0);
                continue;
            }
            break match (rc, result.is_null()) {
                (0, false) => super::sys::cstr_ptr(pw.pw_name).map_or_else(Value::unavailable, Value::ok),
                (0, true) => Value::ok(uid.to_string()),
                (e, _) => Value::with_state(errno_state(e)),
            };
        };
        self.users.insert(uid, v.clone());
        v
    }
}

fn rusage(pid: i32) -> Result<libc::rusage_info_v4, State> {
    // SAFETY: an all-zero rusage_info_v4 is a valid value of this plain C struct.
    let mut ru: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: `ru` is a rusage_info_v4, the size the V4 flavour writes.
    let rc = unsafe {
        libc::proc_pid_rusage(
            pid,
            libc::RUSAGE_INFO_V4,
            (&mut ru as *mut libc::rusage_info_v4).cast::<libc::rusage_info_t>(),
        )
    };
    if rc == 0 {
        Ok(ru)
    } else {
        Err(match errno() {
            libc::EPERM | libc::EACCES => State::AccessDenied,
            _ => State::Unavailable,
        })
    }
}

/// Start time (µs) of `pid` from `PROC_PIDTBSDINFO`, the same source and unit as the process table.
pub fn read_start_time(pid: i32) -> Result<u64, State> {
    // SAFETY: an all-zero proc_bsdinfo is a valid value of this plain C struct.
    let mut b: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    // SAFETY: `b` has BSDINFO_SIZE writable bytes.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut b as *mut libc::proc_bsdinfo).cast::<c_void>(),
            BSDINFO_SIZE as i32,
        )
    };
    if n as usize == BSDINFO_SIZE && b.pbi_pid == pid as u32 {
        return Ok(start_us(b.pbi_start_tvsec, b.pbi_start_tvusec));
    }
    let e = errno();
    // a vanished pid reads as 0 bytes with ESRCH (or no errno)
    Err(match e {
        libc::EPERM | libc::EACCES => State::AccessDenied,
        _ => State::Unavailable,
    })
}

/// `PROC_PIDT_SHORTBSDINFO` for rows that refuse task-all-info.
fn short_info(pid: i32) -> Option<libc::proc_bsdshortinfo> {
    // SAFETY: an all-zero proc_bsdshortinfo is a valid value of this plain C struct.
    let mut s: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdshortinfo>();
    // SAFETY: `s` has `size` writable bytes.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDT_SHORTBSDINFO,
            0,
            (&mut s as *mut libc::proc_bsdshortinfo).cast::<c_void>(),
            size as i32,
        )
    };
    (n as usize == size && s.pbsi_pid == pid as u32).then_some(s)
}

fn arch_of(pid: i32) -> Value<String> {
    let mut info = [0i32; 2];
    // SAFETY: `info` is 8 bytes, the size of proc_archinfo.
    let n = unsafe { libc::proc_pidinfo(pid, PROC_PIDARCHINFO, 0, info.as_mut_ptr().cast::<c_void>(), 8) };
    if n != 8 {
        return Value::with_state(if n <= 0 {
            errno_state(errno())
        } else {
            State::Unavailable
        });
    }
    arch_name(info[0]).map_or_else(Value::unavailable, |s| Value::ok(s.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses() {
        assert_eq!(status_from(2), ProcStatus::Running);
        assert_eq!(status_from(3), ProcStatus::Sleeping);
        assert_eq!(status_from(4), ProcStatus::Stopped);
        assert_eq!(status_from(5), ProcStatus::Zombie);
        assert_eq!(status_from(1), ProcStatus::Unknown);
    }

    #[test]
    fn start_time_saturates() {
        assert_eq!(start_us(2, 5), 2_000_005);
        assert_eq!(start_us(u64::MAX, 1), u64::MAX);
    }

    #[test]
    fn bundles() {
        assert_eq!(
            app_bundle("/Applications/Safari.app/Contents/MacOS/Safari"),
            Some(("/Applications/Safari.app", "Safari"))
        );
        assert_eq!(
            app_bundle("/Applications/Xcode.app/Contents/Developer/Applications/Simulator.app/Contents/MacOS/x"),
            Some(("/Applications/Xcode.app", "Xcode"))
        );
        assert_eq!(app_bundle("/usr/bin/top"), None);
        assert_eq!(app_bundle("/tmp/.app/x"), None);
    }

    #[test]
    fn arches() {
        assert_eq!(arch_name(CPU_TYPE_ARM64), Some("arm64"));
        assert_eq!(arch_name(CPU_TYPE_X86_64), Some("x86_64"));
        assert_eq!(arch_name(12), None);
    }
}
