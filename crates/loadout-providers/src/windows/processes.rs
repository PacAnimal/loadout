//! The process table.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use loadout_core::raw::{AppGroup, ProcCategory, ProcStatus, ProcessRecord};
use loadout_core::value::{State, Value};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, ERROR_NONE_MAPPED, FILETIME, HWND, LPARAM,
    NTSTATUS, STATUS_BUFFER_TOO_SMALL, STATUS_INFO_LENGTH_MISMATCH,
};
use windows_sys::Win32::Security::{GetLengthSid, GetTokenInformation, LookupAccountSidW, TOKEN_QUERY, TokenUser};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_CURRENT_SERVER_HANDLE, WTS_INFO_CLASS, WTSDomainName, WTSFreeMemory,
    WTSQuerySessionInformationW, WTSUserName,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ENUM_SERVICE_STATUS_PROCESSW, EnumServicesStatusExW, OpenSCManagerW, SC_ENUM_PROCESS_INFO,
    SC_MANAGER_ENUMERATE_SERVICE, SERVICE_ACTIVE, SERVICE_WIN32,
};
use windows_sys::Win32::System::SystemInformation::{
    GetNativeSystemInfo, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM, IMAGE_FILE_MACHINE_ARM64,
    IMAGE_FILE_MACHINE_ARMNT, IMAGE_FILE_MACHINE_I386, IMAGE_FILE_MACHINE_UNKNOWN, PROCESSOR_ARCHITECTURE_AMD64,
    PROCESSOR_ARCHITECTURE_ARM, PROCESSOR_ARCHITECTURE_ARM64, PROCESSOR_ARCHITECTURE_INTEL, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass, GetProcessId, GetProcessInformation,
    GetProcessIoCounters, GetProcessTimes, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, IO_COUNTERS, IsWow64Process,
    IsWow64Process2, NORMAL_PRIORITY_CLASS, OpenProcessToken, PROCESS_MACHINE_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ, ProcessMachineTypeInfo, QueryFullProcessImageNameW,
    REALTIME_PRIORITY_CLASS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, InternalGetWindowText, IsHungAppWindow, IsWindowVisible,
};
use windows_sys::core::BOOL;

use super::win::{OwnedHandle, error_state, filetime_100ns, from_wide, last_error, open_process, proc_address};

const SPI_CLASS: i32 = 5;
const SPI_START: usize = 1 << 20;
const SPI_MAX: usize = 64 << 20;
const SPI_SLACK: usize = 64 << 10;
const SPI_MIN_RECORD: usize = 256;
/// Record cap
const SPI_RECORD_CAP: usize = 131_072;
const WINDOW_CAP: usize = 65_535;
const USER_RETRY: Duration = Duration::from_secs(30);
const PATH_MAX: usize = 32_768;
/// 100 ns ticks between 1601-01-01 and 1970-01-01.
const UNIX_EPOCH_FT: u64 = 116_444_736_000_000_000;

/// The fields kept from one `SYSTEM_PROCESS_INFORMATION`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spi {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub threads: u32,
    pub create: i64,
    pub user: i64,
    pub kernel: i64,
    pub base_priority: i32,
    pub handles: u32,
    pub session: u32,
    pub page_faults: u32,
    pub peak_ws: u64,
    pub ws: u64,
    pub pagefile: u64,
    pub private: u64,
    pub read_ops: u64,
    pub write_ops: u64,
    pub other_ops: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
}

fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap_or_default())
}

fn rd_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap_or_default())
}

/// The `ImageName` UNICODE_STRING; its buffer must lie inside the page.
fn image_name(buf: &[u8], base: usize, rec: usize) -> String {
    let len = usize::from(rd_u16(buf, rec + 0x38));
    let ptr = rd_u64(buf, rec + 0x40) as usize;
    let Some(start) = ptr.checked_sub(base) else {
        return String::new();
    };
    if ptr == 0 || !len.is_multiple_of(2) || start.checked_add(len).is_none_or(|end| end > buf.len()) {
        return String::new();
    }
    let wide: Vec<u16> = buf[start..start + len]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&wide)
}

/// Walks a SystemProcessInformation page (x64 layout) mapped at address `base`; `None` discards the page.
pub fn parse_spi(buf: &[u8], base: usize) -> Option<Vec<Spi>> {
    let mut out = Vec::new();
    let mut off = 0usize;
    let mut count = 0usize;
    loop {
        if !off.is_multiple_of(8) || off.checked_add(SPI_MIN_RECORD).is_none_or(|end| end > buf.len()) {
            return None;
        }
        count += 1;
        if count > SPI_RECORD_CAP {
            return None;
        }
        let pid = u32::try_from(rd_u64(buf, off + 0x50));
        let ppid = u32::try_from(rd_u64(buf, off + 0x58));
        if let (Ok(pid), Ok(ppid)) = (pid, ppid) {
            out.push(Spi {
                pid,
                ppid,
                name: image_name(buf, base, off),
                threads: rd_u32(buf, off + 0x04),
                create: rd_u64(buf, off + 0x20) as i64,
                user: rd_u64(buf, off + 0x28) as i64,
                kernel: rd_u64(buf, off + 0x30) as i64,
                base_priority: rd_u32(buf, off + 0x48) as i32,
                handles: rd_u32(buf, off + 0x60),
                session: rd_u32(buf, off + 0x64),
                page_faults: rd_u32(buf, off + 0x80),
                peak_ws: rd_u64(buf, off + 0x88),
                ws: rd_u64(buf, off + 0x90),
                pagefile: rd_u64(buf, off + 0xB8),
                private: rd_u64(buf, off + 0xC8),
                read_ops: rd_u64(buf, off + 0xD0),
                write_ops: rd_u64(buf, off + 0xD8),
                other_ops: rd_u64(buf, off + 0xE0),
                read_bytes: rd_u64(buf, off + 0xE8),
                write_bytes: rd_u64(buf, off + 0xF0),
            });
        }
        let next = rd_u32(buf, off) as usize;
        if next == 0 {
            return Some(out);
        }
        off = off.checked_add(next)?;
    }
}

