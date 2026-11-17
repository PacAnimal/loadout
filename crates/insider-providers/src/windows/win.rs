//! Win32 helpers shared by the Windows collectors.

use insider_core::value::State;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_PRIVILEGE_NOT_HELD,
    ERROR_SUCCESS, FILETIME, GetLastError,
};
use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
    PDH_RAW_COUNTER, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue,
    PdhGetRawCounterValue, PdhOpenQueryW,
};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};

/// `PDH_FMT_NOCAP100` (pdh.h).
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;

/// A live PDH query with one English-named counter; closed on drop.
pub struct PdhCounter {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

// SAFETY: PDH handles are process-wide and may be used from any thread, one at a time.
unsafe impl Send for PdhCounter {}

impl PdhCounter {
    /// Opens a query and adds `path`; `Err` carries the PDH status.
    pub fn open(path: &str) -> Result<Self, u32> {
        let mut query: PDH_HQUERY = std::ptr::null_mut();
        // SAFETY: a null data source selects live data; `query` is a valid out pointer.
        let rc = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) };
        if rc != 0 {
            return Err(rc);
        }
        let wide = to_wide(path);
        let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
        // SAFETY: `query` is open; `wide` is NUL-terminated; `counter` is a valid out pointer.
        let rc = unsafe { PdhAddEnglishCounterW(query, wide.as_ptr(), 0, &mut counter) };
        if rc != 0 {
            // SAFETY: `query` is open and not used again.
            unsafe { PdhCloseQuery(query) };
            return Err(rc);
        }
        Ok(PdhCounter { query, counter })
    }

    /// `PdhCollectQueryData`; `Err` carries the PDH status.
    pub fn collect(&self) -> Result<(), u32> {
        // SAFETY: `self.query` is open.
        match unsafe { PdhCollectQueryData(self.query) } {
            0 => Ok(()),
            rc => Err(rc),
        }
    }

    /// Formatted double without the 100 cap; `None` unless CStatus is valid or new data.
    pub fn double(&self) -> Option<f64> {
        let mut v = PDH_FMT_COUNTERVALUE::default();
        // SAFETY: `self.counter` belongs to the open query; `v` is a valid out pointer.
        let rc = unsafe {
            PdhGetFormattedCounterValue(
                self.counter,
                PDH_FMT_DOUBLE | PDH_FMT_NOCAP100,
                std::ptr::null_mut(),
                &mut v,
            )
        };
        if rc != 0 || !matches!(v.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA) {
            return None;
        }
        // SAFETY: PDH_FMT_DOUBLE fills the double member.
        Some(unsafe { v.Anonymous.doubleValue })
    }

    /// Raw FirstValue; `None` unless CStatus is valid or new data.
    pub fn raw_first(&self) -> Option<i64> {
        let mut v = PDH_RAW_COUNTER::default();
        // SAFETY: `self.counter` belongs to the open query; `v` is a valid out pointer.
        let rc = unsafe { PdhGetRawCounterValue(self.counter, std::ptr::null_mut(), &mut v) };
        if rc != 0 || !matches!(v.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA) {
            return None;
        }
        Some(v.FirstValue)
    }
}

impl Drop for PdhCounter {
    fn drop(&mut self) {
        // SAFETY: `self.query` is open and dropped once.
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// The calling thread's last Win32 error.
pub fn last_error() -> u32 {
    // SAFETY: GetLastError has no preconditions.
    unsafe { GetLastError() }
}

/// Value state for a refused or failed call.
pub fn error_state(code: u32) -> State {
    match code {
        ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD => State::AccessDenied,
        ERROR_FILE_NOT_FOUND | ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION => State::NotSupported,
        _ => State::Unavailable,
    }
}

/// A UTF-16 buffer up to its first NUL.
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// NUL-terminated UTF-16 for Win32 `W` calls.
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A FILETIME as one 100 ns count.
pub fn filetime_100ns(ft: &FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

/// A `REG_SZ` value under HKLM, at most `max_bytes`; `Err` carries the Win32 error.
pub fn reg_string(subkey: &str, value: &str, max_bytes: usize) -> Result<String, u32> {
    let (k, v) = (to_wide(subkey), to_wide(value));
    let mut buf = vec![0u16; max_bytes.div_ceil(2).max(1)];
    let mut cb = u32::try_from(buf.len() * 2).unwrap_or(u32::MAX);
    // SAFETY: both names are NUL-terminated; `buf` is writable for `cb` bytes.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            k.as_ptr(),
            v.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut cb,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(rc);
    }
    Ok(from_wide(&buf))
}

/// A `REG_DWORD` value under HKLM; `Err` carries the Win32 error.
pub fn reg_dword(subkey: &str, value: &str) -> Result<u32, u32> {
    let (k, v) = (to_wide(subkey), to_wide(value));
    let mut out = 0u32;
    let mut cb = 4u32;
    // SAFETY: both names are NUL-terminated; `out` is writable for 4 bytes.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            k.as_ptr(),
            v.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut out).cast(),
            &mut cb,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(rc);
    }
    Ok(out)
}

/// A kernel handle closed with `CloseHandle` on drop.
pub struct OwnedHandle(windows_sys::Win32::Foundation::HANDLE);

impl OwnedHandle {
    /// `None` for a null or `INVALID_HANDLE_VALUE` result.
    pub fn new(h: windows_sys::Win32::Foundation::HANDLE) -> Option<Self> {
        (!h.is_null() && h != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE).then_some(OwnedHandle(h))
    }

    pub fn raw(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and owned by this guard; it is closed exactly once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// `OpenProcess(access)`; the error is the Win32 code.
pub fn open_process(pid: u32, access: u32) -> Result<OwnedHandle, u32> {
    // SAFETY: OpenProcess has no memory preconditions.
    let h = unsafe { windows_sys::Win32::System::Threading::OpenProcess(access, 0, pid) };
    OwnedHandle::new(h).ok_or_else(last_error)
}

/// An export of an already loaded module (ntdll, kernel32), or `None`.
pub fn proc_address(module: &str, name: &std::ffi::CStr) -> windows_sys::Win32::Foundation::FARPROC {
    let wide = to_wide(module);
    // SAFETY: `wide` is NUL-terminated; no module is loaded or freed by this call.
    let m = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(wide.as_ptr()) };
    if m.is_null() {
        return None;
    }
    // SAFETY: `m` is a loaded module and `name` is NUL-terminated.
    unsafe { windows_sys::Win32::System::LibraryLoader::GetProcAddress(m, name.as_ptr().cast()) }
}

/// The system message for a Win32 error code.
pub fn error_text(code: u32) -> String {
    std::io::Error::from_raw_os_error(code as i32).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states() {
        assert_eq!(error_state(ERROR_ACCESS_DENIED), State::AccessDenied);
        assert_eq!(error_state(ERROR_NOT_SUPPORTED), State::NotSupported);
        assert_eq!(error_state(87), State::Unavailable);
    }

    #[test]
    fn wide_round_trip() {
        let w = to_wide("Ærø");
        assert_eq!(w.last(), Some(&0));
        assert_eq!(from_wide(&w), "Ærø");
        assert_eq!(from_wide(&[0x41, 0x42]), "AB");
    }

    #[test]
    fn filetime() {
        let ft = FILETIME {
            dwLowDateTime: 1,
            dwHighDateTime: 2,
        };
        assert_eq!(filetime_100ns(&ft), (2 << 32) | 1);
    }
}
