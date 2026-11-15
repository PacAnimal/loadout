//! Small safe wrappers over sysctl, errno and Mach time shared by the macOS collectors.

use std::ffi::{CStr, CString, c_void};
use std::sync::OnceLock;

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

/// Raw bytes of `sysctlbyname(name)`.
pub fn sysctl_bytes(name: &str) -> Result<Vec<u8>, i32> {
    let cname = CString::new(name).map_err(|_| libc::EINVAL)?;
    let mut size: libc::size_t = 0;
    // SAFETY: size query with a null buffer; `cname` is NUL-terminated and outlives the call.
    let rc = unsafe { libc::sysctlbyname(cname.as_ptr(), std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) };
    if rc != 0 {
        return Err(errno());
    }
    let mut buf = vec![0u8; size];
    // SAFETY: `buf` has `size` writable bytes; the kernel writes at most `size` and updates it.
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            buf.as_mut_ptr().cast::<c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(errno());
    }
    buf.truncate(size);
    Ok(buf)
}

/// Integer sysctl, accepted when the returned size is 4 or 8 bytes.
pub fn sysctl_u64(name: &str) -> Result<u64, i32> {
    let bytes = sysctl_bytes(name)?;
    int_from_bytes(&bytes).ok_or(libc::EINVAL)
}

/// Little helper for 4- or 8-byte native integers.
pub fn int_from_bytes(bytes: &[u8]) -> Option<u64> {
    match bytes.len() {
        4 => Some(u64::from(u32::from_ne_bytes(bytes.try_into().ok()?))),
        8 => Some(u64::from_ne_bytes(bytes.try_into().ok()?)),
        _ => None,
    }
}

/// NUL-terminated string sysctl.
pub fn sysctl_string(name: &str) -> Result<String, i32> {
    let bytes = sysctl_bytes(name)?;
    Ok(c_bytes_to_string(&bytes))
}

/// Text up to the first NUL, lossy UTF-8.
pub fn c_bytes_to_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Same for a `c_char` array.
pub fn c_chars_to_string(chars: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = chars.iter().map(|&c| c as u8).collect();
    c_bytes_to_string(&bytes)
}

/// A sysctl integer as a stated value.
pub fn sysctl_value_u64(name: &str) -> Value<u64> {
    Value::from_result(sysctl_u64(name).map_err(errno_state))
}

pub fn sysctl_value_string(name: &str) -> Value<String> {
    Value::from_result(sysctl_string(name).map_err(errno_state))
}

/// Mach timebase as (numer, denom); `None` when the call fails or denom is 0.
pub fn timebase() -> Option<(u32, u32)> {
    static TB: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    *TB.get_or_init(|| {
        let mut info = mach2::mach_time::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: `info` is a valid out pointer for the duration of the call.
        let rc = unsafe { mach2::mach_time::mach_timebase_info(&mut info) };
        (rc == 0 && info.denom != 0).then_some((info.numer, info.denom))
    })
}

/// Mach absolute-time units to ns, saturating.
pub fn abs_to_ns(abs: u64, tb: (u32, u32)) -> u64 {
    let (numer, denom) = tb;
    if denom == 0 {
        return 0;
    }
    let ns = u128::from(abs) * u128::from(numer) / u128::from(denom);
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// The string from a NUL-terminated C pointer, if non-null.
pub fn cstr_ptr(ptr: *const libc::c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: callers pass pointers to NUL-terminated strings owned by the OS for the call's duration.
    Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abs_conversion() {
        assert_eq!(abs_to_ns(3, (125, 3)), 125);
        assert_eq!(abs_to_ns(10, (1, 1)), 10);
        assert_eq!(abs_to_ns(u64::MAX, (125, 3)), u64::MAX);
        assert_eq!(abs_to_ns(5, (1, 0)), 0);
    }

    #[test]
    fn ints_and_strings() {
        assert_eq!(int_from_bytes(&7u32.to_ne_bytes()), Some(7));
        assert_eq!(int_from_bytes(&9u64.to_ne_bytes()), Some(9));
        assert_eq!(int_from_bytes(&[1, 2]), None);
        assert_eq!(c_bytes_to_string(b"abc\0def"), "abc");
        assert_eq!(c_bytes_to_string(b"xyz"), "xyz");
    }

    #[test]
    fn errno_states() {
        assert_eq!(errno_state(libc::EPERM), State::AccessDenied);
        assert_eq!(errno_state(libc::EACCES), State::AccessDenied);
        assert_eq!(errno_state(libc::ENOENT), State::NotSupported);
        assert_eq!(errno_state(libc::EIO), State::Unavailable);
    }
}
