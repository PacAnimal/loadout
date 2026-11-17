//! System facts.

use std::time::{SystemTime, UNIX_EPOCH};

use insider_core::raw::SystemInfo;
use insider_core::value::Value;

use super::procfs::{attr, read_capped};

/// Value of `key` in os-release text, quotes and escapes removed.
pub fn os_release(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.trim().split_once('=')?;
        if k.trim() != key {
            return None;
        }
        let v = v.trim();
        let v = match v.as_bytes().first() {
            Some(&q @ (b'"' | b'\'')) if v.len() >= 2 && v.as_bytes()[v.len() - 1] == q => &v[1..v.len() - 1],
            _ => v,
        };
        let mut out = String::with_capacity(v.len());
        let mut chars = v.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                out.extend(chars.next());
            } else {
                out.push(c);
            }
        }
        (!out.is_empty()).then_some(out)
    })
}

/// Boot time from wall clock and uptime; 0 uptime → none.
pub fn boot_time(now_s: u64, uptime_s: u64) -> Option<u64> {
    (uptime_s > 0 && now_s > uptime_s).then(|| now_s - uptime_s)
}

/// `CLOCK_BOOTTIME` tv_sec; failure or ≤ 0 → none.
fn uptime() -> Option<u64> {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid out pointer.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } != 0 {
        return None;
    }
    u64::try_from(ts.tv_sec).ok().filter(|&s| s > 0)
}

/// `gethostname` (256 B).
fn hostname() -> Value<String> {
    let mut buf = [0u8; 257];
    // SAFETY: `buf` is writable for 256 bytes; the last byte stays NUL.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), 256) } != 0 {
        return Value::unavailable();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let s = String::from_utf8_lossy(&buf[..end]).into_owned();
    if s.is_empty() {
        Value::unavailable()
    } else {
        Value::ok(s)
    }
}

fn opt(v: Option<String>) -> Value<String> {
    v.map_or_else(Value::unavailable, Value::ok)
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
        let up = uptime();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        s.uptime_s = up.map_or_else(Value::unavailable, Value::ok);
        s.boot_time_unix_s = up
            .and_then(|u| boot_time(now, u))
            .map_or_else(Value::unavailable, Value::ok);
        s
    }
}

fn read_fixed() -> SystemInfo {
    let rel = read_capped("/etc/os-release", 64 * 1024)
        .or_else(|_| read_capped("/usr/lib/os-release", 64 * 1024))
        .unwrap_or_default();
    SystemInfo {
        boot_time_unix_s: Value::unavailable(),
        uptime_s: Value::unavailable(),
        hostname: hostname(),
        os_name: opt(os_release(&rel, "NAME")),
        os_version: opt(os_release(&rel, "VERSION_ID").or_else(|| os_release(&rel, "VERSION"))),
        kernel_version: opt(attr("/proc/sys/kernel/osrelease")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_parsing() {
        let t = "PRETTY_NAME=\"Debian GNU/Linux 12 (bookworm)\"\nNAME='Debian GNU/Linux'\nVERSION_ID=\"12\"\n\
                 ID=debian\n# comment\nQUOTED=\"a \\\"b\\\" c\"\nEMPTY=\"\"\n";
        assert_eq!(os_release(t, "NAME").as_deref(), Some("Debian GNU/Linux"));
        assert_eq!(os_release(t, "VERSION_ID").as_deref(), Some("12"));
        assert_eq!(os_release(t, "ID").as_deref(), Some("debian"));
        assert_eq!(os_release(t, "QUOTED").as_deref(), Some("a \"b\" c"));
        assert_eq!(
            os_release(t, "PRETTY_NAME").as_deref(),
            Some("Debian GNU/Linux 12 (bookworm)")
        );
        assert_eq!(os_release(t, "EMPTY"), None);
        assert_eq!(os_release(t, "VERSION"), None);
    }

    #[test]
    fn boot() {
        assert_eq!(boot_time(1_000, 100), Some(900));
        assert_eq!(boot_time(1_000, 0), None);
        assert_eq!(boot_time(50, 100), None);
    }
}
