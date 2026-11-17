//! CPU times and static facts.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use insider_core::arith::{sat_add, sat_mul};
use insider_core::raw::{CpuCaches, CpuStatic, CpuTime, CpuTimes};
use insider_core::value::Value;
use windows_sys::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessorPerformanceInformation};
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, FILETIME};
use windows_sys::Win32::System::Kernel::PROCESSOR_NUMBER;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Power::{CallNtPowerInformation, PROCESSOR_POWER_INFORMATION, ProcessorInformation};
use windows_sys::Win32::System::SystemInformation::{GetLogicalProcessorInformationEx, RelationAll};
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS, GetActiveProcessorCount, GetActiveProcessorGroupCount, GetNumaProcessorNodeEx,
    GetSystemTimes, IsProcessorFeaturePresent, PF_VIRT_FIRMWARE_ENABLED,
};
use windows_sys::Win32::System::WindowsProgramming::SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION;

use super::win::{filetime_100ns, last_error, reg_dword, reg_string, to_wide};

const STATIC_TTL: Duration = Duration::from_secs(30);
const CPU_KEY: &str = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0";
const PERF_SIZE: usize = size_of::<SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION>();
const RELATION_CORE: u32 = 0;
const RELATION_CACHE: u32 = 2;
const RELATION_PACKAGE: u32 = 3;

type NtQuerySystemInformationEx = unsafe extern "system" fn(i32, *const c_void, u32, *mut c_void, u32, *mut u32) -> i32;

/// One processor's IdleTime, KernelTime, UserTime (100 ns).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PerfRaw {
    pub idle: i64,
    pub kernel: i64,
    pub user: i64,
}

/// KernelTime includes IdleTime; any negative → `None`.
pub fn cpu_time(r: PerfRaw) -> Option<CpuTime> {
    let idle = u64::try_from(r.idle).ok()?;
    let kernel = u64::try_from(r.kernel).ok()?;
    let user = u64::try_from(r.user).ok()?;
    let total = sat_add(kernel, user);
    Some(CpuTime {
        busy: total.saturating_sub(idle),
        kernel: kernel.saturating_sub(idle),
        total,
    })
}

/// False when ΔIdle > ΔKernel or ΔIdle > Δtotal.
pub fn idle_consistent(prev: PerfRaw, cur: PerfRaw) -> bool {
    let d = |a: i64, b: i64| i128::from(b) - i128::from(a);
    let (di, dk, du) = (
        d(prev.idle, cur.idle),
        d(prev.kernel, cur.kernel),
        d(prev.user, cur.user),
    );
    di <= dk && di <= dk + du
}

/// Per-CPU values; any negative counter invalidates the whole sample.
pub fn per_cpu_values(prev: Option<&[PerfRaw]>, cur: &[PerfRaw]) -> Vec<Value<CpuTime>> {
    if cur.iter().any(|r| r.idle < 0 || r.kernel < 0 || r.user < 0) {
        return vec![Value::unavailable(); cur.len()];
    }
    let prev = prev.filter(|p| p.len() == cur.len());
    cur.iter()
        .enumerate()
        .map(|(i, &r)| {
            if prev.is_some_and(|p| !idle_consistent(p[i], r)) {
                return Value::unavailable();
            }
            cpu_time(r).map_or_else(Value::unavailable, Value::ok)
        })
        .collect()
}

/// A group of 0 or > 64 processors, or > 65536 in total, disables the per-CPU source.
pub fn layout_valid(counts: &[u32]) -> bool {
    !counts.is_empty()
        && counts.iter().all(|&c| (1..=64).contains(&c))
        && counts.iter().map(|&c| u64::from(c)).sum::<u64>() <= 65_536
}

/// Returned length must be 0 or exactly `count` records.
pub fn length_accepted(returned: u32, count: usize) -> bool {
    returned == 0 || returned as usize == count * PERF_SIZE
}

