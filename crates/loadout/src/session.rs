//! Front-end independent engine plumbing: starts the sampler for an [`App`], forwards its commands
//! and process actions, and feeds frames, action results and graph-clock ticks back into it.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, RwLockReadGuard};
use std::time::{Duration, Instant};

use loadout_core::engine::{Clock, MonotonicClock, WakeFn};
use loadout_core::processes::ProcKey;
use loadout_core::raw::ProcessAction;
use loadout_core::{Engine, EngineConfig, Frame, History, State};

use crate::app::{App, action_notice, derive_options};
use crate::demo::{self, Demo, DemoClock};

/// Pending reply of `Engine::process_action`.
type ActionReply = Receiver<Result<(), State>>;

pub struct Session {
    engine: Engine,
    clock: Arc<dyn Clock>,
    demo: Option<Demo>,
    /// the last prefilled demo frame, handed to the app on the first pump
    pending: Option<Frame>,
    replies: Vec<(ProcKey, ProcessAction, ActionReply)>,
    next_tick: Option<Instant>,
}

impl Session {
    /// Starts the engine with the default provider, or the made-up one under `--demo`
    /// ([`crate::demo`]). `wake` runs on the sampler thread whenever a frame or an action result is
    /// ready; the front end should then call [`Session::pump`].
    pub fn start(app: &App, wake: WakeFn) -> io::Result<Session> {
        if let Some(mode) = demo::mode() {
            return Self::start_demo(app, wake, mode);
        }
        let clock = Arc::new(MonotonicClock::new());
        let config = EngineConfig {
            speed: app.speed(),
            derive: derive_options(&app.settings),
            clock: clock.clone(),
            wake: Some(wake),
            ..EngineConfig::default()
        };
        let engine = Engine::start(loadout_providers::default_provider(), config)?;
        Ok(Session {
            engine,
            clock,
            demo: None,
            pending: None,
            replies: Vec::new(),
            next_tick: None,
        })
    }

    /// The demo engine: prefilled, then held ([`Demo::Still`]) or sampling on ([`Demo::Live`]).
    /// Wakes are held back during the prefill, which the caller is not looping for yet.
    fn start_demo(app: &App, wake: WakeFn, mode: Demo) -> io::Result<Session> {
        let clock = Arc::new(DemoClock::default());
        let awake = Arc::new(AtomicBool::new(false));
        let gate = awake.clone();
        let config = EngineConfig {
            speed: app.speed(),
            derive: derive_options(&app.settings),
            wake: Some(Arc::new(move || {
                if gate.load(Ordering::SeqCst) {
                    wake();
                }
            })),
            ..EngineConfig::default()
        };
        let (engine, last) = demo::start(config, &clock, demo::PREFILL)?;
        awake.store(true, Ordering::SeqCst);
        if mode == Demo::Live && app.speed() != loadout_core::UpdateSpeed::Paused {
            demo::go_live(&engine, &clock, demo::PREFILL, app.speed());
        }
        Ok(Session {
            engine,
            clock,
            demo: Some(mode),
            pending: Some(last),
            replies: Vec::new(),
            next_tick: None,
        })
    }

    /// Sends the app's queued commands and process actions, then takes finished action results and
    /// the newest frame. Returns true when the app needs a redraw.
    pub fn pump(&mut self, app: &mut App) -> bool {
        let mut dirty = false;
        if let Some(frame) = self.pending.take() {
            dirty |= app.on_frame(frame);
        }
        for cmd in std::mem::take(&mut app.commands) {
            match self.demo {
                Some(mode) => {
                    if let Some(cmd) = demo::filter(mode, cmd) {
                        self.engine.send(cmd);
                    }
                }
                None => {
                    self.engine.send(cmd);
                }
            }
        }
        for (key, action) in std::mem::take(&mut app.process_actions) {
            self.replies
                .push((key, action, self.engine.process_action(key, action)));
        }
        self.replies.retain(|(key, action, rx)| match rx.try_recv() {
            Ok(result) => {
                app.notice = Some(action_notice(*key, *action, &result));
                dirty = true;
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => false,
        });
        if let Some(frame) = self.engine.try_recv() {
            dirty |= app.on_frame(frame);
        }
        dirty
    }

    /// When the graph clock wants its next tick, `None` while it is stopped.
    pub fn tick_deadline(&mut self, app: &App) -> Option<Instant> {
        let now = Instant::now();
        self.next_tick = match (app.clock.is_running(), app.clock.tick_interval_ms()) {
            (true, Some(ms)) => Some(self.next_tick.unwrap_or(now + Duration::from_secs_f64(ms / 1000.0))),
            _ => None,
        };
        self.next_tick
    }

    /// Ticks the graph clock once its deadline has passed; returns true when it needs a redraw.
    pub fn tick(&mut self, app: &mut App) -> bool {
        match self.next_tick {
            Some(t) if Instant::now() >= t => {
                self.next_tick = None;
                app.clock.tick(self.now_ns())
            }
            _ => false,
        }
    }

    /// Ticks the graph clock at a vsync-paced frame shown at engine time `ns`, whatever its deadline;
    /// returns true when it needs a redraw.
    pub fn tick_at_frame(&mut self, app: &mut App, ns: u64) -> bool {
        self.next_tick = None;
        app.clock.tick(ns)
    }

    /// Read access to the history for a draw; hold it briefly.
    pub fn history(&self) -> RwLockReadGuard<'_, History> {
        self.engine.history().read()
    }

    /// The engine clock, for `App::now_ns` before a draw.
    pub fn now_ns(&self) -> u64 {
        self.clock.now_ns()
    }

    pub fn shutdown(self) {
        self.engine.shutdown();
    }
}
