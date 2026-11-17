//! Mach VM statistics, swap and the kernel memory-pressure level.
//!

use insider_core::arith::{sat_add, sat_mul};
use insider_core::raw::Memory;
use insider_core::value::{State, Value};

use super::cpu::HostPort;
use super::sys::{sysctl_bytes, sysctl_u64};
use crate::unix::errno_state;

/// The `vm_statistics64` counts the provider uses, in pages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VmCounts {
    pub free: u64,
    pub inactive: u64,
    pub wire: u64,
    pub purgeable: u64,
    pub compressor: u64,
    pub external: u64,
    pub internal: u64,
}

/// Byte fields from page counts.
pub fn memory_fields(physical: u64, page: u64, c: VmCounts) -> Memory {
    let bytes = |pages: u64| sat_mul(pages, page).min(physical);
    let available = bytes(sat_add(c.free, c.inactive));
    let used = physical - available;
    Memory {
        total: Value::ok(physical),
        available: Value::ok(available),
        app: Value::ok(bytes(c.internal.saturating_sub(c.purgeable))),
        cached: Value::ok(bytes(sat_add(c.external, c.purgeable))),
        compressed: Value::ok(bytes(c.compressor).min(used)),
        wired: Value::ok(bytes(c.wire)),
        buffers: Value::not_applicable(),
        shared: Value::not_applicable(),
        slab: Value::not_applicable(),
        commit_limit: Value::not_supported(),
        pagefile_used: Value::not_applicable(),
        pagefile_total: Value::not_applicable(),
        stall_pct: Value::not_applicable(),
        page_ins: Value::not_supported(),
        page_outs: Value::not_supported(),
        ..Memory::default()
    }
}

/// Kernel value → level 0 / 1 / 2.
pub fn pressure_level(kernel: u64) -> Option<u8> {
    match kernel {
        1 => Some(0),
        2 => Some(1),
        4 => Some(2),
        _ => None,
    }
}

pub fn read() -> Result<Memory, String> {
    let physical = sysctl_u64("hw.memsize").map_err(|_| "sysctl hw.memsize failed".to_string())?;
    let host = HostPort::new();
    let page = page_size(&host);
    let counts = vm_counts(&host).ok_or_else(|| "Mach VM statistics failed".to_string())?;
    let mut m = memory_fields(physical, page, counts);
    let used = m.total.value - m.available.value;

    match swap() {
        Ok((u, t)) => {
            m.swap_used = Value::ok(u);
            m.swap_total = Value::ok(t);
            m.committed = Value::ok(sat_add(used, u));
        }
        Err(state) => {
            m.swap_used = Value::with_state(state.clone());
            m.swap_total = Value::with_state(state);
            m.committed = Value::unavailable();
        }
    }

    m.kernel_level = match sysctl_bytes("kern.memorystatus_vm_pressure_level") {
        Ok(b) if b.len() == 4 => {
            let v = i32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
            u64::try_from(v)
                .ok()
                .and_then(pressure_level)
                .map_or_else(Value::unavailable, Value::ok)
        }
        Ok(_) => Value::unavailable(),
        Err(e) => Value::with_state(errno_state(e)),
    };
    Ok(m)
}

fn page_size(host: &HostPort) -> u64 {
    let mut page: libc::vm_size_t = 0;
    // SAFETY: `page` is a valid out pointer; the host port is live.
    let rc = unsafe { host_page_size(host.0, &mut page) };
    if rc == 0 { page as u64 } else { 0 }
}

fn vm_counts(host: &HostPort) -> Option<VmCounts> {
    // SAFETY: an all-zero vm_statistics64 is a valid value of this plain C struct.
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: `stats` has room for `count` integers; the kernel updates `count`.
    let rc = unsafe {
        libc::host_statistics64(
            host.0,
            libc::HOST_VM_INFO64,
            (&mut stats as *mut libc::vm_statistics64).cast::<libc::integer_t>(),
            &mut count,
        )
    };
    if rc != 0 || count <= 37 {
        return None;
    }
    let s = stats;
    Some(VmCounts {
        free: u64::from(s.free_count),
        inactive: u64::from(s.inactive_count),
        wire: u64::from(s.wire_count),
        purgeable: u64::from(s.purgeable_count),
        compressor: u64::from(s.compressor_page_count),
        external: u64::from(s.external_page_count),
        internal: u64::from(s.internal_page_count),
    })
}

fn swap() -> Result<(u64, u64), State> {
    let b = sysctl_bytes("vm.swapusage").map_err(|_| State::Unavailable)?;
    if b.len() < std::mem::size_of::<libc::xsw_usage>() {
        return Err(State::Unavailable);
    }
    // SAFETY: the buffer holds at least one xsw_usage; read_unaligned copes with Vec alignment.
    let x: libc::xsw_usage = unsafe { std::ptr::read_unaligned(b.as_ptr().cast()) };
    Ok((x.xsu_used, x.xsu_total))
}

unsafe extern "C" {
    fn host_page_size(host: libc::host_t, out: *mut libc::vm_size_t) -> libc::kern_return_t;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_from_pages() {
        let c = VmCounts {
            free: 10,
            inactive: 20,
            wire: 5,
            purgeable: 3,
            compressor: 4,
            external: 7,
            internal: 13,
        };
        let m = memory_fields(1000, 10, c);
        assert_eq!(m.available.get(), Some(300));
        assert_eq!(m.app.get(), Some(100));
        assert_eq!(m.cached.get(), Some(100));
        assert_eq!(m.compressed.get(), Some(40));
        assert_eq!(m.wired.get(), Some(50));
    }

    #[test]
    fn fields_are_capped() {
        let c = VmCounts {
            free: u64::MAX,
            purgeable: 9,
            internal: 2,
            compressor: 50,
            ..VmCounts::default()
        };
        let m = memory_fields(100, 4096, c);
        assert_eq!(m.available.get(), Some(100));
        assert_eq!(m.app.get(), Some(0));
        assert_eq!(m.compressed.get(), Some(0));
        let zero = memory_fields(
            100,
            0,
            VmCounts {
                free: 5,
                ..VmCounts::default()
            },
        );
        assert_eq!(zero.available.get(), Some(0));
    }

    #[test]
    fn pressure_levels() {
        assert_eq!(pressure_level(1), Some(0));
        assert_eq!(pressure_level(2), Some(1));
        assert_eq!(pressure_level(4), Some(2));
        assert_eq!(pressure_level(3), None);
    }
}