/// Aggregate from `GetSystemTimes` (idle, kernel, user in 100 ns), same mapping.
pub fn aggregate_time(idle: u64, kernel: u64, user: u64) -> Option<CpuTime> {
    let i = |v: u64| i64::try_from(v).ok();
    cpu_time(PerfRaw {
        idle: i(idle)?,
        kernel: i(kernel)?,
        user: i(user)?,
    })
}

/// Logical index of (group, number) given the per-group active counts.
pub fn logical_index(counts: &[u32], group: u16, number: u8) -> Option<usize> {
    let g = usize::from(group);
    let c = *counts.get(g)?;
    if u32::from(number) >= c {
        return None;
    }
    Some(counts[..g].iter().map(|&c| c as usize).sum::<usize>() + usize::from(number))
}

/// What `GetLogicalProcessorInformationEx(RelationAll)` gives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Topology {
    pub cores: u32,
    pub packages: u32,
    /// L1, L2, L3 sums over all cache instances, bytes.
    pub caches: [u64; 3],
    /// (group, number, efficiency class) per logical processor seen in a core record.
    pub classes: Vec<(u16, u8, u8)>,
}

fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

fn usize_at(b: &[u8], off: usize) -> Option<usize> {
    const N: usize = size_of::<usize>();
    Some(usize::from_le_bytes(b.get(off..off + N)?.try_into().ok()?))
}

/// Walks `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` records; a record shorter than 8 bytes or past the
/// buffer → `None`.
pub fn parse_topology(buf: &[u8]) -> Option<Topology> {
    // GROUP_AFFINITY: Mask (usize), Group (u16), Reserved ([u16; 3])
    let aff_size = size_of::<usize>() + 8;
    let mut t = Topology::default();
    let mut off = 0;
    while off < buf.len() {
        let rec = buf.get(off..)?;
        let size = u32_at(rec, 4)? as usize;
        if size < 8 || size > rec.len() {
            return None;
        }
        let rec = &rec[..size];
        match u32_at(rec, 0)? {
            RELATION_CORE => {
                t.cores = t.cores.saturating_add(1);
                let class = *rec.get(9)?;
                let groups = usize::from(u16_at(rec, 30)?);
                for k in 0..groups {
                    let at = 32 + k * aff_size;
                    let mask = usize_at(rec, at)?;
                    let group = u16_at(rec, at + size_of::<usize>())?;
                    for bit in 0..usize::BITS {
                        if mask >> bit & 1 == 1 {
                            t.classes.push((group, bit as u8, class));
                        }
                    }
                }
            }
            RELATION_PACKAGE => t.packages = t.packages.saturating_add(1),
            RELATION_CACHE => {
                let level = *rec.get(8)?;
                let bytes = u64::from(u32_at(rec, 12)?);
                if let Some(slot) = (1..=3).contains(&level).then(|| &mut t.caches[usize::from(level - 1)]) {
                    *slot = sat_add(*slot, bytes);
                }
            }
            _ => {}
        }
        off += size;
    }
    Some(t)
}

/// Per-logical-CPU efficiency class; CPUs not in any core record → `not_supported`.
pub fn class_hints(counts: &[u32], classes: &[(u16, u8, u8)]) -> Vec<Value<i64>> {
    let n = counts.iter().map(|&c| c as usize).sum();
    let mut out = vec![Value::not_supported(); n];
    for &(g, num, class) in classes {
        if let Some(i) = logical_index(counts, g, num) {
            out[i] = Value::ok(i64::from(class));
        }
    }
    out
}

fn cache_value(bytes: u64) -> Value<u64> {
    if bytes == 0 {
        Value::not_supported()
    } else {
        Value::ok(bytes)
    }
}

fn count_value(n: u32) -> Value<u32> {
    if n == 0 { Value::unavailable() } else { Value::ok(n) }
}

