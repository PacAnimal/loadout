//! Value states: every reading is a number plus one state.
//!

use std::fmt;

/// The state attached to every value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum State {
    /// Valid number.
    #[default]
    Ok,
    /// First sample or counter reset; a delta cannot be formed yet (shown `—`).
    NoBaseline,
    /// Last-known value republished (shown value + ` (stale)`).
    Stale,
    /// The OS refused the read.
    AccessDenied,
    /// Read failed, or the result was implausible / not finite.
    Unavailable,
    /// This machine or OS does not offer the source; permanent for the run.
    NotSupported,
    /// The field has no meaning on this platform.
    NotApplicable,
    /// Unexpected failure of a running collector; carries the OS error text.
    Error(String),
}

impl State {
    pub fn is_ok(&self) -> bool {
        matches!(self, State::Ok)
    }

    /// `ok` or `stale`: the value field holds a number worth showing.
    pub fn has_value(&self) -> bool {
        matches!(self, State::Ok | State::Stale)
    }

    /// Severity used to pick the "worst member state" of a combined row; higher is worse.
    /// ordering of non-`ok` states is our choice.
    pub fn severity(&self) -> u8 {
        match self {
            State::Ok => 0,
            State::Stale => 1,
            State::NoBaseline => 2,
            State::NotApplicable => 3,
            State::NotSupported => 4,
            State::Unavailable => 5,
            State::AccessDenied => 6,
            State::Error(_) => 7,
        }
    }

    /// The worse of two states by [`State::severity`]; ties keep `self`.
    pub fn worst(self, other: State) -> State {
        if other.severity() > self.severity() {
            other
        } else {
            self
        }
    }

    /// Stable lower-case name (`no_baseline`, `access_denied`, …).
    pub fn name(&self) -> &'static str {
        match self {
            State::Ok => "ok",
            State::NoBaseline => "no_baseline",
            State::Stale => "stale",
            State::AccessDenied => "access_denied",
            State::Unavailable => "unavailable",
            State::NotSupported => "not_supported",
            State::NotApplicable => "not_applicable",
            State::Error(_) => "error",
        }
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            State::Error(text) => write!(f, "error: {text}"),
            other => f.write_str(other.name()),
        }
    }
}

/// A number (or other payload) plus its [`State`].
///
/// The payload is meaningful only when the state [`has_value`](State::has_value); otherwise it holds
/// `T::default()` for constructors that need one. `Value::default()` is `not_supported`, so a record
/// built with `..Default::default()` claims nothing it did not read.
#[derive(Clone, Debug, PartialEq)]
pub struct Value<T> {
    pub value: T,
    pub state: State,
}

impl<T: Default> Default for Value<T> {
    fn default() -> Self {
        Value::not_supported()
    }
}

impl<T> Value<T> {
    pub fn new(value: T, state: State) -> Self {
        Value { value, state }
    }

    pub fn ok(value: T) -> Self {
        Value {
            value,
            state: State::Ok,
        }
    }

    pub fn stale(value: T) -> Self {
        Value {
            value,
            state: State::Stale,
        }
    }

    pub fn is_ok(&self) -> bool {
        self.state.is_ok()
    }

    /// `ok` or `stale`.
    pub fn has_value(&self) -> bool {
        self.state.has_value()
    }

    /// The payload when `ok`.
    pub fn get_ref(&self) -> Option<&T> {
        self.is_ok().then_some(&self.value)
    }

    /// The payload when `ok` or `stale`.
    pub fn shown_ref(&self) -> Option<&T> {
        self.has_value().then_some(&self.value)
    }

    pub fn as_ref(&self) -> Value<&T> {
        Value {
            value: &self.value,
            state: self.state.clone(),
        }
    }

    /// Maps the payload, keeping the state.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Value<U> {
        Value {
            value: f(self.value),
            state: self.state,
        }
    }

    /// Same state, the payload re-marked `stale` if it was `ok`.
    pub fn into_stale(self) -> Self {
        let state = if self.state.is_ok() { State::Stale } else { self.state };
        Value {
            value: self.value,
            state,
        }
    }
}

impl<T: Default> Value<T> {
    /// A value with no number: `T::default()` plus the given state.
    pub fn with_state(state: State) -> Self {
        Value {
            value: T::default(),
            state,
        }
    }

    pub fn no_baseline() -> Self {
        Self::with_state(State::NoBaseline)
    }

    pub fn unavailable() -> Self {
        Self::with_state(State::Unavailable)
    }

    pub fn not_supported() -> Self {
        Self::with_state(State::NotSupported)
    }

    pub fn not_applicable() -> Self {
        Self::with_state(State::NotApplicable)
    }

    pub fn access_denied() -> Self {
        Self::with_state(State::AccessDenied)
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self::with_state(State::Error(text.into()))
    }

    /// `Ok(v)` → `ok`, `Err(state)` → that state.
    pub fn from_result(result: Result<T, State>) -> Self {
        match result {
            Ok(v) => Self::ok(v),
            Err(state) => Self::with_state(state),
        }
    }

    /// Maps an `ok`/`stale` payload; any other state passes through with `U::default()`.
    pub fn and_then<U: Default>(self, f: impl FnOnce(T) -> Value<U>) -> Value<U> {
        match self.state {
            State::Ok => f(self.value),
            State::Stale => f(self.value).into_stale(),
            state => Value::with_state(state),
        }
    }
}

impl<T: Clone> Value<T> {
    /// The payload when `ok`.
    pub fn get(&self) -> Option<T> {
        self.get_ref().cloned()
    }

    /// The payload when `ok` or `stale`.
    pub fn shown(&self) -> Option<T> {
        self.shown_ref().cloned()
    }

    /// The payload when `ok`, else `fallback`.
    pub fn get_or(&self, fallback: T) -> T {
        self.get().unwrap_or(fallback)
    }
}

impl<T> From<T> for Value<T> {
    fn from(value: T) -> Self {
        Value::ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ok_and_get() {
        let v = Value::ok(3.5);
        assert!(v.is_ok());
        assert_eq!(v.get(), Some(3.5));
        assert_eq!(v.shown(), Some(3.5));
    }

    #[test]
    fn non_ok_has_no_get() {
        let v: Value<f64> = Value::no_baseline();
        assert!(!v.is_ok());
        assert_eq!(v.get(), None);
        assert_eq!(v.state, State::NoBaseline);
    }

    #[test]
    fn stale_is_shown_but_not_ok() {
        let v = Value::stale(7u64);
        assert_eq!(v.get(), None);
        assert_eq!(v.shown(), Some(7));
        assert_eq!(Value::ok(1).into_stale().state, State::Stale);
        assert_eq!(Value::<u8>::unavailable().into_stale().state, State::Unavailable);
    }

    #[test]
    fn error_carries_text() {
        let v: Value<f64> = Value::error("EIO");
        assert_eq!(v.state, State::Error("EIO".into()));
        assert_eq!(v.state.to_string(), "error: EIO");
    }

    #[test]
    fn worst_state() {
        assert_eq!(State::Ok.worst(State::NoBaseline), State::NoBaseline);
        assert_eq!(State::AccessDenied.worst(State::Stale), State::AccessDenied);
    }

    #[test]
    fn and_then_propagates() {
        let v: Value<u64> = Value::access_denied();
        let out: Value<f64> = v.and_then(|x| Value::ok(x as f64));
        assert_eq!(out.state, State::AccessDenied);
        let out: Value<f64> = Value::stale(2u64).and_then(|x| Value::ok(x as f64 * 2.0));
        assert_eq!(out, Value::stale(4.0));
    }
}
