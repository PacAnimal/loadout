//! Small readers for procfs / sysfs text shared by the Linux collectors.

use std::io::{self, Read};
use std::path::Path;

use loadout_core::value::{State, Value};

use crate::unix::errno_state;

/// Whole file as text, at most `max` bytes (procfs files report size 0, so read to EOF).
pub fn read_capped(path: impl AsRef<Path>, max: u64) -> io::Result<String> {
    let mut s = String::new();
    std::fs::File::open(path)?.take(max).read_to_string(&mut s)?;
    Ok(s)
}

/// Trimmed text of a small sysfs / procfs attribute; `None` when unreadable or empty.
pub fn attr(path: impl AsRef<Path>) -> Option<String> {
    let s = read_capped(path, 64 * 1024).ok()?;
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// A sysfs attribute parsed as an unsigned integer.
pub fn attr_u64(path: impl AsRef<Path>) -> Option<u64> {
    attr(path)?.parse().ok()
}

/// Value state for a failed file read.
pub fn io_state(e: &io::Error) -> State {
    e.raw_os_error().map_or(State::Unavailable, errno_state)
}

/// First unsigned integer after `key:` on its line (`/proc/meminfo`, `/proc/<pid>/status` form).
pub fn kv_u64(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k == key).then(|| v.split_whitespace().next()?.parse().ok())?
    })
}

/// Whitespace-separated `key value` lines (`/proc/vmstat`, `/proc/<pid>/io` after `:`).
pub fn kv_space_u64(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        let k = it.next()?.trim_end_matches(':');
        (k == key).then(|| it.next()?.parse().ok())?
    })
}

/// `kB × 1024` as a stated value; missing → `unavailable`.
pub fn kib(text: &str, key: &str) -> Value<u64> {
    kv_u64(text, key).map_or_else(Value::unavailable, |v| Value::ok(v.saturating_mul(1024)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_values() {
        let t = "MemTotal:       16000 kB\nMemFree: 12 kB\nUid:\t1000\t1000\t1000\t1000\n";
        assert_eq!(kv_u64(t, "MemTotal"), Some(16000));
        assert_eq!(kv_u64(t, "Uid"), Some(1000));
        assert_eq!(kv_u64(t, "Mem"), None);
        assert_eq!(kib(t, "MemFree"), Value::ok(12 * 1024));
        assert_eq!(kib(t, "Nope").state, State::Unavailable);
        let v = "pswpin 7\npswpout 9\nsyscr: 3\n";
        assert_eq!(kv_space_u64(v, "pswpout"), Some(9));
        assert_eq!(kv_space_u64(v, "syscr"), Some(3));
    }

    #[test]
    fn io_states() {
        assert_eq!(
            io_state(&io::Error::from_raw_os_error(libc::EACCES)),
            State::AccessDenied
        );
        assert_eq!(io_state(&io::Error::from_raw_os_error(libc::ESRCH)), State::Unavailable);
        assert_eq!(io_state(&io::Error::other("x")), State::Unavailable);
    }
}
