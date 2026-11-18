//! runs the real `insider --dump` against the real platform provider and checks it delivers data.

use std::path::PathBuf;
use std::process::Command;

const BYTE_UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];

// runs the binary with an empty config dir, so user settings (e.g. perCoreCpuStatistics) cannot apply
fn run_dump() -> String {
    run_dump_with(&[], "dump")
}

fn run_dump_with(extra: &[&str], tag: &str) -> String {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{tag}-home-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("create temp home");
    let out = Command::new(env!("CARGO_BIN_EXE_insider"))
        .arg("--dump")
        .args(extra)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .output()
        .expect("run insider --dump");
    let _ = std::fs::remove_dir_all(&home);
    let stdout = String::from_utf8(out.stdout).expect("stdout is utf-8");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "exit {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
    assert!(stderr.is_empty(), "stderr not empty:\n{stderr}\nstdout:\n{stdout}");
    stdout
}

// the rest of the first line starting with `prefix`
fn line_after<'a>(out: &'a str, prefix: &str) -> &'a str {
    out.lines()
        .find_map(|l| l.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("no line starting with {prefix:?} in:\n{out}"))
        .trim()
}

fn pct(s: &str) -> f64 {
    let v: f64 = s
        .strip_suffix('%')
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("not a percentage: {s:?}"));
    assert!((0.0..=100.0).contains(&v), "percentage out of range: {s:?}");
    v
}

// "3.0 GB" -> bytes
fn size(s: &str) -> f64 {
    let (n, unit) = s.split_once(' ').unwrap_or_else(|| panic!("not a size: {s:?}"));
    let n: f64 = n.parse().unwrap_or_else(|_| panic!("not a size: {s:?}"));
    let exp = BYTE_UNITS
        .iter()
        .position(|u| *u == unit)
        .unwrap_or_else(|| panic!("not a size unit: {s:?}"));
    assert!(n >= 0.0, "negative size: {s:?}");
    n * 1024f64.powi(exp as i32)
}

// "1.23 KB/sec" -> bytes per second
fn rate(s: &str) -> f64 {
    let unit = s.strip_suffix("/sec").unwrap_or_else(|| panic!("not a rate: {s:?}"));
    size(unit)
}

#[test]
fn dump_reports_real_platform_data() {
    let out = run_dump();

    let generation: u64 = line_after(&out, "generation ").parse().expect("generation is a number");
    assert!(generation >= 2, "generation {generation}");

    // "9.6% (kernel 4.1%)"
    let cpu = line_after(&out, "cpu total ");
    let (total, kernel) = cpu
        .strip_suffix(')')
        .and_then(|c| c.split_once(" (kernel "))
        .unwrap_or_else(|| panic!("bad cpu total line: {cpu:?}"));
    pct(total);
    pct(kernel);

    let cores = line_after(&out, "cpu per core ");
    let cores: Vec<&str> = cores
        .strip_prefix('[')
        .and_then(|c| c.strip_suffix(']'))
        .unwrap_or_else(|| panic!("bad per core line: {cores:?}"))
        .split_whitespace()
        .collect();
    let logical = std::thread::available_parallelism()
        .expect("available_parallelism")
        .get();
    assert!(!cores.is_empty(), "no per-core entries");
    assert_eq!(cores.len(), logical, "per-core entries {cores:?}");
    cores.iter().for_each(|c| _ = pct(c));

    // "3.0 GB / 11.7 GB (25.5%)"
    let mem = line_after(&out, "memory ");
    let (used, rest) = mem
        .split_once(" / ")
        .unwrap_or_else(|| panic!("bad memory line: {mem:?}"));
    let (total, used_pct) = rest
        .strip_suffix(')')
        .and_then(|r| r.split_once(" ("))
        .unwrap_or_else(|| panic!("bad memory line: {mem:?}"));
    size(used);
    assert!(size(total) > 0.0, "memory total {total:?}");
    pct(used_pct);

    let load = line_after(&out, "load ");
    if cfg!(target_os = "linux") {
        let l: f64 = load.parse().unwrap_or_else(|_| panic!("load not a number: {load:?}"));
        assert!(l >= 0.0, "load {l}");
    } else {
        assert_ne!(load, "error", "load reported error");
    }

    let procs: u64 = line_after(&out, "processes ").parse().expect("processes is a number");
    assert!(procs >= 1, "processes {procs}");

    assert!(out.lines().any(|l| l.starts_with("disk ")), "no disk line in:\n{out}");

    // "rx 1.2 KB/sec tx 0 B/sec"
    let net = line_after(&out, "net total ");
    let (rx, tx) = net
        .strip_prefix("rx ")
        .and_then(|n| n.split_once(" tx "))
        .unwrap_or_else(|| panic!("bad net total line: {net:?}"));
    rate(rx);
    rate(tx);
}

#[test]
fn demo_dump_is_the_same_on_every_run() {
    let a = run_dump_with(&["--demo"], "demo-a");
    let b = run_dump_with(&["--demo"], "demo-b");
    assert_eq!(a, b, "two --dump --demo runs differ");
    // the made-up machine, not this one: ten cores, 32 GB, its own disks and processes
    assert_eq!(line_after(&a, "generation "), "1200", "{a}");
    let cores = line_after(&a, "cpu per core ");
    assert_eq!(cores.split_whitespace().count(), 10, "{a}");
    assert!(line_after(&a, "memory ").contains("/ 32.0 GB"), "{a}");
    assert!(a.lines().any(|l| l.starts_with("disk disk0")), "{a}");
    assert!(a.contains("rustc"), "{a}");
}
