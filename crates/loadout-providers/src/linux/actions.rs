//! Process actions.

use loadout_core::processes::ProcKey;
use loadout_core::raw::ProcessAction;
use loadout_core::value::State;

use super::processes::read_start_time;
use crate::identity::identity;
use crate::unix::{action_error, errno, nice_for, signal_for};

/// Signal range accepted for `Signal(n)`.
const SIGNAL_RANGE: std::ops::RangeInclusive<i32> = 1..=64;

pub fn perform(key: ProcKey, action: ProcessAction) -> Result<(), State> {
    if key.pid <= 1 {
        return Err(State::AccessDenied);
    }
    let pid = libc::pid_t::try_from(key.pid).map_err(|_| State::Unavailable)?;
    if let ProcessAction::Signal(_) = action
        && signal_for(action, SIGNAL_RANGE).is_none()
    {
        return Err(State::NotSupported);
    }
    identity(key.start_time, read_start_time(key.pid))?;
    match action {
        ProcessAction::SetPriority(level) => {
            // SAFETY: setpriority has no memory preconditions.
            let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, key.pid as libc::id_t, nice_for(level)) };
            if rc == 0 { Ok(()) } else { Err(action_error(errno())) }
        }
        _ => {
            let sig = signal_for(action, SIGNAL_RANGE).ok_or(State::NotSupported)?;
            send_signal(key, pid, sig)
        }
    }
}

/// pidfd_open → re-validate → pidfd_send_signal; `kill` when pidfds are missing.
fn send_signal(key: ProcKey, pid: libc::pid_t, sig: i32) -> Result<(), State> {
    // SAFETY: pidfd_open takes a pid and flags; no memory is passed.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        let e = errno();
        if e != libc::ENOSYS {
            return Err(action_error(e));
        }
        // SAFETY: kill has no memory preconditions; pid > 1 is checked by the caller.
        let rc = unsafe { libc::kill(pid, sig) };
        return if rc == 0 { Ok(()) } else { Err(action_error(errno())) };
    }
    let fd = fd as libc::c_int;
    let result = identity(key.start_time, read_start_time(key.pid)).and_then(|()| {
        // SAFETY: `fd` is the pidfd opened above; a null siginfo is allowed.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd,
                sig,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if rc == 0 { Ok(()) } else { Err(action_error(errno())) }
    });
    // SAFETY: closes the pidfd opened above exactly once.
    unsafe { libc::close(fd) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_system_pids() {
        let k = |pid| ProcKey { pid, start_time: 1 };
        assert_eq!(perform(k(0), ProcessAction::Kill), Err(State::AccessDenied));
        assert_eq!(perform(k(1), ProcessAction::Terminate), Err(State::AccessDenied));
        assert_eq!(perform(k(2), ProcessAction::Signal(65)), Err(State::NotSupported));
        assert_eq!(perform(k(2), ProcessAction::Signal(0)), Err(State::NotSupported));
    }
}
