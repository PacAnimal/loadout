//! The sampling engine: one background thread that owns the provider, ticks at the update speed,
//! and publishes frames (snapshot + derived values) and the shared history.
//!

use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, TryLockError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::derive::{DeriveOptions, Derived, Deriver};
use crate::history::{DEFAULT_RETENTION_NS, History};
use crate::processes::ProcKey;
use crate::provider::{Provider, RawSample};
use crate::raw::{HealthRecord, ProcessAction};
use crate::snapshot::Snapshot;
use crate::value::{State, Value};

/// The `updateSpeed` setting. Stored names and UI labels are offset by one step ("Fast" stores `high`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UpdateSpeed {
    /// 250 ms, label "Fast".
    High,
    /// 500 ms, label "High" (default).
    #[default]
    Medium,
    /// 1000 ms, label "Normal".
    Normal,
    /// 2000 ms, label "Slow".
    Slow,
    /// No timed ticks.
    Paused,
}

impl UpdateSpeed {
    pub const ALL: [UpdateSpeed; 5] = [
        UpdateSpeed::High,
        UpdateSpeed::Medium,
        UpdateSpeed::Normal,
        UpdateSpeed::Slow,
        UpdateSpeed::Paused,
    ];

    /// Tick interval; `None` when paused.
    pub fn interval(self) -> Option<Duration> {
        match self {
            UpdateSpeed::High => Some(Duration::from_millis(250)),
            UpdateSpeed::Medium => Some(Duration::from_millis(500)),
            UpdateSpeed::Normal => Some(Duration::from_millis(1000)),
            UpdateSpeed::Slow => Some(Duration::from_millis(2000)),
            UpdateSpeed::Paused => None,
        }
    }

    /// Interval used for graph geometry: paused uses the `normal` interval (1 s).
    pub fn graph_interval(self) -> Duration {
        self.interval().unwrap_or(Duration::from_millis(1000))
    }

    /// UI label.
    pub fn label(self) -> &'static str {
        match self {
            UpdateSpeed::High => "Fast",
            UpdateSpeed::Medium => "High",
            UpdateSpeed::Normal => "Normal",
            UpdateSpeed::Slow => "Slow",
            UpdateSpeed::Paused => "Paused",
        }
    }

    /// Stored settings value.
    pub fn key(self) -> &'static str {
        match self {
            UpdateSpeed::High => "high",
            UpdateSpeed::Medium => "medium",
            UpdateSpeed::Normal => "normal",
            UpdateSpeed::Slow => "slow",
            UpdateSpeed::Paused => "paused",
        }
    }

    /// Parses a stored value; unknown strings → `None` (the caller keeps the default `medium`).
    pub fn from_key(key: &str) -> Option<Self> {
        UpdateSpeed::ALL.into_iter().find(|s| s.key() == key)
    }
}

/// Monotonic time source in ns since an epoch.
pub trait Clock: Send + Sync {
    fn now_ns(&self) -> u64;
}

/// `Instant`-based clock relative to its creation.
#[derive(Clone, Copy, Debug)]
pub struct MonotonicClock {
    epoch: Instant,
}

