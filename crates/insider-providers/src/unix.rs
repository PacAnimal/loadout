//! POSIX helpers shared by the macOS and Linux providers.

use std::collections::HashMap;
use std::ffi::CStr;
use std::ops::RangeInclusive;

use insider_core::raw::{PriorityLevel, ProcessAction};
use insider_core::value::{State, Value};

/// Errno of the last failed libc call.
pub fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Value state for a refused or failed read.
pub fn errno_state(err: i32) -> State {
    match err {
        libc::EPERM | libc::EACCES => State::AccessDenied,
        libc::ENOENT | libc::EOPNOTSUPP => State::NotSupported,
        _ => State::Unavailable,
    }
}

/// The string from a NUL-terminated C pointer, if non-null.
pub fn cstr_ptr(ptr: *const libc::c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: callers pass pointers to NUL-terminated strings owned by the OS for the call's duration.
    Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned())
}

/// uid → user name with `getpwuid_r`, cached per uid.
pub struct UserNames {
    cache: HashMap<u32, Value<String>>,
    buf: Vec<libc::c_char>,
}

impl UserNames {
    pub fn new() -> Self {
        UserNames {
            cache: HashMap::new(),
            buf: vec![0; 4096],
        }
    }

    pub fn get(&mut self, uid: u32) -> Value<String> {
        if let Some(v) = self.cache.get(&uid) {
            return v.clone();
        }
        let v = loop {
            // SAFETY: an all-zero passwd is a valid out value; pointers in it are only read on success.
            let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            // SAFETY: all pointers are valid; `buf` has `len` writable bytes for the strings.
            let rc = unsafe { libc::getpwuid_r(uid, &mut pw, self.buf.as_mut_ptr(), self.buf.len(), &mut result) };
            if rc == libc::ERANGE && self.buf.len() < 1 << 20 {
                let len = self.buf.len() * 2;
                self.buf.resize(len, 0);
                continue;
            }
            break match (rc, result.is_null()) {
                (0, false) => cstr_ptr(pw.pw_name).map_or_else(Value::unavailable, Value::ok),
                (0, true) => Value::ok(uid.to_string()),
                (e, _) => Value::with_state(errno_state(e)),
            };
        };
        self.cache.insert(uid, v.clone());
        v
    }
}

/// Addresses of one interface.
#[derive(Default)]
pub struct Addrs {
    pub mac: Option<String>,
    pub v4: Vec<String>,
    pub v6: Vec<String>,
}

/// IP addresses per interface from `getifaddrs`; `link` decodes the platform's link-layer address.
pub fn read_addrs(link: fn(&libc::sockaddr) -> Option<String>) -> HashMap<String, Addrs> {
    let mut map: HashMap<String, Addrs> = HashMap::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `head` is a valid out pointer; the list is freed below.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return map;
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is a node of the list getifaddrs returned and not yet freed.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        let (Some(name), false) = (cstr_ptr(ifa.ifa_name), ifa.ifa_addr.is_null()) else {
            continue;
        };
        // SAFETY: `ifa_addr` is non-null and points to a sockaddr of at least its header.
        let sa = unsafe { &*ifa.ifa_addr };
        let entry = map.entry(name).or_default();
        match i32::from(sa.sa_family) {
            libc::AF_INET => {
                // SAFETY: AF_INET addresses are sockaddr_in.
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                entry.v4.push(ip.to_string());
            }
            libc::AF_INET6 => {
                // SAFETY: AF_INET6 addresses are sockaddr_in6.
                let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                let ip = std::net::Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                entry.v6.push(ip.to_string());
            }
            _ => {
                if let Some(mac) = link(sa) {
                    entry.mac = Some(mac);
                }
            }
        }
    }
    // SAFETY: frees the list returned by getifaddrs exactly once.
    unsafe { libc::freeifaddrs(head) };
    map
}

