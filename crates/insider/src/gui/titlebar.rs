//! macOS: the title bar of a translucent window. Its background is clear (for `windowOpacity`) and
//! the title bar draws over it, so it would show the desktop; a backdrop in the system window
//! colour behind it makes it look like every other window's, light or dark as macOS is.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSBox, NSBoxType, NSColor, NSView, NSWindowOrderingMode};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

thread_local! {
    static BACKDROP: RefCell<Option<Retained<NSBox>>> = const { RefCell::new(None) };
}

/// Puts the backdrop behind `window`'s title bar, or fits it to the title bar's current height
/// (none in fullscreen). Call after the window opens and whenever it resizes.
pub fn sync(window: &Window) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(h) = handle.as_raw() else {
        return;
    };
    // SAFETY: winit's AppKit handle is its content NSView, alive while `window` is
    let view: &NSView = unsafe { h.ns_view.cast().as_ref() };
    let Some(win) = view.window() else {
        return;
    };
    // SAFETY: the content view's superview is the window's frame view, owned by the window
    let Some(frame) = win.contentView().and_then(|c| unsafe { c.superview() }) else {
        return;
    };
    let bounds = frame.bounds();
    let content = win.contentLayoutRect();
    let height = (bounds.size.height - content.size.height).max(0.0);
    let rect = NSRect::new(
        NSPoint::new(0.0, bounds.size.height - height),
        NSSize::new(bounds.size.width, height),
    );
    BACKDROP.with_borrow_mut(|b| {
        let backdrop = b.get_or_insert_with(|| {
            let backdrop = NSBox::initWithFrame(NSBox::alloc(mtm), rect);
            backdrop.setBoxType(NSBoxType::Custom);
            backdrop.setBorderWidth(0.0);
            backdrop.setFillColor(&NSColor::windowBackgroundColor());
            backdrop.setTransparent(false);
            backdrop.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin,
            );
            // below the title bar and the content
            frame.addSubview_positioned_relativeTo(&backdrop, NSWindowOrderingMode::Below, None);
            backdrop
        });
        backdrop.setFrame(rect);
        backdrop.setHidden(height <= 0.0);
    });
}
