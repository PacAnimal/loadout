//! Mouse, bracketed paste and focus reporting modes.

/// Enables button, drag and any-motion tracking with SGR encoding; `pixels` adds SGR-pixel (1016).
pub fn enable(pixels: bool) -> String {
    let mut s = String::from("\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h");
    if pixels {
        s.push_str("\x1b[?1016h");
    }
    s
}

/// Disables every mode [`enable`] may have set, in reverse order.
pub fn disable() -> String {
    String::from("\x1b[?1016l\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l")
}

pub const BRACKETED_PASTE_ON: &str = "\x1b[?2004h";
pub const BRACKETED_PASTE_OFF: &str = "\x1b[?2004l";
pub const FOCUS_ON: &str = "\x1b[?1004h";
pub const FOCUS_OFF: &str = "\x1b[?1004l";
/// kitty in-band resize notifications (`CSI 48 ; rows ; cols ; h ; w t`)
pub const IN_BAND_RESIZE_ON: &str = "\x1b[?2048h";
pub const IN_BAND_RESIZE_OFF: &str = "\x1b[?2048l";
/// Kitty in-band resize notifications (mode 2048), reported as [`crate::input::Event::Resize`].
pub const RESIZE_REPORTS_ON: &str = "\x1b[?2048h";
pub const RESIZE_REPORTS_OFF: &str = "\x1b[?2048l";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequences() {
        assert_eq!(enable(false), "\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h");
        assert_eq!(enable(true), "\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h\x1b[?1016h");
        assert_eq!(disable(), "\x1b[?1016l\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l");
        assert_eq!(BRACKETED_PASTE_ON, "\x1b[?2004h");
        assert_eq!(FOCUS_OFF, "\x1b[?1004l");
        assert_eq!(IN_BAND_RESIZE_ON, "\x1b[?2048h");
        assert_eq!(IN_BAND_RESIZE_OFF, "\x1b[?2048l");
        assert_eq!(RESIZE_REPORTS_ON, "\x1b[?2048h");
        assert_eq!(RESIZE_REPORTS_OFF, "\x1b[?2048l");
    }
}