impl MonotonicClock {
    pub fn new() -> Self {
        MonotonicClock { epoch: Instant::now() }
    }
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for MonotonicClock {
    fn now_ns(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// A clock moved by hand (tests). Clones share the same time.
#[derive(Clone, Debug, Default)]
pub struct ManualClock {
    now: Arc<AtomicU64>,
}

impl ManualClock {
    pub fn new(start_ns: u64) -> Self {
        ManualClock {
            now: Arc::new(AtomicU64::new(start_ns)),
        }
    }

    pub fn set(&self, ns: u64) {
        self.now.store(ns, Ordering::SeqCst);
    }

    pub fn advance(&self, ns: u64) {
        self.now.fetch_add(ns, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ns(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
}

/// Called on the sampler thread after a frame is published or a process-action reply is sent.
pub type WakeFn = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct EngineConfig {
    pub speed: UpdateSpeed,
    /// History retention span; default 10 minutes.
    pub retention_ns: u64,
    pub derive: DeriveOptions,
    pub clock: Arc<dyn Clock>,
    pub wake: Option<WakeFn>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            speed: UpdateSpeed::default(),
            retention_ns: DEFAULT_RETENTION_NS,
            derive: DeriveOptions::default(),
            clock: Arc::new(MonotonicClock::new()),
            wake: None,
        }
    }
}

/// Commands from the UI to the sampler.
///
/// Equality ignores the `reply` channel of [`Command::ProcessAction`].
#[derive(Clone, Debug)]
pub enum Command {
    /// Changes the speed and samples at once (unless the new speed is paused).
    SetSpeed(UpdateSpeed),
    /// Samples at once.
    Refresh,
    SetDeriveOptions(DeriveOptions),
    SetRetention(u64),
    Shutdown,
    /// Runs [`Provider::process_action`] between ticks, sends the result on `reply`, then samples at
    /// once so the table shows the effect. A panic in the provider is replied as `error`.
    ProcessAction {
        key: ProcKey,
        action: ProcessAction,
        reply: Sender<Result<(), State>>,
    },
}

impl PartialEq for Command {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Command::SetSpeed(a), Command::SetSpeed(b)) => a == b,
            (Command::Refresh, Command::Refresh) | (Command::Shutdown, Command::Shutdown) => true,
            (Command::SetDeriveOptions(a), Command::SetDeriveOptions(b)) => a == b,
            (Command::SetRetention(a), Command::SetRetention(b)) => a == b,
            (
                Command::ProcessAction {
                    key: p1, action: a1, ..
                },
                Command::ProcessAction {
                    key: p2, action: a2, ..
                },
            ) => p1 == p2 && a1 == a2,
            _ => false,
        }
    }
}

/// One published tick.
#[derive(Clone, Debug)]
pub struct Frame {
    pub snapshot: Arc<Snapshot>,
    pub derived: Arc<Derived>,
}

/// Shared read access to the history store; the sampler appends before each frame is sent.
#[derive(Clone, Debug)]
pub struct HistoryHandle {
    inner: Arc<RwLock<History>>,
}

impl HistoryHandle {
    /// Read lock; hold it briefly (the sampler waits for it to append).
    pub fn read(&self) -> RwLockReadGuard<'_, History> {
        self.inner.read().unwrap_or_else(|p| p.into_inner())
    }
}

/// Handle owned by the UI thread. Dropping it shuts the sampler down and joins it.
///
/// Frames are held in a latest-value slot (a one-frame channel plus one overflow slot), so a stalled
/// consumer never makes memory grow; reads always return the newest frame not yet taken.
pub struct Engine {
    commands: Sender<Command>,
    frames: Receiver<Frame>,
    latest: Arc<Mutex<Option<Frame>>>,
    history: HistoryHandle,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    /// Starts the sampler thread. It samples once at start unless the speed is paused.
    pub fn start(provider: Box<dyn Provider>, config: EngineConfig) -> std::io::Result<Engine> {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (frame_tx, frame_rx) = mpsc::sync_channel(1);
        let latest = Arc::new(Mutex::new(None));
        let history = Arc::new(RwLock::new(History::new(config.retention_ns)));
        let cancel = Arc::new(AtomicBool::new(false));
        let sampler = Sampler {
            provider,
            clock: Arc::clone(&config.clock),
            speed: config.speed,
            deriver: Deriver::new(config.derive),
            history: Arc::clone(&history),
            commands: cmd_rx,
            frames: frame_tx,
            latest: Arc::clone(&latest),
            cancel: Arc::clone(&cancel),
            generation: 0,
            wake: config.wake,
        };
        let thread = thread::Builder::new()
            .name("loadout-sampler".into())
            .spawn(move || sampler.run())?;
        Ok(Engine {
            commands: cmd_tx,
            frames: frame_rx,
            latest,
            history: HistoryHandle { inner: history },
            cancel,
            thread: Some(thread),
        })
    }

