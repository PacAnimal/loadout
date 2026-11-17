//! CPU tick counters, static CPU facts and the P/E cluster map.

use std::time::{Duration, Instant};

use core_foundation::base::CFType;
use core_foundation::data::CFData;
use core_foundation::number::CFNumber;
use insider_core::arith::{sat_add, sat_sum, ticks_to_ns};
use insider_core::raw::{CpuCaches, CpuStatic, CpuTime, CpuTimes};
use insider_core::value::{State, Value};

use super::iokit;
use super::sys::{sysctl_u64, sysctl_value_string, sysctl_value_u64};
use crate::unix::errno_state;

const CLUSTER_MAP_TTL: Duration = Duration::from_secs(60);
const MAX_CPUS: u32 = 65_535;

/// The host port, released on drop.
pub struct HostPort(pub mach2::port::mach_port_t);

impl HostPort {
    pub fn new() -> Self {
        // SAFETY: returns a send right to the host port; released in `drop`.
        HostPort(unsafe { mach2::mach_init::mach_host_self() })
    }
}

impl Drop for HostPort {
    fn drop(&mut self) {
        // SAFETY: deallocates the right obtained in `new` in our own task.
        unsafe {
            mach2::mach_port::mach_port_deallocate(mach2::traps::mach_task_self(), self.0);
        }
    }
}

/// One CPU's four Mach tick counters, widened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ticks {
    pub user: u64,
    pub system: u64,
    pub idle: u64,
    pub nice: u64,
}

/// busy = user + system + nice, kernel = system, total = busy + idle; scaled to ns at `hz`
/// (raw ticks when `hz` is unknown).
pub fn cpu_time(t: Ticks, hz: u64) -> CpuTime {
    let busy = sat_sum([t.user, t.system, t.nice]);
    let total = sat_add(busy, t.idle);
    let scale = |v: u64| ticks_to_ns(v, hz).unwrap_or(v);
    CpuTime {
        busy: scale(busy),
        kernel: scale(t.system),
        total: scale(total),
    }
}

/// Saturating per-field sum.
pub fn aggregate(times: &[CpuTime]) -> CpuTime {
    times.iter().fold(CpuTime::default(), |a, t| CpuTime {
        busy: sat_add(a.busy, t.busy),
        kernel: sat_add(a.kernel, t.kernel),
        total: sat_add(a.total, t.total),
    })
}

/// Per-CPU class hint from the first byte of `cluster-type`: `P` → 2, `E` → 1; any other value
/// leaves the slot empty, so the core maps every CPU to none.
pub fn cluster_hint(byte: u8) -> Option<i64> {
    match byte {
        b'P' => Some(2),
        b'E' => Some(1),
        _ => None,
    }
}

/// Places `(logical id, hint)` pairs into `ncpu` slots: out-of-range ids and filled slots are
/// ignored; any empty slot makes the whole map unavailable.
pub fn build_class_map(ncpu: usize, entries: &[(usize, Option<i64>)]) -> Vec<Value<i64>> {
    let mut slots: Vec<Option<Option<i64>>> = vec![None; ncpu];
    for &(id, hint) in entries {
        if id < ncpu && slots[id].is_none() {
            slots[id] = Some(hint);
        }
    }
    if slots.iter().any(Option::is_none) {
        return vec![Value::unavailable(); ncpu];
    }
    // a cpu of another cluster type has no class value, so the core maps all to none
    slots
        .into_iter()
        .map(|s| s.flatten().map_or_else(Value::not_applicable, Value::ok))
        .collect()
}

pub struct CpuCollector {
    hz: u64,
    statics: Option<CpuStatic>,
    class_map: Option<(Instant, usize, Vec<Value<i64>>)>,
}

