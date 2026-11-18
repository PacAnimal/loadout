//! Process actions.

use loadout_core::processes::ProcKey;
use loadout_core::raw::{PriorityLevel, ProcessAction};
use loadout_core::value::State;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, HANDLE, NTSTATUS, STATUS_ACCESS_DENIED,
};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass, HIGH_PRIORITY_CLASS,
    IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE, REALTIME_PRIORITY_CLASS, SetPriorityClass, TerminateProcess,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

use super::processes::{handle_start_time, read_start_time, top_windows};
use super::win::{OwnedHandle, error_text, last_error, open_process, proc_address};
use crate::identity::identity;

const EXIT_CODE: u32 = 1;

pub fn priority_class(level: PriorityLevel) -> u32 {
    match level {
        PriorityLevel::Realtime => REALTIME_PRIORITY_CLASS,
        PriorityLevel::High => HIGH_PRIORITY_CLASS,
        PriorityLevel::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
        PriorityLevel::Normal => NORMAL_PRIORITY_CLASS,
        PriorityLevel::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
        PriorityLevel::Low => IDLE_PRIORITY_CLASS,
    }
}

/// Access rights per action.
pub fn access_for(action: ProcessAction) -> Option<u32> {
    let extra = match action {
        ProcessAction::Terminate | ProcessAction::Kill => PROCESS_TERMINATE,
        ProcessAction::Suspend | ProcessAction::Resume => PROCESS_SUSPEND_RESUME,
        ProcessAction::SetPriority(_) => PROCESS_SET_INFORMATION,
        ProcessAction::Signal(_) => return None,
    };
    Some(extra | PROCESS_QUERY_LIMITED_INFORMATION)
}

/// Action error state: refused → access denied, gone → unavailable, else the OS text.
pub fn action_error(code: u32) -> State {
    match code {
        ERROR_ACCESS_DENIED => State::AccessDenied,
        // OpenProcess on a PID that no longer exists
        ERROR_INVALID_PARAMETER => State::Unavailable,
        _ => State::Error(error_text(code)),
    }
}

/// NtSuspendProcess / NtResumeProcess status.
pub fn nt_error(status: NTSTATUS) -> Result<(), State> {
    match status {
        s if s >= 0 => Ok(()),
        STATUS_ACCESS_DENIED => Err(State::AccessDenied),
        s => Err(State::Error(format!("NTSTATUS 0x{:08X}", s as u32))),
    }
}

/// System Idle Process and System are never acted on.
pub fn is_system_pid(pid: u32) -> bool {
    pid == 0 || pid == 4
}

pub fn perform(key: ProcKey, action: ProcessAction) -> Result<(), State> {
    if is_system_pid(key.pid) {
        return Err(State::AccessDenied);
    }
    let access = access_for(action).ok_or(State::NotSupported)?;
    identity(key.start_time, read_start_time(key.pid))?;
    let h = open_process(key.pid, access).map_err(action_error)?;
    // re-validate through the handle that will be acted on
    identity(key.start_time, handle_start_time(&h))?;
    match action {
        ProcessAction::Terminate => end_task(key.pid, &h),
        ProcessAction::Kill => terminate(&h),
        ProcessAction::Suspend => nt_call(c"NtSuspendProcess", &h),
        ProcessAction::Resume => nt_call(c"NtResumeProcess", &h),
        ProcessAction::SetPriority(level) => set_priority(&h, priority_class(level)),
        ProcessAction::Signal(_) => Err(State::NotSupported),
    }
}

fn terminate(h: &OwnedHandle) -> Result<(), State> {
    // SAFETY: `h` is an open process handle with PROCESS_TERMINATE.
    if unsafe { TerminateProcess(h.raw(), EXIT_CODE) } == 0 {
        return Err(action_error(last_error()));
    }
    Ok(())
}