/// Trim space, tab, CR, LF (and NUL padding) at both ends.
pub fn clean_model(s: &str) -> String {
    s.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n' | '\0'))
        .to_string()
}

/// CPUID brand string from leaves 0x80000002–4 (EAX, EBX, ECX, EDX each).
pub fn brand_string(regs: [[u32; 4]; 3]) -> String {
    let bytes: Vec<u8> = regs.iter().flatten().flat_map(|r| r.to_le_bytes()).collect();
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// CPUID.1:ECX bit 31.
fn hypervisor_bit(cpuid: &impl Fn(u32) -> Option<[u32; 4]>) -> Option<bool> {
    Some(cpuid(1)?[2] >> 31 & 1 == 1)
}

/// `cpu.in_vm` from CPUID; `None` = unknown.
pub fn in_vm(cpuid: impl Fn(u32) -> Option<[u32; 4]>) -> Option<bool> {
    if !hypervisor_bit(&cpuid)? {
        return Some(false);
    }
    let max = cpuid(0x4000_0000)?[0];
    if max < 0x4000_0001 {
        return None;
    }
    if cpuid(0x4000_0001)?[0] != u32::from_le_bytes(*b"Hv#1") {
        return Some(true);
    }
    if max < 0x4000_0003 {
        return None;
    }
    // CreatePartitions privilege → root partition
    Some(cpuid(0x4000_0003)?[1] & 1 == 0)
}

/// Largest MaxMhz in Hz; 0 → `None`.
pub fn base_clock(max_mhz: impl IntoIterator<Item = u32>) -> Option<u64> {
    max_mhz
        .into_iter()
        .max()
        .filter(|&m| m > 0)
        .map(|m| sat_mul(u64::from(m), 1_000_000))
}

#[cfg(target_arch = "x86_64")]
fn cpuid(leaf: u32) -> Option<[u32; 4]> {
    let r = std::arch::x86_64::__cpuid(leaf);
    Some([r.eax, r.ebx, r.ecx, r.edx])
}

#[cfg(not(target_arch = "x86_64"))]
fn cpuid(_leaf: u32) -> Option<[u32; 4]> {
    None
}

/// Read once per process: model, virtualisation, VM.
#[derive(Clone)]
struct Fixed {
    model: Value<String>,
    virt_supported: Value<bool>,
    in_vm: Value<bool>,
}

pub struct CpuCollector {
    /// `None` = not yet resolved; `Some(None)` = missing from ntdll.
    nt_ex: Option<Option<NtQuerySystemInformationEx>>,
    prev_raw: Option<Vec<PerfRaw>>,
    fixed: Option<Fixed>,
    statics: Option<(Instant, Vec<u32>, CpuStatic)>,
}

impl CpuCollector {
    pub fn new() -> Self {
        CpuCollector {
            nt_ex: None,
            prev_raw: None,
            fixed: None,
            statics: None,
        }
    }

    pub fn times(&mut self) -> Result<CpuTimes, String> {
        let counts = group_counts();
        let n = counts.iter().map(|&c| c as usize).sum::<usize>();
        let raw = if layout_valid(&counts) {
            self.read_perf(&counts)
        } else {
            None
        };
        let per_cpu = match &raw {
            Some(r) => per_cpu_values(self.prev_raw.as_deref(), r),
            None if layout_valid(&counts) => vec![Value::unavailable(); n],
            None => Vec::new(),
        };
        self.prev_raw = raw;
        let aggregate = system_times();
        if !aggregate.is_ok() && !per_cpu.iter().any(Value::is_ok) {
            return Err(format!("GetSystemTimes failed (error {})", last_error()));
        }
        Ok(CpuTimes { per_cpu, aggregate })
    }

    /// Ex per group; if missing or failing, the plain call when there is one group.
    fn read_perf(&mut self, counts: &[u32]) -> Option<Vec<PerfRaw>> {
        let ex = *self.nt_ex.get_or_insert_with(resolve_nt_ex);
        if let Some(f) = ex {
            let mut all = Vec::new();
            let ok = counts.iter().enumerate().all(|(g, &c)| {
                let group = u16::try_from(g).unwrap_or(u16::MAX);
                query_group(f, group, c as usize).map(|v| all.extend(v)).is_some()
            });
            if ok {
                return Some(all);
            }
        }
        if counts.len() == 1 {
            query_all(counts[0] as usize)
        } else {
            None
        }
    }

    pub fn statics(&mut self) -> CpuStatic {
        let counts = group_counts();
        let fresh = matches!(&self.statics, Some((t, c, _)) if *c == counts && t.elapsed() < STATIC_TTL);
        if !fresh {
            let fixed = self.fixed.get_or_insert_with(read_fixed).clone();
            self.statics = Some((Instant::now(), counts.clone(), read_statics(&counts, fixed)));
        }
        self.statics.as_ref().map(|(_, _, s)| s.clone()).unwrap_or_default()
    }
}

fn group_counts() -> Vec<u32> {
    // SAFETY: no preconditions.
    let groups = unsafe { GetActiveProcessorGroupCount() };
    // SAFETY: no preconditions; an invalid group returns 0.
    (0..groups).map(|g| unsafe { GetActiveProcessorCount(g) }).collect()
}

fn resolve_nt_ex() -> Option<NtQuerySystemInformationEx> {
    let name = to_wide("ntdll.dll");
    // SAFETY: `name` is NUL-terminated; ntdll is always loaded.
    let module = unsafe { GetModuleHandleW(name.as_ptr()) };
    if module.is_null() {
        return None;
    }
    // SAFETY: valid module handle and NUL-terminated ASCII name.
    let proc = unsafe { GetProcAddress(module, c"NtQuerySystemInformationEx".as_ptr().cast()) }?;
    // SAFETY: the export has this documented signature.
    Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, NtQuerySystemInformationEx>(proc) })
}

