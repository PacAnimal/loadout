//! System facts.

use insider_core::raw::SystemInfo;
use insider_core::value::Value;

use super::sys::{abs_to_ns, sysctl_bytes, sysctl_value_string, timebase};

/// Continuous-time ns → whole seconds.
pub fn uptime_s(continuous: u64, tb: Option<(u32, u32)>) -> u64 {
    tb.map_or(0, |tb| abs_to_ns(continuous, tb) / 1_000_000_000)
}

/// Static facts read once; uptime every tick.
pub struct SystemCollector {
    fixed: Option<SystemInfo>,
}

impl SystemCollector {
    pub fn new() -> Self {
        SystemCollector { fixed: None }
    }

    pub fn read(&mut self) -> SystemInfo {
        let mut s = self.fixed.get_or_insert_with(read_fixed).clone();
        // SAFETY: no preconditions.
        let cont = unsafe { mach2::mach_time::mach_continuous_time() };
        let mut up = uptime_s(cont, timebase());
        if up == 0 {
            // fallback: uptime excluding sleep
            let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: `ts` is a valid out pointer.
            if unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut ts) } == 0 {
                up = u64::try_from(ts.tv_sec).unwrap_or(0);
            }
        }
        s.uptime_s = if up > 0 { Value::ok(up) } else { Value::unavailable() };
        s
    }
}

fn read_fixed() -> SystemInfo {
    let boot = sysctl_bytes("kern.boottime").ok().and_then(|b| {
        (b.len() >= std::mem::size_of::<libc::timeval>()).then(|| {
            // SAFETY: the buffer holds a timeval; read_unaligned copes with alignment.
            let tv: libc::timeval = unsafe { std::ptr::read_unaligned(b.as_ptr().cast()) };
            u64::try_from(tv.tv_sec).unwrap_or(0)
        })
    });
    SystemInfo {
        boot_time_unix_s: boot.filter(|&s| s > 0).map_or_else(Value::unavailable, Value::ok),
        uptime_s: Value::unavailable(),
        hostname: sysctl_value_string("kern.hostname"),
        os_name: Value::ok("macOS".to_string()),
        os_version: sysctl_value_string("kern.osproductversion"),
        kernel_version: sysctl_value_string("kern.osrelease"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uptime_conversion() {
        assert_eq!(uptime_s(3_500_000_000, Some((1, 1))), 3);
        assert_eq!(uptime_s(24_000_000, Some((125, 3))), 1);
        assert_eq!(uptime_s(5_000_000_000, None), 0);
    }
}
