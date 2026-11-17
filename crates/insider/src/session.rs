//! Front-end independent engine plumbing: starts the sampler for an [`App`], forwards its commands
//! and process actions, and feeds frames, action results and graph-clock ticks back into it.

use std::io;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, RwLockReadGuard};
use std::time::{Duration, Instant};

use insider_core::engine::{Clock, MonotonicClock, WakeFn};
use insider_core::processes::ProcKey;
use insider_core::raw::ProcessAction;
use insider_core::{Engine, EngineConfig, History, State};

use crate::app::{App, action_notice, derive_options};

/// Pending reply of `Engine::process_action`.
type ActionReply = Receiver<Result<(), State>>;

pub struct Session {
    engine: Engine,
    clock: Arc<MonotonicClock>,
    replies: Vec<(ProcKey, ProcessAction, ActionReply)>,
    next_tick: Option<Instant>,
}

impl Session {
    /// Starts the engine with the default provider. `wake` runs on the sampler thread whenever a
    /// frame or an action result is ready; the front end should then call [`Session::pump`].
    pub fn start(app: &App, wake: WakeFn) -> io::Result<Session> {
        let clock = Arc::new(MonotonicClock::new());
        let config = EngineConfig {
            speed: app.settings.update_speed,
            derive: derive_options(&app.settings),
            clock: clock.clone(),
            wake: Some(wake),
            ..EngineConfig::default()
        };
        let engine = Engine::start(insider_providers::default_provider(), config)?;
        Ok(Session {
            engine,
            clock,
            replies: Vec::new(),
            next_tick: None,
        })
    }

    /// Sends the app's queued commands and process actions, then takes finished action results and
    /// the newest frame. Returns true when the app needs a redraw.
    pub fn pump(&mut self, app: &mut App) -> bool {
        let mut dirty = false;
        for cmd in std::mem::take(&mut app.commands) {
            self.engine.send(cmd);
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
