//! Process identity re-check before an action.

use loadout_core::value::State;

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
    fn identity_rules() {
        assert_eq!(identity(5, Ok(5)), Ok(()));
        assert_eq!(identity(5, Ok(6)), Err(State::Unavailable));
        assert_eq!(identity(0, Ok(6)), Err(State::Unavailable));
        assert_eq!(identity(5, Err(State::Unavailable)), Err(State::Unavailable));
        assert_eq!(identity(0, Err(State::Unavailable)), Err(State::Unavailable));
        assert_eq!(identity(5, Err(State::AccessDenied)), Err(State::AccessDenied));
        assert_eq!(identity(0, Err(State::AccessDenied)), Ok(()));
    }
}
