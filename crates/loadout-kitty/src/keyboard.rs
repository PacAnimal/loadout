//! Kitty progressive keyboard enhancement (`CSI > flags u`).

pub const DISAMBIGUATE: u8 = 1;
pub const REPORT_EVENT_TYPES: u8 = 2;
pub const REPORT_ALTERNATE_KEYS: u8 = 4;
pub const REPORT_ALL_KEYS_AS_ESCAPES: u8 = 8;
pub const REPORT_ASSOCIATED_TEXT: u8 = 16;

/// Flags the app pushes: everything as escapes with event types, alternates and associated text.
pub const DEFAULT_FLAGS: u8 =
    DISAMBIGUATE | REPORT_EVENT_TYPES | REPORT_ALTERNATE_KEYS | REPORT_ALL_KEYS_AS_ESCAPES | REPORT_ASSOCIATED_TEXT;

/// Pushes `flags` onto the terminal's keyboard mode stack.
pub fn push(flags: u8) -> String {
    format!("\x1b[>{flags}u")
}

/// Pops `n` entries off the keyboard mode stack.
pub fn pop(n: u16) -> String {
    format!("\x1b[<{n}u")
}

/// Replaces the current flags without touching the stack.
pub fn set(flags: u8) -> String {
    format!("\x1b[={flags};1u")
}

/// Asks for the current flags; the reply is `CSI ? flags u`.
pub const QUERY: &str = "\x1b[?u";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequences() {
        assert_eq!(DEFAULT_FLAGS, 31);
        assert_eq!(push(DEFAULT_FLAGS), "\x1b[>31u");
        assert_eq!(pop(1), "\x1b[<1u");
        assert_eq!(set(31), "\x1b[=31;1u");
        assert_eq!(QUERY, "\x1b[?u");
    }
}
