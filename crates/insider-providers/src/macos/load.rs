//! Load averages.

use insider_core::raw::Load;
use insider_core::value::Value;

/// Finite and ≥ 0, else unavailable.
pub fn load_value(x: f64) -> Value<f64> {
    if x.is_finite() && x >= 0.0 {
        Value::ok(x)
    } else {
        Value::unavailable()
    }
}

pub fn read() -> Load {
    let mut avg = [0f64; 3];
    // SAFETY: `avg` has room for the 3 values requested.
    let n = unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) };
    let at = |i: usize| {
        if n > i as i32 {
            load_value(avg[i])
        } else {
            Value::unavailable()
        }
    };
    Load {
        load1: at(0),
        // getloadavg also gives the 5 and 15 minute averages
        load5: at(1),
        load15: at(2),
        ..Load::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use insider_core::value::State;

    #[test]
    fn validity() {
        assert_eq!(load_value(1.5), Value::ok(1.5));
        assert_eq!(load_value(-1.0).state, State::Unavailable);
        assert_eq!(load_value(f64::NAN).state, State::Unavailable);
        assert_eq!(load_value(f64::INFINITY).state, State::Unavailable);
    }
}
