//! Memory.

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use loadout_core::arith::{sat_add, sat_mul};
use loadout_core::raw::Memory;
use loadout_core::value::Value;
use windows_sys::Win32::System::ProcessStatus::{
    ENUM_PAGE_FILE_INFORMATION, K32EnumPageFilesW, K32GetPerformanceInfo, PERFORMANCE_INFORMATION,
};
use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO};
use windows_sys::core::{BOOL, PCWSTR};

use super::win::{PdhCounter, last_error};

const PAGES_INPUT: &str = r"\Memory\Pages Input/sec";

/// `GlobalMemoryStatusEx` fields used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub total_phys: u64,
    pub avail_phys: u64,
    pub total_page_file: u64,
    pub avail_page_file: u64,
}

/// `GetPerformanceInfo` fields used, in pages except `page_size` (bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Perf {
    pub commit_total: u64,
    pub commit_limit: u64,
    pub system_cache: u64,
    pub page_size: u64,
}

/// Page counts → bytes.
pub fn pages(n: u64, page_size: u64) -> Value<u64> {
    Value::ok(sat_mul(n, page_size))
}

/// Builds the record; a failed `perf` or `pagefile` read → those fields `unavailable`.
pub fn build(st: Status, perf: Option<Perf>, pagefile: Option<(u64, u64)>) -> Result<Memory, String> {
    if st.avail_phys > st.total_phys {
        return Err(format!(
            "ullAvailPhys {} > ullTotalPhys {}",
            st.avail_phys, st.total_phys
        ));
    }
    let (committed, commit_limit, cached) = match perf {
        Some(p) => (
            pages(p.commit_total, p.page_size),
            pages(p.commit_limit, p.page_size),
            pages(p.system_cache, p.page_size),
        ),
        None => (Value::unavailable(), Value::unavailable(), Value::unavailable()),
    };
    let (pagefile_used, pagefile_total) = match pagefile {
        Some((used, total)) => (Value::ok(used), Value::ok(total)),
        None => (Value::unavailable(), Value::unavailable()),
    };
    Ok(Memory {
        total: Value::ok(st.total_phys),
        available: Value::ok(st.avail_phys),
        app: Value::not_applicable(),
        wired: Value::not_applicable(),
        buffers: Value::not_applicable(),
        shared: Value::not_applicable(),
        slab: Value::not_applicable(),
        cached,
        compressed: Value::not_supported(),
        committed,
        commit_limit,
        // commit charge / commit limit (Windows semantics)
        swap_used: Value::ok(st.total_page_file.saturating_sub(st.avail_page_file)),
        swap_total: Value::ok(st.total_page_file),
        pagefile_used,
        pagefile_total,
        kernel_level: Value::not_supported(),
        stall_pct: Value::not_supported(),
        page_ins: Value::unavailable(),
        page_outs: Value::not_applicable(),
    })
}

fn status() -> Result<Status, String> {
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `m` is a valid out pointer with dwLength set.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return Err(format!("GlobalMemoryStatusEx failed (error {})", last_error()));
    }
    Ok(Status {
        total_phys: m.ullTotalPhys,
        avail_phys: m.ullAvailPhys,
        total_page_file: m.ullTotalPageFile,
        avail_page_file: m.ullAvailPageFile,
    })
}

fn perf_info() -> Option<Perf> {
    let mut p = PERFORMANCE_INFORMATION {
        cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
        ..Default::default()
    };
    // SAFETY: `p` is a valid out pointer of `cb` bytes.
    if unsafe { K32GetPerformanceInfo(&mut p, p.cb) } == 0 {
        return None;
    }
    Some(Perf {
        commit_total: p.CommitTotal as u64,
        commit_limit: p.CommitLimit as u64,
        system_cache: p.SystemCache as u64,
        page_size: p.PageSize as u64,
    })
}