fn to_raw(v: &[SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION]) -> Vec<PerfRaw> {
    v.iter()
        .map(|p| PerfRaw {
            idle: p.IdleTime,
            kernel: p.KernelTime,
            user: p.UserTime,
        })
        .collect()
}

fn query_group(f: NtQuerySystemInformationEx, group: u16, count: usize) -> Option<Vec<PerfRaw>> {
    let mut buf = vec![SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION::default(); count];
    let len = u32::try_from(count * PERF_SIZE).ok()?;
    let mut ret = 0u32;
    // SAFETY: the input is a 2-byte group number; `buf` is writable for `len` bytes.
    let status = unsafe {
        f(
            SystemProcessorPerformanceInformation,
            (&raw const group).cast(),
            2,
            buf.as_mut_ptr().cast(),
            len,
            &mut ret,
        )
    };
    (status >= 0 && length_accepted(ret, count)).then(|| to_raw(&buf))
}

fn query_all(count: usize) -> Option<Vec<PerfRaw>> {
    let mut buf = vec![SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION::default(); count];
    let len = u32::try_from(count * PERF_SIZE).ok()?;
    let mut ret = 0u32;
    // SAFETY: `buf` is writable for `len` bytes.
    let status = unsafe {
        NtQuerySystemInformation(
            SystemProcessorPerformanceInformation,
            buf.as_mut_ptr().cast(),
            len,
            &mut ret,
        )
    };
    (status >= 0 && length_accepted(ret, count)).then(|| to_raw(&buf))
}

fn system_times() -> Value<CpuTime> {
    let mut ft = [FILETIME::default(); 3];
    let [idle, kernel, user] = &mut ft;
    // SAFETY: three valid out pointers.
    if unsafe { GetSystemTimes(idle, kernel, user) } == 0 {
        return Value::unavailable();
    }
    aggregate_time(filetime_100ns(&ft[0]), filetime_100ns(&ft[1]), filetime_100ns(&ft[2]))
        .map_or_else(Value::unavailable, Value::ok)
}

