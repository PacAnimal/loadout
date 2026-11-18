//! macOS: the title bar of a translucent window. winit gives it a clear background (for
//! `windowOpacity`), and macOS then draws no title bar background at all; an all but clear one keeps
//! the system title bar, as kitty does (its glfw `cocoa_window.m`, kitty issue 10540).

use objc2_app_kit::{NSColor, NSView};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

/// Gives `window` a background of black at 0.001 opacity: it shows nothing through the content's own
/// opacity, but macOS draws the system title bar over it.
pub fn keep_system_title_bar(window: &Window) {
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(h) = handle.as_raw() else {
        return;
    };
    // SAFETY: winit's AppKit handle is its content NSView, alive while `window` is
    let view: &NSView = unsafe { h.ns_view.cast().as_ref() };
    if let Some(win) = view.window() {
        win.setBackgroundColor(Some(&NSColor::colorWithWhite_alpha(0.0, 0.001)));
    }
}