unsafe extern "system" fn page_file_cb(ctx: *mut c_void, info: *mut ENUM_PAGE_FILE_INFORMATION, _: PCWSTR) -> BOOL {
    // SAFETY: `ctx` is the `(u64, u64)` passed by `page_files`; `info` is valid for this call.
    let (sums, info) = unsafe { (&mut *ctx.cast::<(u64, u64)>(), &*info) };
    sums.0 = sat_add(sums.0, info.TotalInUse as u64);
    sums.1 = sat_add(sums.1, info.TotalSize as u64);
    1
}

/// (used, total) bytes over all page files.
fn page_files() -> Option<(u64, u64)> {
    let mut sums = (0u64, 0u64);
    // SAFETY: the callback only runs during this call, while `sums` is alive.
    if unsafe { K32EnumPageFilesW(Some(page_file_cb), (&raw mut sums).cast()) } == 0 {
        return None;
    }
    let mut si = SYSTEM_INFO::default();
    // SAFETY: `si` is a valid out pointer.
    unsafe { GetSystemInfo(&mut si) };
    let ps = u64::from(si.dwPageSize);
    Some((sat_mul(sums.0, ps), sat_mul(sums.1, ps)))
}

/// `\Memory\Pages Input/sec` FirstValue (cumulative pages read).
fn page_ins() -> Value<u64> {
    static C: OnceLock<Mutex<Option<PdhCounter>>> = OnceLock::new();
    let lock = C.get_or_init(|| Mutex::new(PdhCounter::open(PAGES_INPUT).ok()));
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .and_then(|c| c.collect().ok().and_then(|()| c.raw_first()))
        .and_then(|v| u64::try_from(v).ok())
        .map_or_else(Value::unavailable, Value::ok)
}

pub fn read() -> Result<Memory, String> {
    let mut m = build(status()?, perf_info(), page_files())?;
    m.page_ins = page_ins();
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use loadout_core::value::State;

    const ST: Status = Status {
        total_phys: 16 << 30,
        avail_phys: 6 << 30,
        total_page_file: 20 << 30,
        avail_page_file: 8 << 30,
    };

    #[test]
    fn fields() {
        let perf = Perf {
            commit_total: 100,
            commit_limit: 400,
            system_cache: 50,
            page_size: 4096,
        };
        let m = build(ST, Some(perf), Some((1 << 30, 4 << 30))).unwrap();
        assert_eq!(m.total, Value::ok(16 << 30));
        assert_eq!(m.available, Value::ok(6 << 30));
        assert_eq!(m.committed, Value::ok(100 * 4096));
        assert_eq!(m.commit_limit, Value::ok(400 * 4096));
        assert_eq!(m.cached, Value::ok(50 * 4096));
        assert_eq!(m.swap_used, Value::ok(12 << 30));
        assert_eq!(m.swap_total, Value::ok(20 << 30));
        assert_eq!(m.pagefile_used, Value::ok(1 << 30));
        assert_eq!(m.pagefile_total, Value::ok(4 << 30));
        assert_eq!(m.app.state, State::NotApplicable);
        assert_eq!(m.page_outs.state, State::NotApplicable);
        assert_eq!(m.kernel_level.state, State::NotSupported);
        assert_eq!(m.stall_pct.state, State::NotSupported);
    }

    #[test]
    fn failures() {
        let m = build(ST, None, None).unwrap();
        assert_eq!(m.committed.state, State::Unavailable);
        assert_eq!(m.cached.state, State::Unavailable);
        assert_eq!(m.pagefile_total.state, State::Unavailable);
        let bad = Status {
            avail_phys: ST.total_phys + 1,
            ..ST
        };
        assert!(build(bad, None, None).is_err());
        let under = Status {
            avail_page_file: ST.total_page_file + 1,
            ..ST
        };
        assert_eq!(build(under, None, None).unwrap().swap_used, Value::ok(0));
        assert_eq!(pages(u64::MAX, 4096), Value::ok(u64::MAX));
    }
}