fn read_topology() -> Option<Topology> {
    let mut len = 0u32;
    // SAFETY: a null buffer with length 0 only queries the size.
    let ok = unsafe { GetLogicalProcessorInformationEx(RelationAll, std::ptr::null_mut(), &mut len) };
    if ok != 0 || last_error() != ERROR_INSUFFICIENT_BUFFER || len == 0 {
        return None;
    }
    // u64 storage keeps the records 8-byte aligned
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` is writable for at least `len` bytes.
    if unsafe { GetLogicalProcessorInformationEx(RelationAll, buf.as_mut_ptr().cast(), &mut len) } == 0 {
        return None;
    }
    // SAFETY: `buf` owns `buf.len() * 8` initialised bytes, and `len` ≤ that.
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), (len as usize).min(buf.len() * 8)) };
    parse_topology(bytes)
}

fn numa_node(group: u16, number: u8) -> Value<u32> {
    let pn = PROCESSOR_NUMBER {
        Group: group,
        Number: number,
        Reserved: 0,
    };
    let mut node = 0u16;
    // SAFETY: valid in and out pointers.
    if unsafe { GetNumaProcessorNodeEx(&pn, &mut node) } == 0 || node == u16::MAX {
        return Value::unavailable();
    }
    Value::ok(u32::from(node))
}

fn read_base_clock() -> Value<u64> {
    // SAFETY: no preconditions.
    let n = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) } as usize;
    let mut buf = vec![PROCESSOR_POWER_INFORMATION::default(); n];
    let len = u32::try_from(n * size_of::<PROCESSOR_POWER_INFORMATION>()).unwrap_or(0);
    // SAFETY: no input; `buf` is writable for `len` bytes.
    let status =
        unsafe { CallNtPowerInformation(ProcessorInformation, std::ptr::null(), 0, buf.as_mut_ptr().cast(), len) };
    let power = (n > 0 && status == 0)
        .then(|| base_clock(buf.iter().map(|p| p.MaxMhz)))
        .flatten();
    power
        .or_else(|| base_clock(reg_dword(CPU_KEY, "~MHz").ok()))
        .map_or_else(Value::unavailable, Value::ok)
}

fn read_statics(counts: &[u32], fixed: Fixed) -> CpuStatic {
    let topo = read_topology();
    let logical: u32 = counts.iter().sum();
    let mut numa = Vec::with_capacity(logical as usize);
    for (g, &c) in counts.iter().enumerate() {
        let group = u16::try_from(g).unwrap_or(u16::MAX);
        numa.extend((0..c).map(|n| numa_node(group, u8::try_from(n).unwrap_or(u8::MAX))));
    }
    let (physical_count, package_count, caches, class_hint) = match &topo {
        Some(t) => (
            count_value(t.cores),
            count_value(t.packages),
            CpuCaches {
                l1i: Value::not_applicable(),
                l1d: Value::not_applicable(),
                l1: cache_value(t.caches[0]),
                l2: cache_value(t.caches[1]),
                l3: cache_value(t.caches[2]),
            },
            class_hints(counts, &t.classes),
        ),
        None => (
            Value::unavailable(),
            Value::unavailable(),
            CpuCaches {
                l1i: Value::not_applicable(),
                l1d: Value::not_applicable(),
                l1: Value::unavailable(),
                l2: Value::unavailable(),
                l3: Value::unavailable(),
            },
            vec![Value::unavailable(); logical as usize],
        ),
    };
    CpuStatic {
        logical_count: count_value(logical),
        physical_count,
        package_count,
        class_hint,
        numa_node: numa,
        model: fixed.model,
        caches,
        base_clock_hz: read_base_clock(),
        virt_supported: fixed.virt_supported,
        in_vm: fixed.in_vm,
    }
}

fn read_fixed() -> Fixed {
    let mut model = clean_model(&reg_string(CPU_KEY, "ProcessorNameString", 1024).unwrap_or_default());
    if model.is_empty() && cpuid(0x8000_0000).is_some_and(|r| r[0] >= 0x8000_0004) {
        let leaf = |l| cpuid(l).unwrap_or_default();
        model = clean_model(&brand_string([leaf(0x8000_0002), leaf(0x8000_0003), leaf(0x8000_0004)]));
    }
    // SAFETY: no preconditions.
    let firmware = unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED) } != 0;
    let hv = hypervisor_bit(&cpuid).unwrap_or(false);
    Fixed {
        model: if model.is_empty() {
            Value::not_supported()
        } else {
            Value::ok(model)
        },
        virt_supported: Value::ok(firmware || hv),
        in_vm: in_vm(cpuid).map_or_else(Value::not_supported, Value::ok),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use insider_core::value::State;

    fn raw(idle: i64, kernel: i64, user: i64) -> PerfRaw {
        PerfRaw { idle, kernel, user }
    }

    #[test]
    fn mapping() {
        let t = cpu_time(raw(60, 80, 20)).unwrap();
        assert_eq!(
            t,
            CpuTime {
                busy: 40,
                kernel: 20,
                total: 100
            }
        );
        assert_eq!(cpu_time(raw(-1, 80, 20)), None);
        assert_eq!(aggregate_time(60, 80, 20), Some(t));
        assert_eq!(aggregate_time(u64::MAX, 80, 20), None);
    }

    #[test]
    fn per_cpu_checks() {
        let prev = [raw(10, 20, 5), raw(10, 20, 5)];
        let cur = [raw(20, 35, 10), raw(40, 35, 10)];
        let v = per_cpu_values(Some(&prev), &cur);
        assert!(v[0].is_ok());
        assert_eq!(v[1].state, State::Unavailable, "Δidle > Δkernel");
        assert!(per_cpu_values(None, &cur).iter().all(Value::is_ok));
        let neg = per_cpu_values(None, &[raw(1, 2, 3), raw(1, -2, 3)]);
        assert!(neg.iter().all(|v| v.state == State::Unavailable));
        assert!(
            per_cpu_values(Some(&prev[..1]), &cur).iter().all(Value::is_ok),
            "length change resets"
        );
    }

    #[test]
    fn layout_and_length() {
        assert!(layout_valid(&[64, 8]));
        assert!(!layout_valid(&[]));
        assert!(!layout_valid(&[0]));
        assert!(!layout_valid(&[65]));
        assert!(length_accepted(0, 4));
        assert!(length_accepted(4 * 48, 4));
        assert!(!length_accepted(3 * 48, 4));
        assert_eq!(PERF_SIZE, 48);
        assert_eq!(logical_index(&[4, 2], 1, 1), Some(5));
        assert_eq!(logical_index(&[4, 2], 1, 2), None);
        assert_eq!(logical_index(&[4], 1, 0), None);
    }

    fn core_record(class: u8, group: u16, mask: usize) -> Vec<u8> {
        let mut r = vec![0u8; 32 + size_of::<usize>() + 8];
        let len = r.len() as u32;
        r[0..4].copy_from_slice(&RELATION_CORE.to_le_bytes());
        r[4..8].copy_from_slice(&len.to_le_bytes());
        r[9] = class;
        r[30..32].copy_from_slice(&1u16.to_le_bytes());
        r[32..32 + size_of::<usize>()].copy_from_slice(&mask.to_le_bytes());
        let g = 32 + size_of::<usize>();
        r[g..g + 2].copy_from_slice(&group.to_le_bytes());
        r
    }

    fn simple_record(rel: u32, level: u8, size: u32) -> Vec<u8> {
        let mut r = vec![0u8; 24];
        r[0..4].copy_from_slice(&rel.to_le_bytes());
        r[4..8].copy_from_slice(&24u32.to_le_bytes());
        r[8] = level;
        r[12..16].copy_from_slice(&size.to_le_bytes());
        r
    }

    #[test]
    fn topology() {
        let mut buf = core_record(1, 0, 0b11);
        buf.extend(core_record(0, 0, 0b100));
        buf.extend(simple_record(RELATION_PACKAGE, 0, 0));
        buf.extend(simple_record(RELATION_CACHE, 1, 32 << 10));
        buf.extend(simple_record(RELATION_CACHE, 1, 48 << 10));
        buf.extend(simple_record(RELATION_CACHE, 2, 1 << 20));
        buf.extend(simple_record(RELATION_CACHE, 4, 1 << 20));
        let t = parse_topology(&buf).unwrap();
        assert_eq!((t.cores, t.packages), (2, 1));
        assert_eq!(t.caches, [80 << 10, 1 << 20, 0]);
        assert_eq!(t.classes, vec![(0, 0, 1), (0, 1, 1), (0, 2, 0)]);
        let hints = class_hints(&[4], &t.classes);
        assert_eq!(hints[..3], [Value::ok(1), Value::ok(1), Value::ok(0)]);
        assert_eq!(hints[3].state, State::NotSupported);
        assert_eq!(cache_value(0).state, State::NotSupported);

        let mut short = simple_record(RELATION_PACKAGE, 0, 0);
        short[4..8].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(parse_topology(&short), None);
        let mut long = simple_record(RELATION_PACKAGE, 0, 0);
        long[4..8].copy_from_slice(&100u32.to_le_bytes());
        assert_eq!(parse_topology(&long), None);
        assert_eq!(parse_topology(&[]), Some(Topology::default()));
    }

    #[test]
    fn model_text() {
        assert_eq!(clean_model("  Intel(R) Core(TM)\t\r\n"), "Intel(R) Core(TM)");
        let mut regs = [[0u32; 4]; 3];
        regs[0][0] = u32::from_le_bytes(*b"AMD ");
        regs[0][1] = u32::from_le_bytes(*b"Ryze");
        regs[0][2] = u32::from_le_bytes(*b"n\0\0\0");
        assert_eq!(brand_string(regs), "AMD Ryzen");
    }

    #[test]
    fn vm_detection() {
        let hv = 1u32 << 31;
        assert_eq!(in_vm(|_| Some([0; 4])), Some(false));
        let other = move |l: u32| match l {
            1 => Some([0, 0, hv, 0]),
            0x4000_0000 => Some([0x4000_0001, 0, 0, 0]),
            _ => Some([u32::from_le_bytes(*b"KVMK"), 0, 0, 0]),
        };
        assert_eq!(in_vm(other), Some(true));
        let hyperv = move |root: u32, max: u32| {
            move |l: u32| match l {
                1 => Some([0, 0, hv, 0]),
                0x4000_0000 => Some([max, 0, 0, 0]),
                0x4000_0001 => Some([u32::from_le_bytes(*b"Hv#1"), 0, 0, 0]),
                _ => Some([0, root, 0, 0]),
            }
        };
        assert_eq!(in_vm(hyperv(1, 0x4000_0006)), Some(false), "root partition");
        assert_eq!(in_vm(hyperv(0, 0x4000_0006)), Some(true));
        assert_eq!(in_vm(hyperv(0, 0x4000_0002)), None);
        let low = move |l: u32| Some(if l == 1 { [0, 0, hv, 0] } else { [0x4000_0000, 0, 0, 0] });
        assert_eq!(in_vm(low), None);
        assert_eq!(in_vm(|_| None), None);
    }

    #[test]
    fn base() {
        assert_eq!(base_clock([2400, 3600, 0]), Some(3_600_000_000));
        assert_eq!(base_clock([0]), None);
        assert_eq!(base_clock([]), None);
    }
}