/// Next buffer size after a length mismatch, `None` above the cap.
pub fn grow(size: usize, returned: u32) -> Option<usize> {
    let next = size
        .saturating_mul(2)
        .max((returned as usize).saturating_add(SPI_SLACK));
    (next <= SPI_MAX).then_some(next)
}

pub fn display_name(pid: u32, image: &str) -> String {
    match pid {
        0 => "System Idle Process".into(),
        4 => "System".into(),
        _ if image.is_empty() => format!("Process {pid}"),
        _ => image.to_string(),
    }
}

/// A `svchost.exe` row named with the services it hosts, `svchost.exe - Dnscache, nsi`, so the rows tell apart;
/// any other row, or a svchost whose services are not known, keeps its name.
pub fn with_services(name: String, services: Option<&Vec<String>>) -> String {
    match services {
        Some(s) if !s.is_empty() && name.eq_ignore_ascii_case("svchost.exe") => format!("{name} - {}", s.join(", ")),
        _ => name,
    }
}

/// Bytes per `EnumServicesStatusExW` call; more services continue through its resume handle.
const SERVICES_BUF: usize = 64 << 10;

/// The running Win32 services by host process id, each list sorted by name. Empty when the service manager
/// cannot be read.
pub fn services_by_pid() -> HashMap<u32, Vec<String>> {
    let mut out: HashMap<u32, Vec<String>> = HashMap::new();
    // SAFETY: null machine and database names open the local machine's active database.
    let scm = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ENUMERATE_SERVICE) };
    if scm.is_null() {
        return out;
    }
    // u64s: the records need pointer alignment
    let mut buf = vec![0u64; SERVICES_BUF / 8];
    let mut resume = 0u32;
    loop {
        let (mut needed, mut count) = (0u32, 0u32);
        // SAFETY: `buf` has SERVICES_BUF writable bytes; the out pointers are valid; no group filter.
        let ok = unsafe {
            EnumServicesStatusExW(
                scm,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_ACTIVE,
                buf.as_mut_ptr().cast(),
                SERVICES_BUF as u32,
                &mut needed,
                &mut count,
                &mut resume,
                std::ptr::null(),
            )
        } != 0;
        if !ok && last_error() != ERROR_MORE_DATA {
            break;
        }
        // SAFETY: the call wrote `count` records at the start of `buf`; their strings point into `buf`.
        let recs =
            unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>(), count as usize) };
        for r in recs {
            let pid = r.ServiceStatusProcess.dwProcessId;
            if pid != 0 && !r.lpServiceName.is_null() {
                // SAFETY: a NUL-terminated string inside `buf`, written by the call.
                out.entry(pid).or_default().push(unsafe { pwstr(r.lpServiceName) });
            }
        }
        if ok || count == 0 {
            break;
        }
    }
    // SAFETY: `scm` was opened above and is closed once.
    unsafe { CloseServiceHandle(scm) };
    for names in out.values_mut() {
        names.sort_by_key(|n| n.to_lowercase());
    }
    out
}

/// A NUL-terminated UTF-16 string.
///
/// # Safety
/// `p` points to a readable NUL-terminated UTF-16 string.
unsafe fn pwstr(p: *const u16) -> String {
    let mut n = 0;
    // SAFETY: the caller guarantees a terminator.
    while unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    // SAFETY: `n` units before the terminator are readable.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

/// 100 ns → ns, negatives as 0, saturating.
pub fn ticks_to_ns(t: i64) -> u64 {
    u64::try_from(t).unwrap_or(0).saturating_mul(100)
}

/// A FILETIME count → ns since the Unix epoch; before 1970 → `None`.
pub fn filetime_unix_ns(ft: u64) -> Option<u64> {
    ft.checked_sub(UNIX_EPOCH_FT).map(|t| t.saturating_mul(100))
}

pub fn arch_label(machine: u16, native: u16) -> Option<&'static str> {
    match machine {
        IMAGE_FILE_MACHINE_I386 => Some("x86"),
        IMAGE_FILE_MACHINE_AMD64 if native == IMAGE_FILE_MACHINE_ARM64 => Some("x64 (emulated)"),
        IMAGE_FILE_MACHINE_AMD64 => Some("x64"),
        IMAGE_FILE_MACHINE_ARM | IMAGE_FILE_MACHINE_ARMNT => Some("ARM"),
        IMAGE_FILE_MACHINE_ARM64 => Some("ARM64"),
        _ => None,
    }
}

/// `GetNativeSystemInfo` processor architecture → machine code.
fn native_machine_of(arch: u16) -> u16 {
    match arch {
        PROCESSOR_ARCHITECTURE_INTEL => IMAGE_FILE_MACHINE_I386,
        PROCESSOR_ARCHITECTURE_AMD64 => IMAGE_FILE_MACHINE_AMD64,
        PROCESSOR_ARCHITECTURE_ARM => IMAGE_FILE_MACHINE_ARMNT,
        PROCESSOR_ARCHITECTURE_ARM64 => IMAGE_FILE_MACHINE_ARM64,
        _ => IMAGE_FILE_MACHINE_UNKNOWN,
    }
}

