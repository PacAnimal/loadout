//! Load average.

use loadout_core::raw::Load;
use loadout_core::value::Value;

use super::procfs::read_capped;

const LOADAVG: &str = "/proc/loadavg";

/// Finite and ≥ 0, else unavailable.
fn load_value(x: f64) -> Value<f64> {
    if x.is_finite() && x >= 0.0 {
        Value::ok(x)
    } else {
        Value::unavailable()
    }
}

/// Fields 1–3 must parse; field 4 `R/T` is optional.
pub fn parse_loadavg(text: &str) -> Result<Load, String> {
    let mut it = text.split_whitespace();
    let mut avg = [0f64; 3];
    for slot in &mut avg {
        *slot = it
            .next()
            .and_then(|f| f.parse().ok())
            .ok_or_else(|| format!("{LOADAVG}: malformed load averages"))?;
    }
    let (runnable, tasks) = it
        .next()
        .and_then(|f| f.split_once('/'))
        .map_or((None, None), |(r, t)| (r.parse().ok(), t.parse().ok()));
    let count = |v: Option<u64>| v.map_or_else(Value::unavailable, Value::ok);
    Ok(Load {
        load1: load_value(avg[0]),
        load5: load_value(avg[1]),
        load15: load_value(avg[2]),
        runnable: count(runnable),
        tasks: count(tasks),
        queue_length: Value::not_applicable(),
    })
}

pub fn read() -> Result<Load, String> {
    let text = read_capped(LOADAVG, 4096).map_err(|e| format!("{LOADAVG}: {e}"))?;
    parse_loadavg(&text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use loadout_core::value::State;

    #[test]
    fn full_line() {
        let l = parse_loadavg("0.52 0.58 0.59 3/1203 45678\n").unwrap();
        assert_eq!(l.load1, Value::ok(0.52));
        assert_eq!(l.load5, Value::ok(0.58));
        assert_eq!(l.load15, Value::ok(0.59));
        assert_eq!(l.runnable, Value::ok(3));
        assert_eq!(l.tasks, Value::ok(1203));
        assert_eq!(l.queue_length.state, State::NotApplicable);
    }

    #[test]
    fn partial_and_bad() {
        assert!(parse_loadavg("0.5 0.6\n").is_err());
        assert!(parse_loadavg("0.5 x 0.7 1/2\n").is_err());
        assert!(parse_loadavg("").is_err());
        let l = parse_loadavg("1 2 3\n").unwrap();
        assert_eq!(l.runnable.state, State::Unavailable);
        let bad = parse_loadavg("1 2 3 x/9\n").unwrap();
        assert_eq!(bad.runnable.state, State::Unavailable);
        assert_eq!(bad.tasks, Value::ok(9));
        assert_eq!(parse_loadavg("-1 nan 3 1/1").unwrap().load1.state, State::Unavailable);
    }
}
