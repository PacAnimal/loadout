//! CPU times and static facts.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use loadout_core::arith::{sat_add, sat_mul, sat_sum};
use loadout_core::raw::{CpuCaches, CpuStatic, CpuTime, CpuTimes};
use loadout_core::value::Value;

use super::procfs::{attr, attr_u64, read_capped};

const STAT: &str = "/proc/stat";
const CPUINFO: &str = "/proc/cpuinfo";
const SYS_CPU: &str = "/sys/devices/system/cpu";
const HYBRID_CORE: &str = "/sys/bus/event_source/devices/cpu_core/cpus";
const HYBRID_ATOM: &str = "/sys/bus/event_source/devices/cpu_atom/cpus";
const STAT_MAX: u64 = 4 << 20;
const MAX_CPU: usize = 65_535;
const STATIC_TTL: Duration = Duration::from_secs(60);

/// `N` of a `cpuN` name; `None` for the aggregate `cpu` or anything else.
pub fn cpu_index(name: &str) -> Option<usize> {
    let digits = name.strip_prefix("cpu")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|&n| n <= MAX_CPU)
}

/// One `/proc/stat` cpu line's counters after the label; `None` when the first four do not parse.
pub fn stat_line(fields: &str) -> Option<CpuTime> {
    let mut it = fields.split_whitespace().map(|f| f.parse::<u64>());
    let mut v = [0u64; 8];
    for (i, slot) in v.iter_mut().enumerate() {
        match it.next() {
            Some(Ok(x)) => *slot = x,
            // iowait..steal are absent on old kernels
            None if i >= 4 => break,
            _ => return None,
        }
    }
    let [user, nice, system, idle, iowait, irq, softirq, steal] = v;
    let kernel = sat_sum([system, irq, softirq]);
    let busy = sat_sum([user, nice, kernel, steal]);
    Some(CpuTime {
        busy,
        kernel,
        total: sat_sum([busy, idle, iowait]),
    })
}

/// Aggregate and per-CPU counters; `per_cpu[N]` from `cpuN`, gaps `unavailable`.
pub fn parse_stat(text: &str) -> Result<CpuTimes, String> {
    let mut aggregate = None;
    let mut per: BTreeMap<usize, Value<CpuTime>> = BTreeMap::new();
    for line in text.lines() {
        let Some((label, rest)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        if label == "cpu" {
            aggregate = Some(stat_line(rest).map_or_else(Value::unavailable, Value::ok));
        } else if let Some(n) = cpu_index(label) {
            per.insert(n, stat_line(rest).map_or_else(Value::unavailable, Value::ok));
        }
    }
    if aggregate.is_none() && per.is_empty() {
        return Err("/proc/stat has no cpu lines".to_string());
    }
    let len = per.keys().next_back().map_or(0, |&n| n + 1);
    let mut per_cpu = vec![Value::unavailable(); len];
    for (n, v) in per {
        per_cpu[n] = v;
    }
    Ok(CpuTimes {
        per_cpu,
        aggregate: aggregate.unwrap_or_else(Value::unavailable),
    })
}

/// sysfs cpulist (`0-3,8`); `None` when malformed.
pub fn cpu_list(text: &str) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    for part in text.trim().split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.trim().parse::<usize>().ok()?, b.trim().parse::<usize>().ok()?),
            None => {
                let a = part.parse::<usize>().ok()?;
                (a, a)
            }
        };
        if a > b || b > MAX_CPU {
            return None;
        }
        out.extend(a..=b);
    }
    Some(out)
}

/// Intel hybrid class per CPU: `cpu_core` → 1, `cpu_atom` → 0, neither → `not_supported`.
pub fn hybrid_classes(n: usize, core: &[usize], atom: &[usize]) -> Vec<Value<i64>> {
    let mut out = vec![Value::not_supported(); n];
    for (list, class) in [(atom, 0), (core, 1)] {
        for &c in list {
            if let Some(slot) = out.get_mut(c) {
                *slot = Value::ok(class);
            }
        }
    }
    out
}

/// Cache `size` attribute (`32K`, `8M`, plain bytes) in bytes.
pub fn cache_size(text: &str) -> Option<u64> {
    let t = text.trim();
    let split = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let n: u64 = num.parse().ok()?;
    let mul = match unit.trim() {
        "" => 1,
        "K" | "k" => 1 << 10,
        "M" | "m" => 1 << 20,
        "G" | "g" => 1 << 30,
        _ => return None,
    };
    Some(sat_mul(n, mul))
}

/// One `cpuN/cache/indexK` directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheEntry {
    pub level: u32,
    pub kind: String,
    pub size: u64,
    pub shared: String,
}