    /// Sends a command; false when the sampler has stopped.
    pub fn send(&self, command: Command) -> bool {
        if command == Command::Shutdown {
            self.cancel.store(true, Ordering::SeqCst);
        }
        self.commands.send(command).is_ok()
    }

    pub fn set_speed(&self, speed: UpdateSpeed) -> bool {
        self.send(Command::SetSpeed(speed))
    }

    pub fn refresh(&self) -> bool {
        self.send(Command::Refresh)
    }

    /// Queues a process action for the sampler thread; poll the returned receiver for the result.
    /// If the sampler has stopped, the receiver yields `Err(State::Unavailable)` at once.
    pub fn process_action(&self, key: ProcKey, action: ProcessAction) -> Receiver<Result<(), State>> {
        let (reply, rx) = mpsc::channel();
        let fallback = reply.clone();
        if !self.send(Command::ProcessAction { key, action, reply }) {
            let _ = fallback.send(Err(State::Unavailable));
        }
        rx
    }

    /// Newest frame not yet taken, without blocking.
    pub fn try_recv(&self) -> Option<Frame> {
        // the slot lock makes channel + slot one atomic read against `Sampler::publish`
        let mut slot = lock_slot(&self.latest);
        let queued = self.frames.try_recv().ok();
        newest(queued, slot.take())
    }

    /// Blocks up to `timeout` for a frame, then returns the newest one available.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<Frame> {
        if let Some(frame) = self.try_recv() {
            return Some(frame);
        }
        let queued = self.frames.recv_timeout(timeout).ok();
        let mut slot = lock_slot(&self.latest);
        let queued = newest(queued, self.frames.try_recv().ok());
        newest(queued, slot.take())
    }

    pub fn history(&self) -> &HistoryHandle {
        &self.history
    }

    /// Cancels any running tick, stops the sampler and joins it.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        self.send(Command::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Sampler {
    provider: Box<dyn Provider>,
    clock: Arc<dyn Clock>,
    speed: UpdateSpeed,
    deriver: Deriver,
    history: Arc<RwLock<History>>,
    commands: Receiver<Command>,
    frames: SyncSender<Frame>,
    latest: Arc<Mutex<Option<Frame>>>,
    cancel: Arc<AtomicBool>,
    generation: u64,
    wake: Option<WakeFn>,
}

enum Wake {
    Tick,
    Command(Command),
    Stop,
}