/// A priority class → its base priority level (the `Priority` column).
pub fn class_level(class: u32) -> Option<i32> {
    match class {
        IDLE_PRIORITY_CLASS => Some(4),
        BELOW_NORMAL_PRIORITY_CLASS => Some(6),
        NORMAL_PRIORITY_CLASS => Some(8),
        ABOVE_NORMAL_PRIORITY_CLASS => Some(10),
        HIGH_PRIORITY_CLASS => Some(13),
        REALTIME_PRIORITY_CLASS => Some(24),
        _ => None,
    }
}

/// Overlay failure state: refused → access denied, else unavailable.
pub fn overlay_state(code: u32) -> State {
    match error_state(code) {
        State::AccessDenied => State::AccessDenied,
        _ => State::Unavailable,
    }
}

/// `mem.compressed`: working set of the process named exactly `Memory Compression`, state copied; absent →
/// not supported.
pub fn compressed_of(rows: &[ProcessRecord]) -> Value<u64> {
    rows.iter()
        .find(|r| r.name.get_ref().is_some_and(|n| n == "Memory Compression"))
        .map_or_else(Value::not_supported, |r| r.mem_resident.clone())
}

pub fn is_windows_process(pid: u32, user: Option<&str>, path: Option<&str>) -> bool {
    const USERS: [&str; 3] = ["nt authority\\", "window manager\\", "font driver host\\"];
    const DIRS: [&str; 2] = ["\\windows\\system32\\", "\\windows\\syswow64\\"];
    let user = user.map(str::to_lowercase);
    let path = path.map(str::to_lowercase);
    pid == 0
        || user.is_some_and(|u| USERS.iter().any(|p| u.starts_with(p)))
        || path.is_some_and(|p| DIRS.iter().any(|d| p.contains(d)))
}

/// One row as seen by the grouping rules.
#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub start: u64,
}

/// For each node, the index of its topmost app ancestor (itself included), following only valid parent links.
pub fn app_roots(nodes: &[Node], apps: &HashSet<u32>) -> Vec<Option<usize>> {
    let by_pid: HashMap<u32, usize> = nodes.iter().enumerate().map(|(i, n)| (n.pid, i)).collect();
    let parent = |i: usize| {
        let n = nodes[i];
        let p = *by_pid.get(&n.ppid?)?;
        (p != i && nodes[p].start <= n.start).then_some(p)
    };
    (0..nodes.len())
        .map(|i| {
            let mut root = None;
            let mut cur = Some(i);
            for _ in 0..=nodes.len() {
                let Some(c) = cur else { break };
                if apps.contains(&nodes[c].pid) {
                    root = Some(c);
                }
                cur = parent(c);
            }
            root
        })
        .collect()
}

/// A visible, unowned top-level window.
#[derive(Clone, Copy, Debug)]
pub(super) struct TopWindow {
    pub hwnd: HWND,
    pub pid: u32,
    pub titled: bool,
    pub hung: bool,
}

struct WindowScan {
    seen: usize,
    out: Vec<TopWindow>,
}

unsafe extern "system" fn on_window(hwnd: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: `lp` is the `&mut WindowScan` passed by `top_windows`, alive for the whole EnumWindows call.
    let scan = unsafe { &mut *(lp as *mut WindowScan) };
    scan.seen += 1;
    if scan.seen > WINDOW_CAP {
        return 0;
    }
    // SAFETY: `hwnd` comes from EnumWindows; these calls only query it.
    let shown = unsafe { IsWindowVisible(hwnd) != 0 && GetWindow(hwnd, GW_OWNER).is_null() };
    if !shown {
        return 1;
    }
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out pointer.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    let mut title = [0u16; 2];
    // SAFETY: `title` holds 2 UTF-16 units.
    let titled = unsafe { InternalGetWindowText(hwnd, title.as_mut_ptr(), title.len() as i32) } > 0;
    // SAFETY: as above, a query on a window handle.
    let hung = unsafe { IsHungAppWindow(hwnd) } != 0;
    scan.out.push(TopWindow {
        hwnd,
        pid,
        titled,
        hung,
    });
    1
}

/// `EnumWindows` over visible unowned top-level windows, capped.
pub(super) fn top_windows() -> Vec<TopWindow> {
    let mut scan = WindowScan {
        seen: 0,
        out: Vec::new(),
    };
    // SAFETY: the callback only uses `lp` as `&mut WindowScan`, which outlives the call.
    unsafe { EnumWindows(Some(on_window), &mut scan as *mut WindowScan as LPARAM) };
    scan.out
}

/// (creation, exit, kernel, user) in 100 ns ticks.
fn process_times(h: &OwnedHandle) -> Result<(u64, u64, u64, u64), u32> {
    let mut t = [FILETIME::default(); 4];
    let [c, e, k, u] = &mut t;
    // SAFETY: `h` is an open process handle; the four out pointers are valid.
    if unsafe { GetProcessTimes(h.raw(), c, e, k, u) } == 0 {
        return Err(last_error());
    }
    Ok((
        filetime_100ns(c),
        filetime_100ns(e),
        filetime_100ns(k),
        filetime_100ns(u),
    ))
}

/// The identity start time of `pid`.
pub fn read_start_time(pid: u32) -> Result<u64, State> {
    let h = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION).map_err(overlay_state)?;
    handle_start_time(&h)
}

/// Creation time through an open handle; an exited process counts as gone.
pub(super) fn handle_start_time(h: &OwnedHandle) -> Result<u64, State> {
    let (create, exit, _, _) = process_times(h).map_err(overlay_state)?;
    if exit != 0 {
        return Err(State::Unavailable);
    }
    Ok(create)
}

