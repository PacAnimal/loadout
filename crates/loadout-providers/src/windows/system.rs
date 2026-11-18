//! OS name, version, host name, boot time.

use std::time::{SystemTime, UNIX_EPOCH};

use loadout_core::raw::SystemInfo;
use loadout_core::value::Value;
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW, GetTickCount64, OSVERSIONINFOW,
};

use super::win::{from_wide, reg_dword, reg_string};

const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
const WIN11_BUILD: u32 = 22_000;

/// ProductName with "Windows 10" → "Windows 11" on build ≥ 22000.
pub fn os_name(product: Option<&str>, build: Option<u32>) -> Option<String> {
    let win11 = build.is_some_and(|b| b >= WIN11_BUILD);
    match product.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) if win11 => Some(p.replacen("Windows 10", "Windows 11", 1)),
        Some(p) => Some(p.to_string()),
        None => build.map(|b| if b >= WIN11_BUILD { "Windows 11" } else { "Windows 10" }.to_string()),
    }
}

/// Display version (or release id) and `build.ubr`, e.g. `23H2 (22631.4460)`.
pub fn os_version(display: Option<&str>, build: Option<u32>, ubr: Option<u32>) -> Option<String> {
    let build = match (build, ubr) {
        (Some(b), Some(u)) => Some(format!("{b}.{u}")),
        (Some(b), None) => Some(b.to_string()),
        _ => None,
    };
    match (display.map(str::trim).filter(|d| !d.is_empty()), build) {
        (Some(d), Some(b)) => Some(format!("{d} ({b})")),
        (Some(d), None) => Some(d.to_string()),
        (None, b) => b,
    }
}

/// `GetTickCount64` ms → s, truncating; 0 → none.
pub fn uptime_s(ms: u64) -> Option<u64> {
    (ms > 0).then_some(ms / 1000)
}

/// Boot time from wall clock and uptime.
pub fn boot_time(now_s: u64, uptime_s: u64) -> Option<u64> {
    now_s.checked_sub(uptime_s).filter(|&b| b > 0)
}

fn opt(v: Option<String>) -> Value<String> {
    v.map_or_else(Value::unavailable, Value::ok)
}

/// `RtlGetVersion` (major, minor, build).
fn rtl_version() -> Option<(u32, u32, u32)> {
    let mut v = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: `v` is a valid out pointer with its size set.
    if unsafe { RtlGetVersion(&mut v) } < 0 {
        return None;
    }
    Some((v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber))
}

fn hostname() -> Value<String> {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` UTF-16 units.
    if unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, buf.as_mut_ptr(), &mut len) } == 0 {
        return Value::unavailable();
    }
    let s = from_wide(&buf[..(len as usize).min(buf.len())]);
    if s.is_empty() {
        Value::unavailable()
    } else {
        Value::ok(s)
    }
}

/// Static facts read once; uptime every call.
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
        let up = uptime_s(unsafe { GetTickCount64() });
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        s.uptime_s = up.map_or_else(Value::unavailable, Value::ok);
        s.boot_time_unix_s = up
            .and_then(|u| boot_time(now, u))
            .map_or_else(Value::unavailable, Value::ok);
        s
    }
}

fn read_fixed() -> SystemInfo {
    let rtl = rtl_version();
    let reg = |v| reg_string(CURRENT_VERSION, v, 512).ok();
    let build = reg("CurrentBuildNumber")
        .and_then(|b| b.trim().parse().ok())
        .or(rtl.map(|r| r.2));
    let ubr = reg_dword(CURRENT_VERSION, "UBR").ok();
    let display = reg("DisplayVersion").or_else(|| reg("ReleaseId"));
    SystemInfo {
        boot_time_unix_s: Value::unavailable(),
        uptime_s: Value::unavailable(),
        hostname: hostname(),
        os_name: opt(os_name(reg("ProductName").as_deref(), build)),
        os_version: opt(os_version(display.as_deref(), build, ubr)),
        kernel_version: opt(rtl.map(|(a, b, c)| format!("{a}.{b}.{c}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name() {
        assert_eq!(
            os_name(Some("Windows 10 Pro"), Some(22631)).as_deref(),
            Some("Windows 11 Pro")
        );
        assert_eq!(
            os_name(Some("Windows 10 Pro"), Some(19045)).as_deref(),
            Some("Windows 10 Pro")
        );
        assert_eq!(os_name(Some(" "), Some(22000)).as_deref(), Some("Windows 11"));
        assert_eq!(os_name(None, Some(19041)).as_deref(), Some("Windows 10"));
        assert_eq!(os_name(None, None), None);
    }

    #[test]
    fn version() {
        assert_eq!(
            os_version(Some("23H2"), Some(22631), Some(4460)).as_deref(),
            Some("23H2 (22631.4460)")
        );
        assert_eq!(os_version(Some("2009"), None, None).as_deref(), Some("2009"));
        assert_eq!(os_version(None, Some(19045), None).as_deref(), Some("19045"));
        assert_eq!(os_version(None, None, Some(1)), None);
    }

    #[test]
    fn uptime() {
        assert_eq!(uptime_s(0), None);
        assert_eq!(uptime_s(1_999), Some(1));
        assert_eq!(boot_time(1_000, 100), Some(900));
        assert_eq!(boot_time(50, 100), None);
    }
}