impl Sampler {
    fn run(mut self) {
        let mut deadline = (self.speed != UpdateSpeed::Paused).then(Instant::now);
        loop {
            let wake = match deadline {
                Some(d) => match self.commands.recv_timeout(d.saturating_duration_since(Instant::now())) {
                    Ok(c) => Wake::Command(c),
                    Err(RecvTimeoutError::Timeout) => Wake::Tick,
                    Err(RecvTimeoutError::Disconnected) => Wake::Stop,
                },
                None => self.commands.recv().map_or(Wake::Stop, Wake::Command),
            };
            let sample_now = match wake {
                Wake::Stop | Wake::Command(Command::Shutdown) => return,
                Wake::Tick => true,
                Wake::Command(Command::Refresh) => true,
                Wake::Command(Command::SetSpeed(speed)) => {
                    self.speed = speed;
                    speed != UpdateSpeed::Paused
                }
                Wake::Command(Command::SetDeriveOptions(opts)) => {
                    self.deriver.set_options(opts);
                    false
                }
                Wake::Command(Command::SetRetention(ns)) => {
                    if !self.with_history(|h| h.set_retention_ns(ns)) {
                        return;
                    }
                    false
                }
                Wake::Command(Command::ProcessAction { key, action, reply }) => {
                    let provider = &mut self.provider;
                    let result = panic::catch_unwind(AssertUnwindSafe(|| provider.process_action(key, action)))
                        .unwrap_or_else(|payload| {
                            Err(State::Error(format!(
                                "provider panicked: process_action: {}",
                                panic_text(&*payload)
                            )))
                        });
                    // the UI may have stopped waiting; that is not an error
                    let _ = reply.send(result);
                    self.notify();
                    true
                }
            };
            if sample_now {
                let started = Instant::now();
                if !self.tick() {
                    return;
                }
                deadline = self.speed.interval().map(|i| started + i);
            } else if deadline.is_some() != self.speed.interval().is_some() {
                deadline = self.speed.interval().map(|i| Instant::now() + i);
            }
            if self.cancelled() {
                return;
            }
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// One tick; returns false when cancelled.
    fn tick(&mut self) -> bool {
        let cancel = Arc::clone(&self.cancel);
        // one failing (panicking) call never stops the sampler; it becomes `error` for that call
        macro_rules! call {
            ($name:literal, $call:expr, $on_panic:expr) => {{
                let v = match panic::catch_unwind(AssertUnwindSafe(|| $call)) {
                    Ok(v) => v,
                    Err(payload) => $on_panic(format!("provider panicked: {}: {}", $name, panic_text(&*payload))),
                };
                if cancel.load(Ordering::SeqCst) {
                    return false;
                }
                v
            }};
            ($name:literal, $call:expr) => {
                call!($name, $call, |text: String| Value::error(text))
            };
        }
        // stamped before the first counter read so Δt does not jitter with the tick's duration
        let timestamp_ns = self.clock.now_ns();
        let p = &mut self.provider;
        call!("begin_tick", p.begin_tick(), |_| ());
        let raw = RawSample {
            cpu_times: call!("cpu_times", p.cpu_times()),
            cpu_static: call!("cpu_static", p.cpu_static()),
            load: call!("load", p.load()),
            memory: call!("memory", p.memory()),
            processes: call!("processes", p.processes()),
            disks: call!("disks", p.disks()),
            volumes: call!("volumes", p.volumes()),
            net_ifs: call!("net_ifs", p.net_ifs()),
            system: call!("system", p.system()),
            cpu_clock: call!("cpu_clock", p.cpu_clock()),
            mem_hw: call!("mem_hw", p.mem_hw()),
            gpus: call!("gpus", p.gpus()),
            npus: call!("npus", p.npus()),
            sensors: call!("sensors", p.sensors()),
            power: call!("power", p.power()),
            pressure_inputs: call!("pressure_inputs", p.pressure_inputs()),
            disk_health: call!("disk_health", p.disk_health()),
            wifi: call!("wifi", p.wifi()),
            process_network: call!("process_network", p.process_network()),
            health: call!("provider_health", p.provider_health(), |text: String| {
                vec![HealthRecord {
                    provider: "provider_health".into(),
                    state: State::Error(text.clone()),
                    native_error: Some(text),
                    ..HealthRecord::default()
                }]
            }),
        };
        self.generation += 1;
        let snapshot = Arc::new(Snapshot::from_raw(self.generation, timestamp_ns, raw));
        let derived = self.deriver.update_shared(&snapshot);
        let values = derived.history_values();
        if !self.with_history(|h| h.record(timestamp_ns, values)) {
            return false;
        }
        self.publish(Frame { snapshot, derived });
        true
    }

    /// Runs `f` under the history write lock. Uses `try_write` with cancel checks, so a reader that
    /// holds the lock during `Engine::drop` cannot deadlock; returns false when cancelled.
    fn with_history(&self, f: impl FnOnce(&mut History)) -> bool {
        loop {
            match self.history.try_write() {
                Ok(mut h) => {
                    f(&mut h);
                    return true;
                }
                Err(TryLockError::Poisoned(p)) => {
                    f(&mut p.into_inner());
                    return true;
                }
                Err(TryLockError::WouldBlock) => {
                    if self.cancelled() {
                        return false;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    /// Hands the frame to the consumer: into the one-frame channel if it is empty (waking a blocked
    /// reader), else into the overflow slot, replacing an older frame.
    fn publish(&self, frame: Frame) {
        let mut slot = lock_slot(&self.latest);
        match self.frames.try_send(frame) {
            // the channel now holds the newest; an older slot frame is obsolete
            Ok(()) => *slot = None,
            Err(TrySendError::Full(frame)) => *slot = Some(frame),
            // a closed receiver is not fatal: the engine handle may still send commands
            Err(TrySendError::Disconnected(_)) => {}
        }
        drop(slot);
        self.notify();
    }

    fn notify(&self) {
        if let Some(wake) = &self.wake {
            wake();
        }
    }
}

fn lock_slot(slot: &Mutex<Option<Frame>>) -> MutexGuard<'_, Option<Frame>> {
    slot.lock().unwrap_or_else(|p| p.into_inner())
}

fn newest(a: Option<Frame>, b: Option<Frame>) -> Option<Frame> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.snapshot.generation > a.snapshot.generation {
            b
        } else {
            a
        }),
        (a, b) => a.or(b),
    }
}

fn panic_text(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arith::NS_PER_SEC;
    use crate::provider::FakeProvider;
    use crate::raw::{CpuStatic, CpuTime, CpuTimes, Memory};
    use crate::value::{State, Value};

    const WAIT: Duration = Duration::from_secs(10);

    fn sample(busy: u64, total: u64) -> RawSample {
        RawSample {
            cpu_times: Value::ok(CpuTimes {
                per_cpu: vec![Value::ok(CpuTime { busy, kernel: 0, total })],
                aggregate: Value::not_supported(),
            }),
            cpu_static: Value::ok(CpuStatic {
                logical_count: Value::ok(1),
                ..CpuStatic::default()
            }),
            memory: Value::ok(Memory {
                total: Value::ok(100),
                available: Value::ok(40),
                ..Memory::default()
            }),
            ..RawSample::default()
        }
    }

    fn paused(clock: &ManualClock) -> EngineConfig {
        EngineConfig {
            speed: UpdateSpeed::Paused,
            clock: Arc::new(clock.clone()),
            ..EngineConfig::default()
        }
    }

    #[test]
    fn speed_table() {
        assert_eq!(UpdateSpeed::default(), UpdateSpeed::Medium);
        assert_eq!(UpdateSpeed::High.interval(), Some(Duration::from_millis(250)));
        assert_eq!(UpdateSpeed::Slow.interval(), Some(Duration::from_millis(2000)));
        assert_eq!(UpdateSpeed::Paused.interval(), None);
        assert_eq!(UpdateSpeed::Paused.graph_interval(), Duration::from_millis(1000));
        assert_eq!(UpdateSpeed::High.label(), "Fast");
        assert_eq!(UpdateSpeed::Medium.label(), "High");
        assert_eq!(UpdateSpeed::from_key("medium"), Some(UpdateSpeed::Medium));
        assert_eq!(UpdateSpeed::from_key("turbo"), None);
    }

    #[test]
    fn refresh_drives_ticks_deterministically() {
        let clock = ManualClock::new(NS_PER_SEC);
        let provider = FakeProvider::new([sample(0, 0), sample(25, 100)]);
        let engine = Engine::start(Box::new(provider), paused(&clock)).unwrap();
        assert!(engine.try_recv().is_none());

        assert!(engine.refresh());
        let f1 = engine.recv_timeout(WAIT).expect("frame 1");
        assert_eq!(f1.snapshot.generation, 1);
        assert_eq!(f1.snapshot.timestamp_ns, NS_PER_SEC);
        assert_eq!(f1.derived.cpu.total.utilisation.state, State::NoBaseline);
        assert_eq!(f1.derived.memory.used_pct, Value::ok(60.0));

        clock.advance(NS_PER_SEC);
        assert!(engine.refresh());
        let f2 = engine.recv_timeout(WAIT).expect("frame 2");
        assert_eq!(f2.snapshot.generation, 2);
        assert_eq!(f2.derived.cpu.total.utilisation, Value::ok(25.0));

        let h = engine.history().read();
        let s = h.get("cpu.total.utilisation").expect("series");
        assert_eq!(s.len(), 2);
        assert!(!s.points()[0].has_value);
        assert_eq!(s.points()[1].value, 25.0);
        drop(h);
        engine.shutdown();
    }

    #[test]
    fn options_and_retention_commands_do_not_tick() {
        let clock = ManualClock::new(1);
        let engine = Engine::start(Box::new(FakeProvider::new([sample(0, 0)])), paused(&clock)).unwrap();
        engine.send(Command::SetDeriveOptions(DeriveOptions::default()));
        engine.send(Command::SetRetention(NS_PER_SEC));
        engine.send(Command::SetSpeed(UpdateSpeed::Paused));
        // the refresh is queued after the others, so its frame is the first one
        engine.refresh();
        let f = engine.recv_timeout(WAIT).expect("frame");
        assert_eq!(f.snapshot.generation, 1);
        assert_eq!(engine.history().read().retention_ns(), NS_PER_SEC);
    }

    /// Blocks inside `memory()` until released, so shutdown lands mid-tick.
    struct Gate {
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    }

    impl Provider for Gate {
        fn memory(&mut self) -> Value<Memory> {
            let _ = self.entered.send(());
            let _ = self.release.recv();
            Value::not_supported()
        }
    }

    #[test]
    fn shutdown_cancels_running_tick() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let clock = ManualClock::new(1);
        let engine = Engine::start(
            Box::new(Gate {
                entered: entered_tx,
                release: release_rx,
            }),
            paused(&clock),
        )
        .unwrap();
        engine.refresh();
        entered_rx.recv_timeout(WAIT).expect("tick started");
        engine.cancel.store(true, Ordering::SeqCst);
        release_tx.send(()).unwrap();
        // the sampler exits without publishing; the frame channel disconnects
        assert!(matches!(
            engine.frames.recv_timeout(WAIT),
            Err(RecvTimeoutError::Disconnected)
        ));
        engine.shutdown();
    }

    #[test]
    fn timed_speed_samples_at_start() {
        let clock = ManualClock::new(5);
        let config = EngineConfig {
            speed: UpdateSpeed::Slow,
            clock: Arc::new(clock),
            ..EngineConfig::default()
        };
        let engine = Engine::start(Box::new(FakeProvider::new([sample(0, 0)])), config).unwrap();
        let f = engine.recv_timeout(WAIT).expect("initial frame");
        assert_eq!(f.snapshot.generation, 1);
        engine.set_speed(UpdateSpeed::Paused);
        engine.shutdown();
    }

    /// Signals the test at each `begin_tick` and `provider_health`; can block a given tick, advance a
    /// clock inside the tick, or panic in `memory()`.
    struct Probe {
        tick: u64,
        began: mpsc::Sender<u64>,
        finished: Option<mpsc::Sender<u64>>,
        block_tick: Option<(u64, mpsc::Receiver<()>)>,
        clock: Option<ManualClock>,
        panic_memory: bool,
    }

    impl Probe {
        fn new(began: mpsc::Sender<u64>) -> Self {
            Probe {
                tick: 0,
                began,
                finished: None,
                block_tick: None,
                clock: None,
                panic_memory: false,
            }
        }
    }

    impl Provider for Probe {
        fn begin_tick(&mut self) {
            self.tick += 1;
            let _ = self.began.send(self.tick);
            if let Some((n, release)) = &self.block_tick
                && *n == self.tick
            {
                let _ = release.recv();
            }
            if let Some(c) = &self.clock {
                c.advance(NS_PER_SEC);
            }
        }
        fn memory(&mut self) -> Value<Memory> {
            if self.panic_memory {
                panic!("boom");
            }
            Value::ok(Memory {
                total: Value::ok(100),
                available: Value::ok(50),
                ..Memory::default()
            })
        }
        fn provider_health(&mut self) -> Vec<HealthRecord> {
            if let Some(f) = &self.finished {
                let _ = f.send(self.tick);
            }
            Vec::new()
        }
    }

    #[test]
    fn frame_slot_keeps_only_newest() {
        let (began_tx, began_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mut probe = Probe::new(began_tx);
        probe.block_tick = Some((4, release_rx));
        let clock = ManualClock::new(1);
        let engine = Engine::start(Box::new(probe), paused(&clock)).unwrap();
        for _ in 0..4 {
            clock.advance(1);
            engine.refresh();
        }
        // tick 4 starting means ticks 1..3 have all been published; tick 4 is held
        for want in 1..=4 {
            assert_eq!(began_rx.recv_timeout(WAIT).expect("tick"), want);
        }
        let f = engine.try_recv().expect("newest frame");
        assert_eq!(f.snapshot.generation, 3);
        assert!(engine.try_recv().is_none(), "older frames were dropped");
        release_tx.send(()).unwrap();
        assert_eq!(engine.recv_timeout(WAIT).expect("frame 4").snapshot.generation, 4);
        engine.shutdown();
    }

    #[test]
    fn timestamp_taken_at_tick_start() {
        let (began_tx, _began_rx) = mpsc::channel();
        let clock = ManualClock::new(7 * NS_PER_SEC);
        let mut probe = Probe::new(began_tx);
        probe.clock = Some(clock.clone());
        let engine = Engine::start(Box::new(probe), paused(&clock)).unwrap();
        engine.refresh();
        let f = engine.recv_timeout(WAIT).expect("frame");
        // the provider advanced the clock during the tick; the stamp predates it
        assert_eq!(f.snapshot.timestamp_ns, 7 * NS_PER_SEC);
        assert_eq!(clock.now_ns(), 8 * NS_PER_SEC);
        engine.shutdown();
    }

    #[test]
    fn provider_panic_becomes_error_state() {
        let (began_tx, _began_rx) = mpsc::channel();
        let mut probe = Probe::new(began_tx);
        probe.panic_memory = true;
        let clock = ManualClock::new(1);
        let engine = Engine::start(Box::new(probe), paused(&clock)).unwrap();
        engine.refresh();
        let f = engine.recv_timeout(WAIT).expect("frame despite panic");
        match &f.snapshot.memory.state {
            State::Error(text) => assert!(text.starts_with("provider panicked: memory: boom"), "{text}"),
            other => panic!("unexpected state {other:?}"),
        }
        assert_eq!(f.snapshot.cpu_times.state, State::NotSupported);
        // the sampler is still alive
        clock.advance(1);
        engine.refresh();
        assert_eq!(engine.recv_timeout(WAIT).expect("second frame").snapshot.generation, 2);
        engine.shutdown();
    }

    #[test]
    fn process_action_runs_on_sampler_and_refreshes() {
        let clock = ManualClock::new(1);
        let provider = FakeProvider::new([sample(0, 0)]);
        let handle = provider.handle();
        handle.push_action_result(Ok(()));
        handle.push_action_result(Err(State::AccessDenied));
        let engine = Engine::start(Box::new(provider), paused(&clock)).unwrap();

        let (k42, k7) = (
            ProcKey {
                pid: 42,
                start_time: 420,
            },
            ProcKey { pid: 7, start_time: 70 },
        );
        let rx = engine.process_action(k42, ProcessAction::Terminate);
        assert_eq!(rx.recv_timeout(WAIT).expect("reply"), Ok(()));
        // the action triggers a sample at once, even while paused
        assert_eq!(engine.recv_timeout(WAIT).expect("refresh frame").snapshot.generation, 1);

        clock.advance(1);
        let rx = engine.process_action(k7, ProcessAction::Kill);
        assert_eq!(rx.recv_timeout(WAIT).expect("reply"), Err(State::AccessDenied));
        assert_eq!(engine.recv_timeout(WAIT).expect("refresh frame").snapshot.generation, 2);

        assert_eq!(
            handle.action_calls(),
            vec![(k42, ProcessAction::Terminate), (k7, ProcessAction::Kill)]
        );
        engine.shutdown();
    }

    struct PanicAction;

    impl Provider for PanicAction {
        fn process_action(&mut self, _key: ProcKey, _action: ProcessAction) -> Result<(), State> {
            panic!("nope");
        }
    }

    #[test]
    fn process_action_panic_is_replied_as_error() {
        let clock = ManualClock::new(1);
        let engine = Engine::start(Box::new(PanicAction), paused(&clock)).unwrap();
        let rx = engine.process_action(ProcKey { pid: 1, start_time: 1 }, ProcessAction::Suspend);
        match rx.recv_timeout(WAIT).expect("reply") {
            Err(State::Error(text)) => assert!(text.contains("process_action: nope"), "{text}"),
            other => panic!("unexpected {other:?}"),
        }
        // sampler survived and refreshed
        assert_eq!(engine.recv_timeout(WAIT).expect("frame").snapshot.generation, 1);
        engine.shutdown();
    }

    #[test]
    fn process_action_after_shutdown_replies_unavailable() {
        let clock = ManualClock::new(1);
        let engine = Engine::start(Box::new(crate::provider::NullProvider), paused(&clock)).unwrap();
        engine.send(Command::Shutdown);
        // wait for the sampler to exit: the frame channel disconnects
        while engine.frames.recv_timeout(WAIT).is_ok() {}
        let rx = engine.process_action(ProcKey { pid: 1, start_time: 1 }, ProcessAction::Resume);
        assert_eq!(rx.recv_timeout(WAIT).expect("reply"), Err(State::Unavailable));
    }

    fn waking(clock: &ManualClock) -> (EngineConfig, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let config = EngineConfig {
            wake: Some(Arc::new(move || {
                let _ = tx.send(());
            })),
            ..paused(clock)
        };
        (config, rx)
    }

    #[test]
    fn wake_called_after_frame_published() {
        let clock = ManualClock::new(1);
        let (config, woke) = waking(&clock);
        let engine = Engine::start(Box::new(FakeProvider::new([sample(0, 0)])), config).unwrap();
        assert!(woke.try_recv().is_err());
        engine.refresh();
        woke.recv_timeout(WAIT).expect("wake");
        // the frame is already there when the wake runs
        assert_eq!(engine.try_recv().expect("frame").snapshot.generation, 1);
        engine.shutdown();
        assert!(woke.try_recv().is_err(), "one wake per frame");
    }

    #[test]
    fn wake_called_after_action_reply() {
        let clock = ManualClock::new(1);
        let (config, woke) = waking(&clock);
        let provider = FakeProvider::new([sample(0, 0)]);
        provider.handle().push_action_result(Err(State::AccessDenied));
        let engine = Engine::start(Box::new(provider), config).unwrap();
        let rx = engine.process_action(ProcKey { pid: 3, start_time: 30 }, ProcessAction::Kill);
        woke.recv_timeout(WAIT).expect("reply wake");
        // the reply is already sent when its wake runs
        assert_eq!(rx.try_recv(), Ok(Err(State::AccessDenied)));
        // the refresh after the action wakes again for its frame
        woke.recv_timeout(WAIT).expect("frame wake");
        assert_eq!(engine.try_recv().expect("frame").snapshot.generation, 1);
        engine.shutdown();
    }

    #[test]
    fn drop_with_history_read_guard_held_does_not_deadlock() {
        let (began_tx, _began_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let mut probe = Probe::new(began_tx);
        probe.finished = Some(finished_tx);
        let clock = ManualClock::new(1);
        let engine = Engine::start(Box::new(probe), paused(&clock)).unwrap();
        let history = engine.history().clone();
        let guard = history.read();
        engine.refresh();
        // the sampler finished its provider calls and now waits for the history write lock
        finished_rx.recv_timeout(WAIT).expect("tick reached history");
        drop(engine);
        drop(guard);
    }
}
