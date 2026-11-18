//! Platform-neutral core of loadout: value states, shared arithmetic, raw provider records, the
//! provider trait, snapshots, history, derived values, the process model and the sampling engine.
//! No OS calls.

pub mod arith;
pub mod derive;
pub mod engine;
pub mod history;
pub mod processes;
pub mod provider;
pub mod raw;
pub mod snapshot;
pub mod value;

pub use derive::{DeriveOptions, Derived, Deriver};
pub use engine::{Command, Engine, EngineConfig, Frame, UpdateSpeed};
pub use history::{History, Point, Series};
pub use provider::{FakeProvider, NullProvider, Provider, RawSample};
pub use snapshot::Snapshot;
pub use value::{State, Value};