impl CpuCollector {
    pub fn new() -> Self {
        // SAFETY: sysconf has no preconditions.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        CpuCollector {
            hz: u64::try_from(hz).unwrap_or(0),
            statics: None,
            class_map: None,
        }
    }

    pub fn times(&mut self) -> Result<CpuTimes, String> {
        let ticks = read_ticks()?;
        let per: Vec<CpuTime> = ticks.iter().map(|&t| cpu_time(t, self.hz)).collect();
        Ok(CpuTimes {
            aggregate: Value::ok(aggregate(&per)),
            per_cpu: per.into_iter().map(Value::ok).collect(),
        })
    }

    pub fn statics(&mut self) -> CpuStatic {
        let mut s = self.statics.get_or_insert_with(read_statics).clone();
        let n = s.logical_count.get().unwrap_or(0) as usize;
        let fresh = matches!(&self.class_map, Some((t, count, _)) if *count == n && t.elapsed() < CLUSTER_MAP_TTL);
        if !fresh {
            self.class_map = Some((Instant::now(), n, read_class_map(n)));
        }
        if let Some((_, _, map)) = &self.class_map {
            s.class_hint = map.clone();
        }
        s.numa_node = vec![Value::not_supported(); n];
        s
    }
}

fn read_ticks() -> Result<Vec<Ticks>, String> {
    let host = HostPort::new();
    let mut ncpu: libc::natural_t = 0;
    let mut info: libc::processor_info_array_t = std::ptr::null_mut();
    let mut count: libc::mach_msg_type_number_t = 0;
    // SAFETY: all out pointers are valid locals; on success the kernel maps `count` integers at `info`.
    let rc =
        unsafe { libc::host_processor_info(host.0, libc::PROCESSOR_CPU_LOAD_INFO, &mut ncpu, &mut info, &mut count) };
    if rc != 0 || info.is_null() {
        return Err(format!("host_processor_info failed ({rc})"));
    }
    let words = count as usize;
    let result = if (1..=MAX_CPUS).contains(&ncpu) && words == ncpu as usize * libc::CPU_STATE_MAX as usize {
        // SAFETY: the kernel returned `count` contiguous integers at `info`.
        let raw = unsafe { std::slice::from_raw_parts(info, words) };
        let w = |v: libc::integer_t| u64::from(v as u32);
        Ok(raw
            .as_chunks::<{ libc::CPU_STATE_MAX as usize }>()
            .0
            .iter()
            .map(|c| Ticks {
                user: w(c[libc::CPU_STATE_USER as usize]),
                system: w(c[libc::CPU_STATE_SYSTEM as usize]),
                idle: w(c[libc::CPU_STATE_IDLE as usize]),
                nice: w(c[libc::CPU_STATE_NICE as usize]),
            })
            .collect())
    } else {
        Err(format!("host_processor_info returned {ncpu} CPUs, {count} words"))
    };
    // SAFETY: frees the region the kernel mapped into our task above.
    unsafe {
        libc::vm_deallocate(
            mach2::traps::mach_task_self(),
            info as libc::vm_address_t,
            words * std::mem::size_of::<libc::integer_t>(),
        );
    }
    result
}

fn read_statics() -> CpuStatic {
    let positive = |v: Value<u64>| match v.get() {
        Some(0) => Value::unavailable(),
        _ => v,
    };
    let as_u32 = |v: Value<u64>| v.map(|x| u32::try_from(x).unwrap_or(u32::MAX));
    let mut logical = as_u32(positive(sysctl_value_u64("hw.logicalcpu")));
    if !logical.is_ok() {
        logical = std::thread::available_parallelism()
            .map(|n| Value::ok(n.get() as u32))
            .unwrap_or_else(|_| Value::unavailable());
    }
    let freq = match sysctl_u64("hw.cpufrequency").or_else(|_| sysctl_u64("hw.cpufrequency_max")) {
        Ok(hz) if hz > 0 => Value::ok(hz),
        Ok(_) => Value::unavailable(),
        Err(e) => Value::with_state(errno_state(e)),
    };
    let flag = |name: &str| sysctl_value_u64(name).map(|v| v != 0);
    let cache = |name: &str| positive(sysctl_value_u64(name));
    CpuStatic {
        logical_count: logical,
        physical_count: as_u32(positive(sysctl_value_u64("hw.physicalcpu"))),
        package_count: as_u32(positive(sysctl_value_u64("hw.packages"))),
        class_hint: Vec::new(),
        numa_node: Vec::new(),
        model: sysctl_value_string("machdep.cpu.brand_string"),
        caches: CpuCaches {
            l1i: cache("hw.l1icachesize"),
            l1d: cache("hw.l1dcachesize"),
            l1: Value::not_applicable(),
            l2: cache("hw.l2cachesize"),
            l3: cache("hw.l3cachesize"),
        },
        base_clock_hz: freq,
        virt_supported: flag("kern.hv_support"),
        in_vm: flag("kern.hv_vmm_present"),
    }
}

