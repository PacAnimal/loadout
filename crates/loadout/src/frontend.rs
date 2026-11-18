//! What the app and pages hand a front end besides the ratatui buffer: overlays drawn over the cells
//! after each draw, and one-shot effects produced by input.

use loadout_kitty::term::PointerShape;
use ratatui::style::Style;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Overlay {
    /// text drawn `scale`× cell size with its top-left at (col,row) — OSC 66 in kitty
    Text {
        col: u16,
        row: u16,
        scale: u8,
        text: String,
        style: Style,
    },
    /// a hyperlink over cells — OSC 8 in kitty
    Link {
        col: u16,
        row: u16,
        text: String,
        url: String,
        style: Style,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// copy to the system clipboard — OSC 52 in kitty
    Clipboard(String),
    /// mouse pointer shape changed — OSC 22 in kitty
    Pointer(PointerShape),
}
