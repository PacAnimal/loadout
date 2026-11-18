//! Load: Windows has no load averages, only the processor queue length.

use std::sync::{Mutex, OnceLock};

use loadout_core::raw::Load;
use loadout_core::value::Value;

use super::win::PdhCounter;

const QUEUE_PATH: &str = r"\System\Processor Queue Length";

/// Finite and ≥ 0, else `unavailable`.
pub fn queue_value(v: Option<f64>) -> Value<f64> {
    v.filter(|x| x.is_finite() && *x >= 0.0)
        .map_or_else(Value::unavailable, Value::ok)
}

/// Opened once; a failed open is not retried.
fn queue_counter() -> &'static Mutex<Option<PdhCounter>> {
    static Q: OnceLock<Mutex<Option<PdhCounter>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(PdhCounter::open(QUEUE_PATH).ok()))
}

fn queue_length() -> Value<f64> {
    let guard = queue_counter().lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(c) => queue_value(c.collect().ok().and_then(|()| c.double())),
        None => Value::unavailable(),
    }
}

pub fn read() -> Result<Load, String> {
    Ok(Load {
        load1: Value::not_applicable(),
        load5: Value::not_applicable(),
        load15: Value::not_applicable(),
        runnable: Value::not_applicable(),
        tasks: Value::not_applicable(),
        queue_length: queue_length(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use loadout_core::value::State;

    #[test]
    fn queue() {
        assert_eq!(queue_value(Some(3.0)), Value::ok(3.0));
        assert_eq!(queue_value(Some(0.0)), Value::ok(0.0));
        assert_eq!(queue_value(Some(-1.0)).state, State::Unavailable);
        assert_eq!(queue_value(Some(f64::NAN)).state, State::Unavailable);
        assert_eq!(queue_value(None).state, State::Unavailable);
    }
}