/// Sizes summed over distinct `shared_cpu_map` groups; level 1 split by type.
pub fn sum_caches(entries: &[CacheEntry]) -> CpuCaches {
    let mut seen = HashSet::new();
    let mut sums: [Option<u64>; 4] = [None; 4];
    for e in entries {
        let slot = match (e.level, e.kind.as_str()) {
            (1, "Instruction") => 0,
            (1, "Data") => 1,
            (2, _) => 2,
            (3, _) => 3,
            _ => continue,
        };
        if seen.insert((slot, e.shared.as_str())) {
            sums[slot] = Some(sat_add(sums[slot].unwrap_or(0), e.size));
        }
    }
    let v = |s: Option<u64>| s.map_or_else(Value::unavailable, Value::ok);
    CpuCaches {
        l1i: v(sums[0]),
        l1d: v(sums[1]),
        l1: Value::not_applicable(),
        l2: v(sums[2]),
        l3: v(sums[3]),
    }
}

/// Text after `key :` on the first matching `/proc/cpuinfo` line.
pub fn cpuinfo_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == key).then(|| v.trim())
    })
}

pub fn cpu_model(cpuinfo: &str) -> Value<String> {
    ["model name", "Hardware", "Model", "Processor"]
        .iter()
        .find_map(|k| cpuinfo_value(cpuinfo, k).filter(|v| !v.is_empty()))
        .map_or_else(Value::unavailable, |v| Value::ok(v.to_string()))
}

/// `(virt_supported, in_vm)` from the cpuinfo flags; no `vmx`/`svm` is "not reported" → `unavailable`.
pub fn virt_flags(cpuinfo: &str) -> (Value<bool>, Value<bool>) {
    let Some(flags) = cpuinfo_value(cpuinfo, "flags") else {
        return (Value::unavailable(), Value::unavailable());
    };
    let padded = format!(" {flags} ");
    let virt = if padded.contains(" vmx ") || padded.contains(" svm ") {
        Value::ok(true)
    } else {
        Value::unavailable()
    };
    (virt, Value::ok(padded.contains(" hypervisor ")))
}

/// Distinct packages and (package, core) pairs.
pub fn topology_counts(pairs: &[(u64, u64)]) -> (Value<u32>, Value<u32>) {
    let count = |n: usize| match n {
        0 => Value::unavailable(),
        n => Value::ok(u32::try_from(n).unwrap_or(u32::MAX)),
    };
    let packages: HashSet<u64> = pairs.iter().map(|p| p.0).collect();
    let cores: HashSet<(u64, u64)> = pairs.iter().copied().collect();
    (count(cores.len()), count(packages.len()))
}

/// kHz attribute → Hz; 0 or missing → `None`.
pub fn khz_to_hz(khz: Option<u64>) -> Option<u64> {
    khz.filter(|&k| k > 0).map(|k| sat_mul(k, 1000))
}

pub struct CpuCollector {
    statics: Option<(Instant, CpuStatic)>,
    classes: Option<(usize, Vec<Value<i64>>)>,
}

impl CpuCollector {
    pub fn new() -> Self {
        CpuCollector {
            statics: None,
            classes: None,
        }
    }

    pub fn times(&mut self) -> Result<CpuTimes, String> {
        let text = read_capped(STAT, STAT_MAX).map_err(|e| format!("{STAT}: {e}"))?;
        parse_stat(&text)
    }

    pub fn statics(&mut self) -> CpuStatic {
        let fresh = matches!(&self.statics, Some((t, _)) if t.elapsed() < STATIC_TTL);
        if !fresh {
            self.statics = Some((Instant::now(), read_statics()));
        }
        let mut s = self.statics.as_ref().map(|(_, s)| s.clone()).unwrap_or_default();
        let n = s.logical_count.get().map_or(0, |c| c as usize);
        if !matches!(&self.classes, Some((k, _)) if *k == n) {
            self.classes = Some((n, read_classes(n)));
        }
        if let Some((_, map)) = &self.classes {
            s.class_hint = map.clone();
        }
        s.numa_node = vec![Value::not_supported(); n];
        s
    }
}

fn logical_count() -> Value<u32> {
    // SAFETY: sysconf has no preconditions.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    match u64::try_from(n) {
        Ok(n) if n >= 1 => Value::ok(u32::try_from(n).unwrap_or(u32::MAX)),
        _ => Value::unavailable(),
    }
}

