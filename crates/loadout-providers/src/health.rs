//! Per-collector health and stale republish.

use std::time::{Duration, Instant};

use loadout_core::raw::HealthRecord;
use loadout_core::value::{State, Value};

/// One collector's health plus its last good result.
pub struct Health<T> {
    name: &'static str,
    state: State,
    cause: Option<String>,
    failures: u32,
    last_ok: Option<(Instant, T)>,
    /// How long the last good result may be republished as `stale`; zero disables it.
    stale_window: Duration,
}

impl<T: Clone + Default> Health<T> {
    pub fn new(name: &'static str, stale_window: Duration) -> Self {
        Health {
            name,
            state: State::NotSupported,
            cause: None,
            failures: 0,
            last_ok: None,
            stale_window,
        }
    }

    /// Records a result and returns the value to publish; a failure is `unavailable` (text kept in the
    /// health record) unless the last good result is still inside the stale window.
    pub fn record(&mut self, result: Result<T, String>) -> Value<T> {
        match result {
            Ok(v) => {
                self.state = State::Ok;
                self.cause = None;
                self.failures = 0;
                if !self.stale_window.is_zero() {
                    self.last_ok = Some((Instant::now(), v.clone()));
                }
                Value::ok(v)
            }
            Err(e) => {
                self.failures = self.failures.saturating_add(1);
                self.cause = Some(e);
                self.state = State::Unavailable;
                match &self.last_ok {
                    Some((at, v)) if at.elapsed() <= self.stale_window => {
                        self.state = State::Stale;
                        Value::stale(v.clone())
                    }
                    _ => {
                        self.last_ok = None;
                        Value::unavailable()
                    }
                }
            }
        }
    }

    pub fn report(&self) -> HealthRecord {
        HealthRecord {
            provider: self.name.to_string(),
            state: self.state.clone(),
            cause: self.cause.clone(),
            native_error: self.cause.clone(),
            consecutive_failures: self.failures,
            data_age_ns: match (&self.state, &self.last_ok) {
                (State::Stale, Some((at, _))) => Some(u64::try_from(at.elapsed().as_nanos()).unwrap_or(u64::MAX)),
                _ => None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_failures_and_republishes() {
        let mut h: Health<u32> = Health::new("x", Duration::from_secs(5));
        assert_eq!(h.record(Ok(3)), Value::ok(3));
        assert_eq!(h.record(Err("boom".into())), Value::stale(3));
        assert_eq!(h.record(Err("boom".into())).state, State::Stale);
        let r = h.report();
        assert_eq!(r.consecutive_failures, 2);
        assert_eq!(r.state, State::Stale);
        assert!(r.data_age_ns.is_some());
        h.record(Ok(4));
        assert_eq!(h.report().consecutive_failures, 0);
    }

    #[test]
    fn no_window_means_unavailable() {
        let mut h: Health<u32> = Health::new("x", Duration::ZERO);
        h.record(Ok(1));
        assert_eq!(h.record(Err("e".into())).state, State::Unavailable);
        assert_eq!(h.report().cause.as_deref(), Some("e"));
    }
}