/// WM_CLOSE to each visible unowned top-level window; none → terminate.
fn end_task(pid: u32, h: &OwnedHandle) -> Result<(), State> {
    let windows: Vec<_> = top_windows().into_iter().filter(|w| w.pid == pid).collect();
    if windows.is_empty() {
        return terminate(h);
    }
    let mut posted = false;
    for w in windows {
        // SAFETY: posting a message to a window handle has no memory preconditions.
        posted |= unsafe { PostMessageW(w.hwnd, WM_CLOSE, 0, 0) } != 0;
    }
    if posted {
        Ok(())
    } else {
        Err(action_error(last_error()))
    }
}

/// ntdll `NtSuspendProcess` / `NtResumeProcess`; missing export → not supported.
fn nt_call(name: &std::ffi::CStr, h: &OwnedHandle) -> Result<(), State> {
    type NtProcess = unsafe extern "system" fn(HANDLE) -> NTSTATUS;
    let f = proc_address("ntdll.dll", name).ok_or(State::NotSupported)?;
    // SAFETY: both ntdll exports take one process handle and return an NTSTATUS.
    let f: NtProcess = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, NtProcess>(f) };
    // SAFETY: `h` is an open process handle with PROCESS_SUSPEND_RESUME.
    nt_error(unsafe { f(h.raw()) })
}

/// `SetPriorityClass`, then the class must read back the same.
fn set_priority(h: &OwnedHandle, class: u32) -> Result<(), State> {
    // SAFETY: `h` is an open process handle with PROCESS_SET_INFORMATION.
    if unsafe { SetPriorityClass(h.raw(), class) } == 0 {
        return Err(action_error(last_error()));
    }
    // SAFETY: `h` also has PROCESS_QUERY_LIMITED_INFORMATION.
    match unsafe { GetPriorityClass(h.raw()) } {
        0 => Err(action_error(last_error())),
        c if c == class => Ok(()),
        // realtime without the privilege lands on high
        _ => Err(State::AccessDenied),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_presets() {
        assert_eq!(priority_class(PriorityLevel::Realtime), 0x100);
        assert_eq!(priority_class(PriorityLevel::High), 0x80);
        assert_eq!(priority_class(PriorityLevel::AboveNormal), 0x8000);
        assert_eq!(priority_class(PriorityLevel::Normal), 0x20);
        assert_eq!(priority_class(PriorityLevel::BelowNormal), 0x4000);
        assert_eq!(priority_class(PriorityLevel::Low), 0x40);
    }

    #[test]
    fn access() {
        assert_eq!(access_for(ProcessAction::Kill), Some(0x1001));
        assert_eq!(access_for(ProcessAction::Terminate), Some(0x1001));
        assert_eq!(access_for(ProcessAction::Suspend), Some(0x1800));
        assert_eq!(access_for(ProcessAction::SetPriority(PriorityLevel::Low)), Some(0x1200));
        assert_eq!(access_for(ProcessAction::Signal(9)), None);
    }

    #[test]
    fn errors() {
        assert_eq!(action_error(ERROR_ACCESS_DENIED), State::AccessDenied);
        assert_eq!(action_error(ERROR_INVALID_PARAMETER), State::Unavailable);
        assert!(matches!(action_error(31), State::Error(_)));
        assert_eq!(nt_error(0), Ok(()));
        assert_eq!(nt_error(STATUS_ACCESS_DENIED), Err(State::AccessDenied));
        assert!(matches!(nt_error(0xC000_0001_u32 as i32), Err(State::Error(_))));
    }

    #[test]
    fn refuses_system_pids() {
        let k = |pid| ProcKey { pid, start_time: 1 };
        assert_eq!(perform(k(0), ProcessAction::Kill), Err(State::AccessDenied));
        assert_eq!(perform(k(4), ProcessAction::Terminate), Err(State::AccessDenied));
        assert_eq!(perform(k(9), ProcessAction::Signal(15)), Err(State::NotSupported));
    }
}