fn cpu_dirs() -> Vec<usize> {
    let mut out: Vec<usize> = std::fs::read_dir(SYS_CPU)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter_map(|e| cpu_index(&e.file_name().to_string_lossy()))
                .collect()
        })
        .unwrap_or_default();
    out.sort_unstable();
    out
}

fn read_cache_entries(cpu: &Path) -> Vec<CacheEntry> {
    let Ok(rd) = std::fs::read_dir(cpu.join("cache")) else {
        return Vec::new();
    };
    rd.filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("index"))
        .filter_map(|e| {
            let p = e.path();
            Some(CacheEntry {
                level: attr(p.join("level"))?.parse().ok()?,
                kind: attr(p.join("type"))?,
                size: cache_size(&attr(p.join("size"))?)?,
                shared: attr(p.join("shared_cpu_map")).unwrap_or_default(),
            })
        })
        .collect()
}

fn read_statics() -> CpuStatic {
    let root = Path::new(SYS_CPU);
    let mut pairs = Vec::new();
    let mut caches = Vec::new();
    for n in cpu_dirs() {
        let dir = root.join(format!("cpu{n}"));
        let topo = dir.join("topology");
        if let (Some(p), Some(c)) = (
            attr_u64(topo.join("physical_package_id")),
            attr_u64(topo.join("core_id")),
        ) {
            pairs.push((p, c));
        }
        caches.extend(read_cache_entries(&dir));
    }
    let (physical_count, package_count) = topology_counts(&pairs);
    let freq = root.join("cpu0/cpufreq");
    let base =
        khz_to_hz(attr_u64(freq.join("base_frequency"))).or_else(|| khz_to_hz(attr_u64(freq.join("cpuinfo_max_freq"))));
    let cpuinfo = read_capped(CPUINFO, STAT_MAX).unwrap_or_default();
    let (virt_supported, in_vm) = virt_flags(&cpuinfo);
    CpuStatic {
        logical_count: logical_count(),
        physical_count,
        package_count,
        class_hint: Vec::new(),
        numa_node: Vec::new(),
        model: cpu_model(&cpuinfo),
        caches: sum_caches(&caches),
        base_clock_hz: base.map_or_else(Value::unavailable, Value::ok),
        virt_supported,
        in_vm,
    }
}

