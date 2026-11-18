//! `--dump`: two refreshes about 1 s apart, then a text summary of the second frame. With `--demo`
//! the summary of the demo's prefilled frame, the same on every run.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use loadout_core::derive::Derived;
use loadout_core::engine::{Engine, EngineConfig, Frame, UpdateSpeed};
use loadout_core::processes::ProcKey;
use loadout_core::value::Value;
use loadout_render::format;

const WAIT: Duration = Duration::from_secs(10);
const TOP: usize = 5;

pub fn dump(demo: bool) -> Result<(), String> {
    if demo {
        return dump_demo();
    }
    // same derivation as the TUI, so showSelfInReports and perCoreCpuStatistics apply
    let settings = loadout::settings::default_path()
        .map(|p| loadout::settings::Settings::load(&p).settings)
        .unwrap_or_default();
    let config = EngineConfig {
        speed: UpdateSpeed::Paused,
        derive: loadout::app::derive_options(&settings),
        ..EngineConfig::default()
    };
    let engine = Engine::start(loadout_providers::default_provider(), config).map_err(|e| e.to_string())?;
    let frame = |engine: &Engine| -> Result<Frame, String> {
        engine.refresh();
        engine
            .recv_timeout(WAIT)
            .ok_or_else(|| "no frame from the sampler".to_string())
    };
    frame(&engine)?;
    std::thread::sleep(Duration::from_secs(1));
    let f = frame(&engine)?;
    engine.shutdown();
    print!("{}", summary(&f));
    Ok(())
}

/// Default settings (the file is not read), the demo engine prefilled, its last frame.
fn dump_demo() -> Result<(), String> {
    let settings = loadout::settings::Settings::default();
    let config = EngineConfig {
        speed: settings.update_speed,
        derive: loadout::app::derive_options(&settings),
        ..EngineConfig::default()
    };
    let clock = Arc::new(loadout::demo::DemoClock::default());
    let (engine, f) = loadout::demo::start(config, &clock, loadout::demo::PREFILL).map_err(|e| e.to_string())?;
    engine.shutdown();
    print!("{}", summary(&f));
    Ok(())
}

fn pct(v: &Value<f64>) -> String {
    v.get().map_or_else(|| v.state.name().to_string(), format::percent)
}

fn bytes(v: &Value<u64>) -> String {
    v.get()
        .map_or_else(|| v.state.name().to_string(), |b| format::bytes(b as f64))
}

fn rate(v: &Value<f64>) -> String {
    v.get().map_or_else(|| v.state.name().to_string(), format::byte_rate)
}

fn summary(f: &Frame) -> String {
    let (s, d) = (&f.snapshot, &f.derived);
    let mut out = String::new();
    let mut line = |t: String| {
        out.push_str(&t);
        out.push('\n');
    };
    line(format!("generation {}", s.generation));
    line(format!(
        "cpu total {} (kernel {})",
        pct(&d.cpu.total.utilisation),
        pct(&d.cpu.total.kernel)
    ));
    let per: Vec<String> = d.cpu.per_cpu.iter().map(|c| pct(&c.utilisation)).collect();
    line(format!("cpu per core [{}]", per.join(" ")));
    line(format!(
        "memory {} / {} ({})",
        bytes(&d.memory.used),
        bytes(&d.memory.total),
        pct(&d.memory.used_pct)
    ));
    line(format!(
        "load {}",
        d.load1
            .get()
            .map_or_else(|| d.load1.state.name().to_string(), |l| format!("{l:.2}"))
    ));

    let names: HashMap<ProcKey, String> = s
        .process_records()
        .iter()
        .map(|r| (ProcKey::of(r), r.name.shown().unwrap_or_default()))
        .collect();
    let name = |k: &ProcKey| names.get(k).cloned().unwrap_or_default();
    line(format!("processes {}", d.process_count.get().unwrap_or(0)));
    line("top cpu:".into());
    for (k, v) in d.top_cpu.iter().take(TOP) {
        line(format!("  {:>7} {:<28} {}", k.pid, name(k), format::percent(*v)));
    }
    line("top memory:".into());
    for (k, v) in d.top_mem.iter().take(TOP) {
        line(format!("  {:>7} {:<28} {}", k.pid, name(k), format::bytes(*v)));
    }
    disks_and_net(d, &mut line);
    out
}

fn disks_and_net(d: &Derived, line: &mut impl FnMut(String)) {
    for disk in &d.disks {
        line(format!(
            "disk {:<8} read {} write {} active {}",
            disk.id,
            rate(&disk.read_rate),
            rate(&disk.write_rate),
            pct(&disk.active)
        ));
    }
    for n in &d.nets {
        if n.rx_rate.get().unwrap_or(0.0) > 0.0 || n.tx_rate.get().unwrap_or(0.0) > 0.0 {
            line(format!(
                "net {:<8} rx {} tx {}",
                n.name,
                rate(&n.rx_rate),
                rate(&n.tx_rate)
            ));
        }
    }
    line(format!(
        "net total rx {} tx {}",
        rate(&d.net_total.rx_rate),
        rate(&d.net_total.tx_rate)
    ));
}
