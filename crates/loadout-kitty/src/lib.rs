//! Terminal layer for loadout: capability detection, Kitty protocols, a raw input parser and fallbacks.

pub mod caps;
pub mod graphics;
pub mod input;
pub mod keyboard;
pub mod mouse;
#[cfg(unix)]
pub mod signals;
pub mod term;
#[cfg(unix)]
pub mod tty;
pub mod zlib;

#[cfg(unix)]
pub use caps::detect;
pub use caps::{Caps, Detected, Env, WinSize};
pub use input::{Event, KeyCode, KeyEvent, KeyKind, Modifiers, MouseButton, MouseEvent, MouseKind, Parser, Reply};
