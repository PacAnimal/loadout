//! `windowBlur`: the window system blurs what shows through the translucent window. Only macOS takes a
//! strength; KWin on Wayland (its blur protocol, through winit) and Windows 11 (the acrylic backdrop) blur
//! or not; elsewhere it does nothing.

use winit::window::Window;

/// Blurs what shows through `window` at `level` (0 = none, up to `settings::MAX_WINDOW_BLUR`).
pub fn set_blur(window: &Window, level: u32) {
    #[cfg(target_os = "macos")]
    macos::set_blur_radius(window, level * MACOS_RADIUS_PER_LEVEL);
    #[cfg(windows)]
    windows::set_acrylic(window, level > 0);
    #[cfg(all(unix, not(target_os = "macos")))]
    window.set_blur(level > 0);
}

/// Blur radius (points) per level: level 10 is winit's own 80 less a little, as kitty warns of artefacts
/// above 64.
#[cfg(target_os = "macos")]
const MACOS_RADIUS_PER_LEVEL: u32 = 6;

#[cfg(target_os = "macos")]
mod macos {
    use objc2_app_kit::NSView;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    // CoreGraphics' private window server calls, as kitty's background_blur and winit's set_blur use them
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSMainConnectionID() -> *mut std::ffi::c_void;
        fn CGSSetWindowBackgroundBlurRadius(connection: *mut std::ffi::c_void, window: isize, radius: i64) -> i32;
    }

    pub fn set_blur_radius(window: &Window, radius: u32) {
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
        // SAFETY: plain values; an unknown window number is refused with an error code
        unsafe { CGSSetWindowBackgroundBlurRadius(CGSMainConnectionID(), win.windowNumber(), i64::from(radius)) };
    }
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::Graphics::Dwm::{
        DWMSBT_AUTO, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DwmExtendFrameIntoClientArea,
        DwmSetWindowAttribute,
    };
    use windows_sys::Win32::UI::Controls::MARGINS;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    /// The acrylic backdrop behind the whole window (the frame extended over the client area, so the
    /// backdrop shows under the DirectComposition content); Windows before 11 22H2 refuses it, harmlessly.
    pub fn set_acrylic(window: &Window, on: bool) {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(h) = handle.as_raw() else {
            return;
        };
        let hwnd = h.hwnd.get() as _;
        let (kind, inset) = if on {
            (DWMSBT_TRANSIENTWINDOW, -1)
        } else {
            (DWMSBT_AUTO, 0)
        };
        let margins = MARGINS {
            cxLeftWidth: inset,
            cxRightWidth: inset,
            cyTopHeight: inset,
            cyBottomHeight: inset,
        };
        // SAFETY: a live window handle and pointers to locals of the sizes given
        unsafe {
            DwmExtendFrameIntoClientArea(hwnd, &margins);
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE as u32,
                (&raw const kind).cast(),
                size_of_val(&kind) as u32,
            );
        }
    }
}