fn read_classes(n: usize) -> Vec<Value<i64>> {
    let list = |p: &str| attr(p).and_then(|t| cpu_list(&t)).filter(|l| !l.is_empty());
    if let (Some(core), Some(atom)) = (list(HYBRID_CORE), list(HYBRID_ATOM)) {
        return hybrid_classes(n, &core, &atom);
    }
    (0..n)
        .map(|i| {
            attr(format!("{SYS_CPU}/cpu{i}/cpu_capacity"))
                .and_then(|t| t.parse::<i64>().ok())
                .map_or_else(Value::not_supported, Value::ok)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use loadout_core::value::State;

    #[test]
    fn stat_fields() {
        let t = stat_line(" 10 1 5 80 2 3 4 6 7 8").unwrap();
        assert_eq!(
            t,
            CpuTime {
                busy: 10 + 1 + 5 + 3 + 4 + 6,
                kernel: 5 + 3 + 4,
                total: 10 + 1 + 5 + 80 + 2 + 3 + 4 + 6,
            }
        );
        // old kernel: only user nice system idle
        assert_eq!(
            stat_line("10 1 5 80"),
            Some(CpuTime {
                busy: 16,
                kernel: 5,
                total: 96
            })
        );
        assert_eq!(stat_line("10 1 5"), None);
        assert_eq!(stat_line("10 x 5 80"), None);
        let max = stat_line(&format!("{} 1 1 1", u64::MAX)).unwrap();
        assert_eq!(max.busy, u64::MAX);
        assert_eq!(max.total, u64::MAX);
    }

    #[test]
    fn stat_lines() {
        let text = "cpu  4 0 2 10 0 0 0 0 0 0\ncpu0 1 0 1 5 0 0 0 0 0 0\ncpu2 3 0 1 5 0 0 0 0 0 0\n\
                    cpufreq 1 2 3 4\nintr 1 2\nctxt 5\n";
        let t = parse_stat(text).unwrap();
        assert_eq!(t.aggregate.get().map(|c| c.total), Some(16));
        assert_eq!(t.per_cpu.len(), 3);
        assert_eq!(t.per_cpu[0].get().map(|c| c.busy), Some(2));
        assert_eq!(t.per_cpu[1].state, State::Unavailable);
        assert_eq!(t.per_cpu[2].get().map(|c| c.kernel), Some(1));
        assert!(parse_stat("intr 1\n").is_err());
        let no_agg = parse_stat("cpu0 1 1 1 1\n").unwrap();
        assert_eq!(no_agg.aggregate.state, State::Unavailable);
    }

    #[test]
    fn cpu_names() {
        assert_eq!(cpu_index("cpu12"), Some(12));
        assert_eq!(cpu_index("cpu"), None);
        assert_eq!(cpu_index("cpufreq"), None);
        assert_eq!(cpu_index("cpu65536"), None);
        assert_eq!(cpu_index("cpu+1"), None);
    }

    #[test]
    fn cpu_lists() {
        assert_eq!(cpu_list("0-3,8\n"), Some(vec![0, 1, 2, 3, 8]));
        assert_eq!(cpu_list("5"), Some(vec![5]));
        assert_eq!(cpu_list(""), Some(vec![]));
        assert_eq!(cpu_list("3-1"), None);
        assert_eq!(cpu_list("a-b"), None);
        assert_eq!(cpu_list("0-99999"), None);
    }

    #[test]
    fn hybrid_map() {
        let m = hybrid_classes(4, &[0, 1], &[2, 9]);
        assert_eq!(m[0], Value::ok(1));
        assert_eq!(m[2], Value::ok(0));
        assert_eq!(m[3].state, State::NotSupported);
        let classes = loadout_core::derive::core_classes(&hybrid_classes(3, &[0], &[1, 2]));
        assert_eq!(classes[0], loadout_core::raw::CoreClass::Performance);
        assert_eq!(classes[1], loadout_core::raw::CoreClass::Efficiency);
    }

    #[test]
    fn cache_sizes() {
        assert_eq!(cache_size("32K"), Some(32 * 1024));
        assert_eq!(cache_size("8M\n"), Some(8 << 20));
        assert_eq!(cache_size("512"), Some(512));
        assert_eq!(cache_size("K"), None);
        assert_eq!(cache_size("3X"), None);
    }

    #[test]
    fn cache_sums() {
        let e = |level, kind: &str, size, shared: &str| CacheEntry {
            level,
            kind: kind.to_string(),
            size,
            shared: shared.to_string(),
        };
        let c = sum_caches(&[
            e(1, "Data", 48, "01"),
            e(1, "Instruction", 32, "01"),
            e(1, "Data", 48, "02"),
            e(1, "Data", 48, "02"),
            e(2, "Unified", 1000, "03"),
            e(2, "Unified", 1000, "03"),
            e(3, "Unified", 9000, "ff"),
        ]);
        assert_eq!(c.l1d, Value::ok(96));
        assert_eq!(c.l1i, Value::ok(32));
        assert_eq!(c.l2, Value::ok(1000));
        assert_eq!(c.l3, Value::ok(9000));
        assert_eq!(c.l1.state, State::NotApplicable);
        assert_eq!(sum_caches(&[]).l3.state, State::Unavailable);
    }

    #[test]
    fn cpuinfo_fields() {
        let x86 = "processor\t: 0\nmodel name\t: Intel(R) Core(TM) i7\nflags\t\t: fpu vmx hypervisor sse\n";
        assert_eq!(cpu_model(x86), Value::ok("Intel(R) Core(TM) i7".to_string()));
        assert_eq!(virt_flags(x86), (Value::ok(true), Value::ok(true)));
        let amd = "flags : fpu svm\n";
        assert_eq!(virt_flags(amd), (Value::ok(true), Value::ok(false)));
        let plain = "flags : fpu vmxx\n";
        assert_eq!(virt_flags(plain).0.state, State::Unavailable);
        assert_eq!(virt_flags(plain).1, Value::ok(false));
        let arm = "processor\t: 0\nBogoMIPS\t: 48.00\nHardware\t: BCM2835\nModel\t\t: Raspberry Pi 4\n";
        assert_eq!(cpu_model(arm), Value::ok("BCM2835".to_string()));
        assert_eq!(virt_flags(arm).1.state, State::Unavailable);
        assert_eq!(cpu_model("processor : 0\n").state, State::Unavailable);
    }

    #[test]
    fn topology() {
        let (phys, pkgs) = topology_counts(&[(0, 0), (0, 0), (0, 1), (1, 0)]);
        assert_eq!(phys, Value::ok(3));
        assert_eq!(pkgs, Value::ok(2));
        assert_eq!(topology_counts(&[]).0.state, State::Unavailable);
    }

    #[test]
    fn frequencies() {
        assert_eq!(khz_to_hz(Some(2_400_000)), Some(2_400_000_000));
        assert_eq!(khz_to_hz(Some(0)), None);
        assert_eq!(khz_to_hz(None), None);
    }
}
