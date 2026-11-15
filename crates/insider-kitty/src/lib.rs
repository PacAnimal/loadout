//! Terminal layer for insider: capability detection, Kitty protocols, a raw input parser and fallbacks.

pub mod caps;
pub mod graphics;
pub mod input;
pub mod keyboard;
pub mod mouse;
pub mod term;
pub mod tty;

pub use caps::{Caps, Detected, Env, detect};
pub use input::{Event, KeyCode, KeyEvent, KeyKind, Modifiers, MouseButton, MouseEvent, MouseKind, Parser, Reply};
