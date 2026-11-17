//! Process actions.

use insider_core::processes::ProcKey;
use insider_core::raw::ProcessAction;
use insider_core::value::State;

use super::processes::read_start_time;
use crate::identity::identity;
use crate::unix::{action_error, errno, nice_for, signal_for};

/// Signal range accepted for `Signal(n)`.
const SIGNAL_RANGE: std::ops::RangeInclusive<i32> = 1..=31;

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
    identity(key.start_time, read_start_time(pid))?;
    let rc = match action {
        ProcessAction::SetPriority(level) => {
            // SAFETY: setpriority has no memory preconditions.
            unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, nice_for(level)) }
        }
        _ => {
            let sig = signal_for(action, SIGNAL_RANGE).ok_or(State::NotSupported)?;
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
    fn refuses_system_pids() {
        let k = |pid| ProcKey { pid, start_time: 1 };
        assert_eq!(perform(k(0), ProcessAction::Kill), Err(State::AccessDenied));
        assert_eq!(perform(k(1), ProcessAction::Terminate), Err(State::AccessDenied));
        assert_eq!(perform(k(2), ProcessAction::Signal(99)), Err(State::NotSupported));
    }
}