/// Colon-separated lowercase hex.
#[cfg(target_os = "macos")]
pub fn format_mac(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

/// Core priority level → nice.
pub fn nice_for(level: PriorityLevel) -> i32 {
    match level {
        PriorityLevel::Realtime => -20,
        PriorityLevel::High => -10,
        PriorityLevel::AboveNormal => -5,
        PriorityLevel::Normal => 0,
        PriorityLevel::BelowNormal => 5,
        PriorityLevel::Low => 10,
    }
}

/// The signal an action sends; `None` for priority changes or a signal outside `range`.
pub fn signal_for(action: ProcessAction, range: RangeInclusive<i32>) -> Option<i32> {
    match action {
        ProcessAction::Terminate => Some(libc::SIGTERM),
        ProcessAction::Kill => Some(libc::SIGKILL),
        ProcessAction::Suspend => Some(libc::SIGSTOP),
        ProcessAction::Resume => Some(libc::SIGCONT),
        ProcessAction::Signal(n) => range.contains(&n).then_some(n),
        ProcessAction::SetPriority(_) => None,
    }
}

/// errno of a failed signal / `setpriority`.
pub fn action_error(err: i32) -> State {
    match err {
        libc::EPERM | libc::EACCES => State::AccessDenied,
        libc::ESRCH => State::Unavailable,
        e => State::Error(std::io::Error::from_raw_os_error(e).to_string()),
    }
}

/// Identity re-check: the stored start time against the one read now. Gone or a different start
/// time → `unavailable` ("exited or PID reused"). An unreadable start time passes only when the
/// stored key never had one (start time 0); otherwise it is refused.
pub fn identity(stored: u64, live: Result<u64, State>) -> Result<(), State> {
    match live {
        Ok(now) if stored != 0 && now == stored => Ok(()),
        Ok(_) => Err(State::Unavailable),
        Err(State::AccessDenied) if stored == 0 => Ok(()),
        Err(State::AccessDenied) => Err(State::AccessDenied),
        Err(_) => Err(State::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errno_states() {
        assert_eq!(errno_state(libc::EPERM), State::AccessDenied);
        assert_eq!(errno_state(libc::EACCES), State::AccessDenied);
        assert_eq!(errno_state(libc::ENOENT), State::NotSupported);
        assert_eq!(errno_state(libc::EIO), State::Unavailable);
    }

    #[test]
    fn errno_mapping() {
        assert_eq!(action_error(libc::EPERM), State::AccessDenied);
        assert_eq!(action_error(libc::EACCES), State::AccessDenied);
        assert_eq!(action_error(libc::ESRCH), State::Unavailable);
        assert!(matches!(action_error(libc::EINVAL), State::Error(t) if !t.is_empty()));
    }

    #[test]
    fn signals() {
        let r = || 1..=31;
        assert_eq!(signal_for(ProcessAction::Terminate, r()), Some(libc::SIGTERM));
        assert_eq!(signal_for(ProcessAction::Kill, r()), Some(libc::SIGKILL));
        assert_eq!(signal_for(ProcessAction::Suspend, r()), Some(libc::SIGSTOP));
        assert_eq!(signal_for(ProcessAction::Resume, r()), Some(libc::SIGCONT));
        assert_eq!(signal_for(ProcessAction::Signal(1), r()), Some(1));
        assert_eq!(signal_for(ProcessAction::Signal(0), r()), None);
        assert_eq!(signal_for(ProcessAction::Signal(32), r()), None);
        assert_eq!(signal_for(ProcessAction::Signal(64), 1..=64), Some(64));
        assert_eq!(signal_for(ProcessAction::SetPriority(PriorityLevel::Low), r()), None);
    }

    #[test]
    fn priorities() {
        assert_eq!(nice_for(PriorityLevel::Realtime), -20);
        assert_eq!(nice_for(PriorityLevel::Normal), 0);
        assert_eq!(nice_for(PriorityLevel::Low), 10);
    }

    #[test]
    fn identity_rules() {
        assert_eq!(identity(5, Ok(5)), Ok(()));
        assert_eq!(identity(5, Ok(6)), Err(State::Unavailable));
        assert_eq!(identity(0, Ok(6)), Err(State::Unavailable));
        assert_eq!(identity(5, Err(State::Unavailable)), Err(State::Unavailable));
        assert_eq!(identity(0, Err(State::Unavailable)), Err(State::Unavailable));
        assert_eq!(identity(5, Err(State::AccessDenied)), Err(State::AccessDenied));
        assert_eq!(identity(0, Err(State::AccessDenied)), Ok(()));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn mac_format() {
        assert_eq!(format_mac(&[0, 0x1b, 0xff]), "00:1b:ff");
    }
}
