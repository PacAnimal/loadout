//! Process actions.

use insider_core::processes::ProcKey;
use insider_core::raw::{PriorityLevel, ProcessAction};
use insider_core::value::State;

use super::processes::read_start_time;
use super::sys::errno;

/// Signal range accepted for `Signal(n)`.
const SIGNAL_RANGE: std::ops::RangeInclusive<i32> = 1..=31;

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

/// The signal an action sends; `None` for priority changes or an out-of-range signal.
pub fn signal_for(action: ProcessAction) -> Option<i32> {
    match action {
        ProcessAction::Terminate => Some(libc::SIGTERM),
        ProcessAction::Kill => Some(libc::SIGKILL),
        ProcessAction::Suspend => Some(libc::SIGSTOP),
        ProcessAction::Resume => Some(libc::SIGCONT),
        ProcessAction::Signal(n) => SIGNAL_RANGE.contains(&n).then_some(n),
        ProcessAction::SetPriority(_) => None,
    }
}

/// errno of a failed `kill` / `setpriority`.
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

pub fn perform(key: ProcKey, action: ProcessAction) -> Result<(), State> {
    if key.pid <= 1 {
        return Err(State::AccessDenied);
    }
    let pid = libc::pid_t::try_from(key.pid).map_err(|_| State::Unavailable)?;
    if let ProcessAction::Signal(_) = action
        && signal_for(action).is_none()
    {
        return Err(State::NotSupported);
    }
    identity(key.start_time, read_start_time(pid))?;
    let rc = match action {
        ProcessAction::SetPriority(level) => {
            // SAFETY: setpriority has no memory preconditions.
            unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, nice_for(level)) }
        }
        _ => {
            let sig = signal_for(action).ok_or(State::NotSupported)?;
            // SAFETY: kill has no memory preconditions; pid > 1 is checked above.
            unsafe { libc::kill(pid, sig) }
        }
    };
    if rc == 0 { Ok(()) } else { Err(action_error(errno())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errno_mapping() {
        assert_eq!(action_error(libc::EPERM), State::AccessDenied);
        assert_eq!(action_error(libc::EACCES), State::AccessDenied);
        assert_eq!(action_error(libc::ESRCH), State::Unavailable);
        assert!(matches!(action_error(libc::EINVAL), State::Error(t) if !t.is_empty()));
    }

    #[test]
    fn signals() {
        assert_eq!(signal_for(ProcessAction::Terminate), Some(libc::SIGTERM));
        assert_eq!(signal_for(ProcessAction::Kill), Some(libc::SIGKILL));
        assert_eq!(signal_for(ProcessAction::Suspend), Some(libc::SIGSTOP));
        assert_eq!(signal_for(ProcessAction::Resume), Some(libc::SIGCONT));
        assert_eq!(signal_for(ProcessAction::Signal(1)), Some(1));
        assert_eq!(signal_for(ProcessAction::Signal(0)), None);
        assert_eq!(signal_for(ProcessAction::Signal(32)), None);
        assert_eq!(signal_for(ProcessAction::SetPriority(PriorityLevel::Low)), None);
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
    fn refuses_system_pids() {
        let k = |pid| ProcKey { pid, start_time: 1 };
        assert_eq!(perform(k(0), ProcessAction::Kill), Err(State::AccessDenied));
        assert_eq!(perform(k(1), ProcessAction::Terminate), Err(State::AccessDenied));
        assert_eq!(perform(k(2), ProcessAction::Signal(99)), Err(State::NotSupported));
    }
}