fn read_class_map(ncpu: usize) -> Vec<Value<i64>> {
    if ncpu == 0 {
        return Vec::new();
    }
    let Some(cpus) = iokit::entry_from_path(c"IODeviceTree:/cpus") else {
        return vec![Value::not_supported(); ncpu];
    };
    let mut entries = Vec::with_capacity(ncpu);
    for child in cpus.children(iokit::DEVICE_TREE_PLANE) {
        let id = child
            .property("logical-cpu-id")
            .and_then(|v: CFType| v.downcast::<CFNumber>())
            .and_then(|n| n.to_i64());
        let Some(id) = id.and_then(|i| usize::try_from(i).ok()) else {
            continue;
        };
        let class = child
            .property("cluster-type")
            .and_then(|v: CFType| v.downcast::<CFData>())
            .and_then(|d| d.bytes().first().copied());
        entries.push((id, class.and_then(cluster_hint)));
    }
    if entries.is_empty() {
        // intel macs: no cluster-type, all unknown
        return vec![Value::with_state(State::NotSupported); ncpu];
    }
    build_class_map(ncpu, &entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_map_to_busy_kernel_total() {
        let t = Ticks {
            user: 10,
            system: 5,
            idle: 80,
            nice: 5,
        };
        assert_eq!(
            cpu_time(t, 100),
            CpuTime {
                busy: 200_000_000,
                kernel: 50_000_000,
                total: 1_000_000_000
            }
        );
        assert_eq!(
            cpu_time(t, 0),
            CpuTime {
                busy: 20,
                kernel: 5,
                total: 100
            }
        );
    }

    #[test]
    fn tick_conversion_saturates() {
        let t = Ticks {
            user: u64::MAX,
            system: 1,
            idle: 1,
            nice: 0,
        };
        let c = cpu_time(t, 100);
        assert_eq!(c.busy, u64::MAX);
        assert_eq!(c.total, u64::MAX);
    }

    #[test]
    fn aggregate_sums() {
        let a = CpuTime {
            busy: 1,
            kernel: 2,
            total: 3,
        };
        assert_eq!(
            aggregate(&[a, a]),
            CpuTime {
                busy: 2,
                kernel: 4,
                total: 6
            }
        );
    }

    #[test]
    fn cluster_map_rules() {
        assert_eq!(cluster_hint(b'P'), Some(2));
        assert_eq!(cluster_hint(b'E'), Some(1));
        assert_eq!(cluster_hint(b'M'), None);
        let map = build_class_map(
            3,
            &[(0, Some(1)), (1, Some(2)), (2, Some(2)), (2, Some(1)), (9, Some(1))],
        );
        assert_eq!(map, vec![Value::ok(1), Value::ok(2), Value::ok(2)]);
        let incomplete = build_class_map(2, &[(0, Some(1))]);
        assert!(incomplete.iter().all(|v| v.state == State::Unavailable));
        let unknown = build_class_map(2, &[(0, Some(2)), (1, None)]);
        assert_eq!(unknown[1].state, State::NotApplicable);
        let classes = insider_core::derive::core_classes(&unknown);
        assert!(classes.iter().all(|&c| c == insider_core::raw::CoreClass::None));
    }
}