/// `QueryFullProcessImageNameW(0)`.
/// `QueryFullProcessImageNameW` into the collector's reused buffer.
fn image_path(h: &OwnedHandle, buf: &mut [u16]) -> Value<String> {
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` UTF-16 units; `len` is a valid in/out pointer.
    if unsafe { QueryFullProcessImageNameW(h.raw(), PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) } == 0 {
        return Value::with_state(overlay_state(last_error()));
    }
    Value::ok(String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]))
}

fn arch(h: &OwnedHandle, native: u16) -> Value<String> {
    let label = |m: u16| arch_label(m, native).map_or_else(Value::unavailable, |s| Value::ok(s.to_string()));
    let mut process = IMAGE_FILE_MACHINE_UNKNOWN;
    let mut host = IMAGE_FILE_MACHINE_UNKNOWN;
    // SAFETY: `h` is an open process handle; both out pointers are valid.
    if unsafe { IsWow64Process2(h.raw(), &mut process, &mut host) } == 0 {
        let mut wow: BOOL = 0;
        // SAFETY: as above.
        if unsafe { IsWow64Process(h.raw(), &mut wow) } == 0 {
            return Value::with_state(overlay_state(last_error()));
        }
        return label(if wow != 0 { IMAGE_FILE_MACHINE_I386 } else { native });
    }
    if process != IMAGE_FILE_MACHINE_UNKNOWN {
        return label(process);
    }
    let mut info = PROCESS_MACHINE_INFORMATION::default();
    let size = size_of::<PROCESS_MACHINE_INFORMATION>() as u32;
    // SAFETY: `info` is a writable PROCESS_MACHINE_INFORMATION of `size` bytes.
    let ok = unsafe { GetProcessInformation(h.raw(), ProcessMachineTypeInfo, (&raw mut info).cast(), size) } != 0;
    label(if ok { info.ProcessMachine } else { host })
}

fn priority(h: &OwnedHandle) -> Value<i32> {
    // SAFETY: `h` is an open process handle.
    match unsafe { GetPriorityClass(h.raw()) } {
        0 => Value::with_state(overlay_state(last_error())),
        c => class_level(c).map_or_else(Value::unavailable, Value::ok),
    }
}

/// The token user's SID bytes.
fn token_sid(h: &OwnedHandle) -> Result<Vec<u8>, u32> {
    let mut raw = std::ptr::null_mut();
    // SAFETY: `h` is an open process handle; `raw` is a valid out pointer.
    if unsafe { OpenProcessToken(h.raw(), TOKEN_QUERY, &mut raw) } == 0 {
        return Err(last_error());
    }
    let token = OwnedHandle::new(raw).ok_or(ERROR_ACCESS_DENIED)?;
    let mut need = 0u32;
    // SAFETY: a size probe with a null buffer of length 0.
    unsafe { GetTokenInformation(token.raw(), TokenUser, std::ptr::null_mut(), 0, &mut need) };
    if need == 0 {
        return Err(last_error());
    }
    // u64 storage keeps TOKEN_USER aligned
    let mut buf = vec![0u64; (need as usize).div_ceil(8)];
    // SAFETY: `buf` has at least `need` writable bytes.
    if unsafe { GetTokenInformation(token.raw(), TokenUser, buf.as_mut_ptr().cast(), need, &mut need) } == 0 {
        return Err(last_error());
    }
    // SAFETY: the call filled `buf` with a TOKEN_USER; its SID points inside `buf`.
    let sid = unsafe {
        (*buf.as_ptr().cast::<windows_sys::Win32::Security::TOKEN_USER>())
            .User
            .Sid
    };
    // SAFETY: `sid` is a valid SID returned above.
    let len = unsafe { GetLengthSid(sid) } as usize;
    // SAFETY: the SID occupies `len` readable bytes inside `buf`.
    Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), len) }.to_vec())
}

/// `LookupAccountSidW` → "DOMAIN\user"; the error is the Win32 code.
fn lookup_sid(sid: &mut [u8]) -> Result<String, u32> {
    let (mut name, mut domain) = (vec![0u16; 256], vec![0u16; 256]);
    for _ in 0..2 {
        let (mut n, mut d) = (name.len() as u32, domain.len() as u32);
        let mut kind = 0;
        // SAFETY: `sid` holds a SID; both buffers have the stated lengths; all out pointers are valid.
        let ok = unsafe {
            LookupAccountSidW(
                std::ptr::null(),
                sid.as_mut_ptr().cast(),
                name.as_mut_ptr(),
                &mut n,
                domain.as_mut_ptr(),
                &mut d,
                &mut kind,
            )
        };
        if ok != 0 {
            return Ok(account(&from_wide(&domain), &from_wide(&name)));
        }
        let e = last_error();
        if e != ERROR_INSUFFICIENT_BUFFER {
            return Err(e);
        }
        name.resize(n.max(1) as usize, 0);
        domain.resize(d.max(1) as usize, 0);
    }
    Err(ERROR_INSUFFICIENT_BUFFER)
}

/// "DOMAIN\user", or the user alone without a domain.
pub fn account(domain: &str, user: &str) -> String {
    if domain.is_empty() {
        user.to_string()
    } else {
        format!("{domain}\\{user}")
    }
}

fn wts_string(session: u32, class: WTS_INFO_CLASS) -> Option<String> {
    let mut ptr = std::ptr::null_mut();
    let mut bytes = 0u32;
    // SAFETY: both out pointers are valid; the buffer is freed below.
    if unsafe { WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, session, class, &mut ptr, &mut bytes) } == 0
        || ptr.is_null()
    {
        return None;
    }
    // SAFETY: the call returned `bytes` readable bytes of UTF-16 at `ptr`.
    let s = from_wide(unsafe { std::slice::from_raw_parts(ptr, bytes as usize / 2) });
    // SAFETY: `ptr` came from WTSQuerySessionInformationW and is freed once.
    unsafe { WTSFreeMemory(ptr.cast()) };
    Some(s)
}

/// Fallback user: the session's user.
fn session_user(pid: u32) -> Option<String> {
    let mut session = 0u32;
    // SAFETY: `session` is a valid out pointer.
    if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0 {
        return None;
    }
    let user = wts_string(session, WTSUserName).filter(|u| !u.is_empty())?;
    Some(account(&wts_string(session, WTSDomainName).unwrap_or_default(), &user))
}

/// Account names per SID; transient lookup failures are retried after 30 s.
struct UserNames {
    cache: HashMap<Vec<u8>, (Value<String>, Option<Instant>)>,
}

impl UserNames {
    fn get(&mut self, mut sid: Vec<u8>) -> Value<String> {
        if let Some((v, retry)) = self.cache.get(&sid)
            && retry.is_none_or(|t| Instant::now() < t)
        {
            return v.clone();
        }
        let (v, retry) = match lookup_sid(&mut sid) {
            Ok(name) => (Value::ok(name), None),
            Err(ERROR_NONE_MAPPED) => (Value::unavailable(), None),
            Err(e) => (Value::with_state(overlay_state(e)), Some(Instant::now() + USER_RETRY)),
        };
        self.cache.insert(sid, (v.clone(), retry));
        v
    }
}

/// Overlay fields of one row.
struct Overlay {
    path: Value<String>,
    user: Value<String>,
    arch: Value<String>,
    priority: Value<i32>,
    /// creation time matched the enumerated one
    matched: bool,
}

impl Overlay {
    fn failed(state: State) -> Self {
        Overlay {
            path: Value::with_state(state.clone()),
            user: Value::with_state(state.clone()),
            arch: Value::with_state(state.clone()),
            priority: Value::with_state(state),
            matched: false,
        }
    }
}

pub struct ProcCollector {
    spi_size: usize,
    native: u16,
    users: UserNames,
    compressed: Value<u64>,
    path_buf: Vec<u16>,
}

impl ProcCollector {
    pub fn new() -> Self {
        let mut info = SYSTEM_INFO::default();
        // SAFETY: `info` is a valid out pointer.
        unsafe { GetNativeSystemInfo(&mut info) };
        // SAFETY: the processor-architecture view of the union is always written.
        let arch = unsafe { info.Anonymous.Anonymous.wProcessorArchitecture };
        ProcCollector {
            spi_size: SPI_START,
            native: native_machine_of(arch),
            users: UserNames { cache: HashMap::new() },
            compressed: Value::unavailable(),
            path_buf: vec![0u16; PATH_MAX],
        }
    }

    /// `mem.compressed` from the last `read()`; unavailable before the first or after a failed one.
    pub fn compressed(&self) -> Value<u64> {
        self.compressed.clone()
    }

    pub fn read(&mut self) -> Result<Vec<ProcessRecord>, String> {
        self.compressed = Value::unavailable();
        let (mut rows, matched): (Vec<ProcessRecord>, Vec<bool>) = match self.query_spi() {
            Some(list) => list.into_iter().map(|s| self.spi_row(s)).unzip(),
            None => self.read_toolhelp()?.into_iter().unzip(),
        };
        if rows.is_empty() {
            return Err("No readable processes were observed".into());
        }
        self.compressed = compressed_of(&rows);
        classify(&mut rows, &matched, &top_windows());
        let services = services_by_pid();
        for r in &mut rows {
            if let Some(name) = r.name.get_ref().cloned() {
                r.name = Value::ok(with_services(name, services.get(&r.pid)));
            }
        }
        Ok(rows)
    }

    /// `NtQuerySystemInformation(SystemProcessInformation)` via GetProcAddress; `None` → fallback.
    fn query_spi(&mut self) -> Option<Vec<Spi>> {
        type NtQuery = unsafe extern "system" fn(i32, *mut core::ffi::c_void, u32, *mut u32) -> NTSTATUS;
        if !cfg!(target_pointer_width = "64") {
            return None;
        }
        let f = proc_address("ntdll.dll", c"NtQuerySystemInformation")?;
        // SAFETY: the ntdll export has exactly this signature.
        let query: NtQuery = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, NtQuery>(f) };
        loop {
            let mut buf = vec![0u64; self.spi_size / 8];
            let len = u32::try_from(buf.len() * 8).ok()?;
            let mut returned = 0u32;
            // SAFETY: `buf` has `len` writable bytes; `returned` is a valid out pointer.
            let status = unsafe { query(SPI_CLASS, buf.as_mut_ptr().cast(), len, &mut returned) };
            match status {
                s if s >= 0 => {
                    // SAFETY: the u64 buffer is viewed as its bytes; length and alignment are preserved.
                    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len() * 8) };
                    return parse_spi(bytes, buf.as_ptr() as usize);
                }
                STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL => {
                    self.spi_size = grow(self.spi_size, returned)?.next_multiple_of(8);
                }
                _ => return None,
            }
        }
    }

    fn overlay(&mut self, pid: u32, create: u64) -> Overlay {
        let h = match open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION) {
            Ok(h) => h,
            Err(e) => return Overlay::failed(overlay_state(e)),
        };
        match process_times(&h) {
            Ok((c, _, _, _)) if c == create => {}
            Ok(_) => return Overlay::failed(State::Unavailable),
            Err(e) => return Overlay::failed(overlay_state(e)),
        }
        self.overlay_open(pid, &h)
    }

    fn overlay_open(&mut self, pid: u32, h: &OwnedHandle) -> Overlay {
        let user = match token_sid(h) {
            Ok(sid) => self.users.get(sid),
            Err(e) => session_user(pid).map_or_else(|| Value::with_state(overlay_state(e)), Value::ok),
        };
        Overlay {
            path: image_path(h, &mut self.path_buf),
            user,
            arch: arch(h, self.native),
            priority: priority(h),
            matched: true,
        }
    }

    fn spi_row(&mut self, s: Spi) -> (ProcessRecord, bool) {
        let create = u64::try_from(s.create).unwrap_or(0);
        let o = self.overlay(s.pid, create);
        let rec = ProcessRecord {
            pid: s.pid,
            ppid: Value::ok(s.ppid),
            start_time: create,
            started_at_unix_ns: filetime_unix_ns(create).map_or_else(Value::unavailable, Value::ok),
            name: Value::ok(display_name(s.pid, &s.name)),
            path: o.path,
            uid: Value::not_applicable(),
            user: o.user,
            status: ProcStatus::Running,
            user_time_ns: Value::ok(ticks_to_ns(s.user)),
            kernel_time_ns: Value::ok(ticks_to_ns(s.kernel)),
            mem: Value::ok(s.ws),
            mem_resident: Value::ok(s.ws),
            mem_peak: Value::ok(s.peak_ws),
            mem_private: Value::ok(s.private),
            mem_commit: Value::ok(s.pagefile),
            io_read_bytes: Value::ok(s.read_bytes),
            io_write_bytes: Value::ok(s.write_bytes),
            io_read_ops: Value::ok(s.read_ops),
            io_write_ops: Value::ok(s.write_ops),
            io_other_ops: Value::ok(s.other_ops),
            threads: Value::ok(i64::from(s.threads)),
            handles: Value::ok(u64::from(s.handles)),
            page_faults: Value::ok(u64::from(s.page_faults)),
            priority: o.priority,
            base_priority: Value::ok(s.base_priority),
            nice: Value::not_applicable(),
            arch: o.arch,
            session: Value::ok(s.session),
            cgroup: Value::not_applicable(),
            kernel_thread: Value::not_applicable(),
            ..Default::default()
        };
        (rec, o.matched)
    }

    /// Toolhelp snapshot plus a full handle overlay; only openable processes are published.
    fn read_toolhelp(&mut self) -> Result<Vec<(ProcessRecord, bool)>, String> {
        // SAFETY: CreateToolhelp32Snapshot has no memory preconditions.
        let snap = OwnedHandle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })
            .ok_or_else(|| format!("process snapshot failed ({})", last_error()))?;
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut out = Vec::new();
        // SAFETY: `snap` is a process snapshot; `entry.dwSize` is set.
        let mut more = unsafe { Process32FirstW(snap.raw(), &mut entry) } != 0;
        while more && out.len() < SPI_RECORD_CAP {
            if let Some(r) = self.full_overlay(entry.th32ProcessID, &from_wide(&entry.szExeFile)) {
                out.push((r, true));
            }
            // SAFETY: as above.
            more = unsafe { Process32NextW(snap.raw(), &mut entry) } != 0;
        }
        Ok(out)
    }

    fn full_overlay(&mut self, pid: u32, exe: &str) -> Option<ProcessRecord> {
        let h = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ)
            .or_else(|_| open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION))
            .ok()?;
        // SAFETY: `h` is an open process handle.
        if unsafe { GetProcessId(h.raw()) } != pid {
            return None;
        }
        let (create, _, kernel, user) = process_times(&h).ok()?;
        let mut io = IO_COUNTERS::default();
        // SAFETY: `io` is a valid out pointer.
        let io = (unsafe { GetProcessIoCounters(h.raw(), &mut io) } != 0).then_some(io);
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: `pmc` is a PROCESS_MEMORY_COUNTERS_EX of `cb` bytes.
        let pmc = (unsafe { K32GetProcessMemoryInfo(h.raw(), (&raw mut pmc).cast(), pmc.cb) } != 0).then_some(pmc);
        let mut session = 0u32;
        // SAFETY: `session` is a valid out pointer.
        let session = (unsafe { ProcessIdToSessionId(pid, &mut session) } != 0).then_some(session);
        let o = self.overlay_open(pid, &h);
        let ioc = |f: fn(&IO_COUNTERS) -> u64| io.as_ref().map_or_else(Value::unavailable, |i| Value::ok(f(i)));
        let mem = |f: fn(&PROCESS_MEMORY_COUNTERS_EX) -> usize| {
            pmc.as_ref().map_or_else(Value::unavailable, |m| Value::ok(f(m) as u64))
        };
        Some(ProcessRecord {
            pid,
            ppid: Value::unavailable(),
            start_time: create,
            started_at_unix_ns: filetime_unix_ns(create).map_or_else(Value::unavailable, Value::ok),
            name: Value::ok(display_name(pid, exe)),
            path: o.path,
            uid: Value::not_applicable(),
            user: o.user,
            status: ProcStatus::Running,
            user_time_ns: Value::ok(user.saturating_mul(100)),
            kernel_time_ns: Value::ok(kernel.saturating_mul(100)),
            mem: mem(|m| m.WorkingSetSize),
            mem_resident: mem(|m| m.WorkingSetSize),
            mem_peak: mem(|m| m.PeakWorkingSetSize),
            mem_private: mem(|m| m.PrivateUsage),
            mem_commit: mem(|m| m.PagefileUsage),
            io_read_bytes: ioc(|i| i.ReadTransferCount),
            io_write_bytes: ioc(|i| i.WriteTransferCount),
            io_read_ops: ioc(|i| i.ReadOperationCount),
            io_write_ops: ioc(|i| i.WriteOperationCount),
            io_other_ops: ioc(|i| i.OtherOperationCount),
            threads: Value::unavailable(),
            handles: Value::unavailable(),
            page_faults: pmc
                .as_ref()
                .map_or_else(Value::unavailable, |m| Value::ok(u64::from(m.PageFaultCount))),
            priority: o.priority,
            base_priority: Value::unavailable(),
            nice: Value::not_applicable(),
            arch: o.arch,
            session: session.map_or_else(Value::unavailable, Value::ok),
            cgroup: Value::not_applicable(),
            kernel_thread: Value::not_applicable(),
            ..Default::default()
        })
    }
}

/// Category, app group and Not responding from the window scan; window PIDs count only for rows whose identity was
/// validated by creation time.
fn classify(rows: &mut [ProcessRecord], matched: &[bool], windows: &[TopWindow]) {
    let valid: HashSet<u32> = rows
        .iter()
        .zip(matched)
        .filter(|&(_, &m)| m)
        .map(|(r, _)| r.pid)
        .collect();
    let apps: HashSet<u32> = windows
        .iter()
        .filter(|w| w.titled && valid.contains(&w.pid))
        .map(|w| w.pid)
        .collect();
    let hung: HashSet<u32> = windows
        .iter()
        .filter(|w| w.hung && valid.contains(&w.pid))
        .map(|w| w.pid)
        .collect();
    let nodes: Vec<Node> = rows
        .iter()
        .map(|r| Node {
            pid: r.pid,
            ppid: r.ppid.get(),
            start: r.start_time,
        })
        .collect();
    let roots = app_roots(&nodes, &apps);
    let groups: Vec<Option<AppGroup>> = roots
        .iter()
        .map(|root| {
            root.map(|i| AppGroup {
                key: format!("{}:{}", rows[i].pid, rows[i].start_time),
                name: rows[i].name.get_ref().cloned().unwrap_or_default(),
            })
        })
        .collect();
    for (r, group) in rows.iter_mut().zip(groups) {
        let os = is_windows_process(
            r.pid,
            r.user.get_ref().map(String::as_str),
            r.path.get_ref().map(String::as_str),
        );
        r.category = match (&group, os) {
            (Some(_), _) => ProcCategory::Application,
            (None, true) => ProcCategory::Os,
            (None, false) => ProcCategory::Background,
        };
        r.app_group = group;
        if hung.contains(&r.pid) {
            r.status = ProcStatus::NotResponding;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: usize = 0x1000_0000;

    fn put(buf: &mut [u8], off: usize, bytes: &[u8]) {
        buf[off..off + bytes.len()].copy_from_slice(bytes);
    }

    /// One 0x100-byte record at `off` plus an optional UTF-16 name stored at `name_at`.
    fn record(buf: &mut [u8], off: usize, next: u32, pid: u64, name: Option<(&str, usize)>) {
        put(buf, off, &next.to_le_bytes());
        put(buf, off + 0x04, &7u32.to_le_bytes());
        put(buf, off + 0x20, &1_000i64.to_le_bytes());
        put(buf, off + 0x28, &(-5i64).to_le_bytes());
        put(buf, off + 0x30, &30i64.to_le_bytes());
        put(buf, off + 0x48, &8i32.to_le_bytes());
        put(buf, off + 0x50, &pid.to_le_bytes());
        put(buf, off + 0x58, &4u64.to_le_bytes());
        put(buf, off + 0x60, &99u32.to_le_bytes());
        put(buf, off + 0x64, &1u32.to_le_bytes());
        put(buf, off + 0x80, &12u32.to_le_bytes());
        put(buf, off + 0x88, &200u64.to_le_bytes());
        put(buf, off + 0x90, &100u64.to_le_bytes());
        put(buf, off + 0xB8, &300u64.to_le_bytes());
        put(buf, off + 0xC8, &400u64.to_le_bytes());
        put(buf, off + 0xE8, &50u64.to_le_bytes());
        put(buf, off + 0xF0, &60u64.to_le_bytes());
        if let Some((s, at)) = name {
            let w: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
            put(buf, at, &w);
            put(buf, off + 0x38, &(w.len() as u16).to_le_bytes());
            put(buf, off + 0x40, &((BASE + at) as u64).to_le_bytes());
        }
    }

    #[test]
    fn spi_walk() {
        let mut buf = vec![0u8; 0x300];
        record(&mut buf, 0, 0x100, 0, None);
        record(&mut buf, 0x100, 0, 1234, Some(("app.exe", 0x200)));
        let list = parse_spi(&buf, BASE).unwrap();
        assert_eq!(list.len(), 2);
        let p = &list[1];
        assert_eq!((p.pid, p.ppid, p.name.as_str()), (1234, 4, "app.exe"));
        assert_eq!((p.threads, p.handles, p.session, p.page_faults), (7, 99, 1, 12));
        assert_eq!((p.create, p.user, p.kernel, p.base_priority), (1_000, -5, 30, 8));
        assert_eq!((p.ws, p.peak_ws, p.pagefile, p.private), (100, 200, 300, 400));
        assert_eq!((p.read_bytes, p.write_bytes), (50, 60));
        assert_eq!(list[0].name, "");
    }

    #[test]
    fn spi_rejects() {
        let mut buf = vec![0u8; 0x300];
        // truncated: second record would start with < 256 bytes left
        record(&mut buf, 0, 0x208, 8, None);
        assert_eq!(parse_spi(&buf, BASE), None);
        // misaligned
        record(&mut buf, 0, 0x104, 8, None);
        assert_eq!(parse_spi(&buf, BASE), None);
        assert_eq!(parse_spi(&buf[..0xFF], BASE), None);
        // name outside the buffer is dropped, not fatal
        record(&mut buf, 0, 0, 8, Some(("x", 0x2F0)));
        put(&mut buf, 0x40, &((BASE + 0x2FF) as u64).to_le_bytes());
        assert_eq!(parse_spi(&buf, BASE).unwrap()[0].name, "");
        // PID beyond 32 bits skips the record
        record(&mut buf, 0, 0, 1 << 33, None);
        assert_eq!(parse_spi(&buf, BASE), Some(vec![]));
    }

    #[test]
    fn growth() {
        assert_eq!(grow(SPI_START, 100), Some(2 * SPI_START));
        assert_eq!(grow(SPI_START, 3 << 20), Some((3 << 20) + SPI_SLACK));
        assert_eq!(grow(SPI_MAX / 2, 0), Some(SPI_MAX));
        assert_eq!(grow(SPI_MAX, 0), None);
    }

    #[test]
    fn names() {
        assert_eq!(display_name(0, ""), "System Idle Process");
        assert_eq!(display_name(4, "x"), "System");
        assert_eq!(display_name(9, ""), "Process 9");
        assert_eq!(display_name(9, "a.exe"), "a.exe");
    }

    #[test]
    fn svchost_rows_name_their_services() {
        let two = vec!["Dnscache".to_string(), "nsi".to_string()];
        assert_eq!(
            with_services("svchost.exe".into(), Some(&two)),
            "svchost.exe - Dnscache, nsi"
        );
        assert_eq!(
            with_services("SvcHost.exe".into(), Some(&two)),
            "SvcHost.exe - Dnscache, nsi"
        );
        assert_eq!(with_services("svchost.exe".into(), Some(&vec![])), "svchost.exe");
        assert_eq!(with_services("svchost.exe".into(), None), "svchost.exe");
        assert_eq!(with_services("lsass.exe".into(), Some(&two)), "lsass.exe");
        assert_eq!(account("NT AUTHORITY", "SYSTEM"), "NT AUTHORITY\\SYSTEM");
        assert_eq!(account("", "bob"), "bob");
    }

    #[test]
    fn times() {
        assert_eq!(ticks_to_ns(25), 2_500);
        assert_eq!(ticks_to_ns(-1), 0);
        assert_eq!(ticks_to_ns(i64::MAX), u64::MAX);
        assert_eq!(filetime_unix_ns(UNIX_EPOCH_FT), Some(0));
        assert_eq!(filetime_unix_ns(UNIX_EPOCH_FT + 10), Some(1_000));
        assert_eq!(filetime_unix_ns(0), None);
    }

    #[test]
    fn arches() {
        let amd = IMAGE_FILE_MACHINE_AMD64;
        assert_eq!(arch_label(0x014C, amd), Some("x86"));
        assert_eq!(arch_label(0x8664, amd), Some("x64"));
        assert_eq!(arch_label(0x8664, 0xAA64), Some("x64 (emulated)"));
        assert_eq!(arch_label(0x01C0, amd), Some("ARM"));
        assert_eq!(arch_label(0x01C4, amd), Some("ARM"));
        assert_eq!(arch_label(0xAA64, 0xAA64), Some("ARM64"));
        assert_eq!(arch_label(0, amd), None);
        assert_eq!(native_machine_of(PROCESSOR_ARCHITECTURE_ARM64), 0xAA64);
    }

    #[test]
    fn priorities() {
        assert_eq!(class_level(0x40), Some(4));
        assert_eq!(class_level(0x4000), Some(6));
        assert_eq!(class_level(0x20), Some(8));
        assert_eq!(class_level(0x8000), Some(10));
        assert_eq!(class_level(0x80), Some(13));
        assert_eq!(class_level(0x100), Some(24));
        assert_eq!(class_level(1), None);
        assert_eq!(overlay_state(ERROR_ACCESS_DENIED), State::AccessDenied);
        assert_eq!(overlay_state(87), State::Unavailable);
        assert_eq!(
            overlay_state(windows_sys::Win32::Foundation::ERROR_NOT_SUPPORTED),
            State::Unavailable
        );
    }

    #[test]
    fn compressed_row() {
        let row = |name: &str, ws: Value<u64>| ProcessRecord {
            name: Value::ok(name.to_string()),
            mem_resident: ws,
            ..Default::default()
        };
        assert_eq!(compressed_of(&[]).state, State::NotSupported);
        let rows = [
            row("Memory Compression x", Value::ok(1)),
            row("Memory Compression", Value::ok(42)),
        ];
        assert_eq!(compressed_of(&rows), Value::ok(42));
        let denied = [row("Memory Compression", Value::access_denied())];
        assert_eq!(compressed_of(&denied).state, State::AccessDenied);
    }

    #[test]
    fn windows_processes() {
        assert!(is_windows_process(0, None, None));
        assert!(is_windows_process(9, Some("NT AUTHORITY\\SYSTEM"), None));
        assert!(is_windows_process(9, Some("Window Manager\\DWM-1"), None));
        assert!(is_windows_process(9, Some("Font Driver Host\\UMFD-0"), None));
        assert!(is_windows_process(9, None, Some("C:\\Windows\\System32\\svchost.exe")));
        assert!(is_windows_process(9, None, Some("C:\\WINDOWS\\SysWOW64\\a.exe")));
        assert!(!is_windows_process(
            9,
            Some("PC\\bob"),
            Some("C:\\Program Files\\a.exe")
        ));
        assert!(!is_windows_process(9, None, None));
    }

    #[test]
    fn app_tree() {
        let n = |pid, ppid, start| Node {
            pid,
            ppid: Some(ppid),
            start,
        };
        // 10 app → 11 → 12 (app) ; 13 parent started later (detached) ; 14 cycle with 15
        let nodes = [
            n(10, 1, 5),
            n(11, 10, 6),
            n(12, 11, 7),
            n(13, 12, 1),
            n(14, 15, 9),
            n(15, 14, 9),
            n(16, 16, 3),
        ];
        let apps = HashSet::from([10, 12]);
        let roots = app_roots(&nodes, &apps);
        assert_eq!(roots, vec![Some(0), Some(0), Some(0), None, None, None, None]);
    }
}
