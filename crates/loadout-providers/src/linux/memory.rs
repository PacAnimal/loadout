//! Memory.

use loadout_core::arith::{sat_add, sat_mul};
use loadout_core::raw::Memory;
use loadout_core::value::Value;

use super::procfs::{attr, io_state, kib, kv_space_u64, kv_u64, read_capped};

const MEMINFO: &str = "/proc/meminfo";
const PSI_MEMORY: &str = "/proc/pressure/memory";
const VMSTAT: &str = "/proc/vmstat";
const ZSWAP_ENABLED: &str = "/sys/module/zswap/parameters/enabled";
const SYS_BLOCK: &str = "/sys/block";

/// Sum of several kB keys in bytes; any missing → `unavailable`.
fn kib_sum(text: &str, keys: &[&str]) -> Value<u64> {
    keys.iter()
        .try_fold(0u64, |acc, k| kv_u64(text, k).map(|v| sat_add(acc, v)))
        .map_or_else(Value::unavailable, |v| Value::ok(sat_mul(v, 1024)))
}

/// Fields from `/proc/meminfo`; compressed, PSI and paging are filled by the caller.
pub fn parse_meminfo(text: &str) -> Result<Memory, String> {
    let total = kv_u64(text, "MemTotal").ok_or("MemTotal missing from /proc/meminfo")?;
    // kernels before 3.14 have no MemAvailable
    let available = kv_u64(text, "MemAvailable").ok_or("MemAvailable missing from /proc/meminfo")?;
    let (total, available) = (sat_mul(total, 1024), sat_mul(available, 1024));
    if available > total {
        return Err(format!("MemAvailable {available} > MemTotal {total}"));
    }
    let slab = match kv_u64(text, "Slab") {
        Some(v) => Value::ok(sat_mul(v, 1024)),
        None => kib_sum(text, &["SUnreclaim", "SReclaimable"]),
    };
    let swap_total = kv_u64(text, "SwapTotal");
    let swap_used = swap_total
        .zip(kv_u64(text, "SwapFree"))
        .map_or_else(Value::unavailable, |(t, f)| {
            Value::ok(sat_mul(t.saturating_sub(f), 1024))
        });
    Ok(Memory {
        total: Value::ok(total),
        available: Value::ok(available),
        app: kib_sum(text, &["AnonPages", "Shmem"]),
        cached: kib_sum(text, &["Buffers", "SReclaimable", "Cached"]),
        compressed: Value::not_applicable(),
        wired: Value::not_applicable(),
        buffers: kib(text, "Buffers"),
        shared: kib(text, "Shmem"),
        slab,
        committed: kib(text, "Committed_AS"),
        commit_limit: kib(text, "CommitLimit"),
        swap_used,
        swap_total: swap_total.map_or_else(Value::unavailable, |t| Value::ok(sat_mul(t, 1024))),
        pagefile_used: Value::not_applicable(),
        pagefile_total: Value::not_applicable(),
        kernel_level: Value::not_applicable(),
        ..Memory::default()
    })
}

/// `Y` / `1` in the zswap `enabled` parameter.
pub fn zswap_on(param: Option<&str>) -> bool {
    matches!(param.map(str::trim), Some("Y" | "1"))
}

/// zram `mm_stat` 3rd field (mem_used_total, bytes).
pub fn zram_used(mm_stat: &str) -> Option<u64> {
    mm_stat.split_whitespace().nth(2)?.parse().ok()
}

/// zswap (`Zswap:` kB, counted when enabled or ≠ 0) + zram bytes; neither → `not_applicable`.
pub fn compressed(meminfo: &str, zswap_enabled: bool, zram: Option<u64>) -> Value<u64> {
    let zswap = kv_u64(meminfo, "Zswap")
        .filter(|&v| zswap_enabled || v != 0)
        .map(|v| sat_mul(v, 1024));
    match (zswap, zram) {
        (None, None) => Value::not_applicable(),
        (a, b) => Value::ok(sat_add(a.unwrap_or(0), b.unwrap_or(0))),
    }
}

/// `avg10=` of the `some` line, %.
pub fn parse_psi(text: &str) -> Value<f64> {
    text.lines()
        .find_map(|l| l.strip_prefix("some "))
        .and_then(|rest| rest.split_whitespace().find_map(|t| t.strip_prefix("avg10=")))
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map_or_else(Value::unavailable, Value::ok)
}

/// `pswpin` / `pswpout`; a missing key → that field `unavailable`.
pub fn parse_vmstat(text: &str) -> (Value<u64>, Value<u64>) {
    let v = |k| kv_space_u64(text, k).map_or_else(Value::unavailable, Value::ok);
    (v("pswpin"), v("pswpout"))
}

fn read_zram() -> Option<u64> {
    let rd = std::fs::read_dir(SYS_BLOCK).ok()?;
    rd.filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("zram"))
        .filter_map(|e| attr(e.path().join("mm_stat")).as_deref().and_then(zram_used))
        .fold(None, |acc, v| Some(sat_add(acc.unwrap_or(0), v)))
}

