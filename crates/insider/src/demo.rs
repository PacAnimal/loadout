//! `--demo`: the made-up machine of [`insider_providers::DemoProvider`] instead of the real one, with
//! history prefilled so graphs are full from the first frame, and default settings that are never
//! read from or saved to the settings file.
//!
//! The engine clock starts at 0 and the prefill takes [`PREFILL`] samples one update interval apart,
//! so every run reaches the same frame. [`Demo::Live`] then keeps sampling in real time;
//! [`Demo::Still`] holds the clock there and ignores refreshes and speed changes, so every front end
//! shows the same frame for as long as it runs (screenshot comparisons).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use insider_core::engine::Clock;
use insider_core::{Command, DeriveOptions, Engine, EngineConfig, Frame, UpdateSpeed};

/// Samples taken before the first frame is shown: 10 minutes at the default 500 ms speed.
pub const PREFILL: u64 = 1200;

const WAIT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Demo {
    /// made-up readings that keep coming
    Live,
    /// made-up readings held at the prefilled frame
    Still,
}

impl Demo {
    /// `--demo` or `--demo=still`.
    pub fn parse(arg: &str) -> Option<Option<Demo>> {
        match arg {
            "--demo" | "--demo=live" => Some(Some(Demo::Live)),
            "--demo=still" => Some(Some(Demo::Still)),
            _ => None,
        }
    }
}

static MODE: OnceLock<Option<Demo>> = OnceLock::new();

/// Sets the mode for this process; the first call wins.
pub fn set(mode: Option<Demo>) {
    let _ = MODE.set(mode);
}

/// The mode set by [`set`], `None` for real readings.
pub fn mode() -> Option<Demo> {
    MODE.get().copied().flatten()
}

pub fn active() -> bool {
    mode().is_some()
}

/// Held at a set time until [`DemoClock::run`], then real time on from there.
#[derive(Debug, Default)]
pub struct DemoClock {
    held: AtomicU64,
    since: Mutex<Option<Instant>>,
}

impl DemoClock {
    pub fn hold(&self, ns: u64) {
        self.held.store(ns, Ordering::SeqCst);
    }

    pub fn run(&self) {
        *self.since.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
    }
}

impl Clock for DemoClock {
    fn now_ns(&self) -> u64 {
        let held = self.held.load(Ordering::SeqCst);
        match *self.since.lock().unwrap_or_else(|p| p.into_inner()) {
            Some(t) => held.saturating_add(u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX)),
            None => held,
        }
    }
}

/// The update interval the demo samples at for `speed` (paused: the graph interval, 1 s).
pub fn step_ns(speed: UpdateSpeed) -> u64 {
    u64::try_from(speed.graph_interval().as_nanos()).unwrap_or(1_000_000_000)
}

/// Starts a paused engine on the demo provider and takes `samples` samples `step` apart on `clock`.
/// Returns the engine (still paused, clock held at the last sample) and the last frame.
pub fn start(config: EngineConfig, clock: &Arc<DemoClock>, samples: u64) -> std::io::Result<(Engine, Frame)> {
    let step = step_ns(config.speed);
    let config = EngineConfig {
        speed: UpdateSpeed::Paused,
        clock: clock.clone(),
        retention_ns: config.retention_ns.max(samples * step),
        derive: DeriveOptions {
            hide_pid: None,
            ..config.derive
        },
        ..config
    };
    let engine = Engine::start(Box::new(insider_providers::DemoProvider::new(step)), config)?;
    let mut last = None;
    for i in 0..samples.max(1) {
        clock.hold(i * step);
        engine.refresh();
        last = engine.recv_timeout(WAIT);
        if last.is_none() {
            break;
        }
    }
    let last = last.ok_or_else(|| std::io::Error::other("demo: no frame from the sampler"))?;
    Ok((engine, last))
}

/// Lets a [`Demo::Live`] engine sample on in real time from one step after the prefill, so the
/// first live sample is a whole interval after the last made-up one.
pub fn go_live(engine: &Engine, clock: &DemoClock, samples: u64, speed: UpdateSpeed) {
    clock.hold(samples.max(1) * step_ns(speed));
    clock.run();
    engine.set_speed(speed);
}

/// What the engine may be told in demo: no new samples in [`Demo::Still`] (the clock is held, so a
/// sample would have no time step), and never hide a made-up pid because it is our real one.
pub fn filter(mode: Demo, cmd: Command) -> Option<Command> {
    match cmd {
        Command::Refresh | Command::SetSpeed(_) if mode == Demo::Still => None,
        Command::SetDeriveOptions(mut o) => {
            o.hide_pid = None;
            Some(Command::SetDeriveOptions(o))
        }
        other => Some(other),
    }
}