pub fn read() -> Result<Memory, String> {
    let text = read_capped(MEMINFO, 1 << 20).map_err(|e| format!("{MEMINFO}: {e}"))?;
    let mut m = parse_meminfo(&text)?;
    m.compressed = compressed(&text, zswap_on(attr(ZSWAP_ENABLED).as_deref()), read_zram());
    m.stall_pct = match read_capped(PSI_MEMORY, 4096) {
        Ok(t) => parse_psi(&t),
        Err(e) => Value::with_state(io_state(&e)),
    };
    (m.page_ins, m.page_outs) = match read_capped(VMSTAT, 1 << 20) {
        Ok(t) => parse_vmstat(&t),
        Err(e) => (Value::with_state(io_state(&e)), Value::with_state(io_state(&e))),
    };
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use loadout_core::value::State;

    const MEMINFO_SAMPLE: &str = "MemTotal:       16000000 kB\nMemFree:         2000000 kB\n\
        MemAvailable:    9000000 kB\nBuffers:          100000 kB\nCached:          4000000 kB\n\
        SwapCached:            0 kB\nShmem:            300000 kB\nAnonPages:       3000000 kB\n\
        Slab:             500000 kB\nSReclaimable:     350000 kB\nSUnreclaim:       150000 kB\n\
        SwapTotal:       2000000 kB\nSwapFree:        1500000 kB\nCommitLimit:    10000000 kB\n\
        Committed_AS:    7000000 kB\n";

    #[test]
    fn meminfo_fields() {
        let m = parse_meminfo(MEMINFO_SAMPLE).unwrap();
        let k = |v: u64| Some(v * 1024);
        assert_eq!(m.total.get(), k(16_000_000));
        assert_eq!(m.available.get(), k(9_000_000));
        assert_eq!(m.app.get(), k(3_300_000));
        assert_eq!(m.cached.get(), k(4_450_000));
        assert_eq!(m.buffers.get(), k(100_000));
        assert_eq!(m.shared.get(), k(300_000));
        assert_eq!(m.slab.get(), k(500_000));
        assert_eq!(m.committed.get(), k(7_000_000));
        assert_eq!(m.commit_limit.get(), k(10_000_000));
        assert_eq!(m.swap_total.get(), k(2_000_000));
        assert_eq!(m.swap_used.get(), k(500_000));
        assert_eq!(m.wired.state, State::NotApplicable);
        assert_eq!(m.pagefile_used.state, State::NotApplicable);
        assert_eq!(m.kernel_level.state, State::NotApplicable);
        assert_eq!(m.compressed.state, State::NotApplicable);
        assert_eq!(m.stall_pct.state, State::NotSupported);
    }

    #[test]
    fn meminfo_edges() {
        let old = MEMINFO_SAMPLE.replace("MemAvailable:    9000000 kB\n", "");
        assert!(parse_meminfo(&old).is_err());
        assert!(parse_meminfo("MemAvailable: 5 kB\n").is_err());
        assert!(parse_meminfo("MemTotal: 5 kB\nMemAvailable: 6 kB\n").is_err());
        let swap = "MemTotal: 10 kB\nMemAvailable: 5 kB\nSwapTotal: 100 kB\nSwapFree: 200 kB\n";
        assert_eq!(parse_meminfo(swap).unwrap().swap_used, Value::ok(0));
        let slab = "MemTotal: 10 kB\nMemAvailable: 5 kB\nSReclaimable: 3 kB\nSUnreclaim: 2 kB\n";
        let m = parse_meminfo(slab).unwrap();
        assert_eq!(m.slab, Value::ok(5 * 1024));
        assert_eq!(m.cached.state, State::Unavailable);
        assert_eq!(m.swap_used.state, State::Unavailable);
        assert_eq!(m.buffers.state, State::Unavailable);
    }

    #[test]
    fn compressed_memory() {
        let z = "MemTotal: 10 kB\nZswap: 4 kB\n";
        assert_eq!(compressed(z, false, None), Value::ok(4096));
        assert_eq!(compressed(z, false, Some(100)), Value::ok(4196));
        let zero = "Zswap: 0 kB\n";
        assert_eq!(compressed(zero, true, None), Value::ok(0));
        assert_eq!(compressed(zero, false, None).state, State::NotApplicable);
        assert_eq!(compressed("MemTotal: 1 kB\n", true, None).state, State::NotApplicable);
        assert_eq!(compressed("", false, Some(7)), Value::ok(7));
        assert!(zswap_on(Some("Y\n")));
        assert!(zswap_on(Some("1")));
        assert!(!zswap_on(Some("N")));
        assert!(!zswap_on(None));
        assert_eq!(zram_used("4096 1024 2048 0 4096 0 0 0 0\n"), Some(2048));
        assert_eq!(zram_used("1 2"), None);
    }

    #[test]
    fn psi() {
        let t = "some avg10=1.25 avg60=0.50 avg300=0.10 total=12345\nfull avg10=0.75 avg60=0 avg300=0 total=1\n";
        assert_eq!(parse_psi(t), Value::ok(1.25));
        assert_eq!(parse_psi("full avg10=1.00\n").state, State::Unavailable);
        assert_eq!(parse_psi("some avg60=1.00\n").state, State::Unavailable);
    }

    #[test]
    fn vmstat() {
        let (i, o) = parse_vmstat("nr_free_pages 100\npswpin 7\npswpout 9\n");
        assert_eq!((i, o), (Value::ok(7), Value::ok(9)));
        let (i, o) = parse_vmstat("pswpin 3\n");
        assert_eq!(i, Value::ok(3));
        assert_eq!(o.state, State::Unavailable);
    }
}
