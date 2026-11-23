//! Vsync from the window system, so a paced loop draws when a frame is due instead of blocking in the present
//! until a drawable frees up: a blocked main thread answers nothing meanwhile, and a window manager resizing
//! the window through Accessibility waits on every step. macOS: a CADisplayLink of the window's view, which
//! follows the view to whatever screen it is on. Elsewhere there is none and the present paces the loop.

#[cfg(target_os = "macos")]
pub use mac::DisplayLink;
#[cfg(not(target_os = "macos"))]
pub use other::DisplayLink;

#[cfg(not(target_os = "macos"))]
mod other {
    use std::time::Instant;

    use winit::window::Window;

    /// No display link on this platform.
    pub struct DisplayLink;

    impl DisplayLink {
        pub fn new(_window: &Window, _on_vsync: impl Fn(Instant) + 'static) -> Option<Self> {
            None
        }

        pub fn set_running(&self, _on: bool) {}
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::time::{Duration, Instant};

    use objc2::rc::Retained;
    use objc2::runtime::{NSObject, NSObjectProtocol};
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::NSView;
    use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes};
    use objc2_quartz_core::{CACurrentMediaTime, CADisplayLink};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    struct Ivars {
        on_vsync: Box<dyn Fn(Instant)>,
    }

    define_class!(
        // the display link's target: it calls `vsync:` once per refresh of the view's screen
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "LoadoutVsyncTarget"]
        #[ivars = Ivars]
        struct Target;

        impl Target {
            #[unsafe(method(vsync:))]
            fn vsync(&self, link: &CADisplayLink) {
                // the frame drawn now is on screen at the link's target time
                let ahead = (link.targetTimestamp() - CACurrentMediaTime()).max(0.0);
                (self.ivars().on_vsync)(Instant::now() + Duration::from_secs_f64(ahead));
            }
        }
    );

    impl Target {
        fn new(mtm: MainThreadMarker, on_vsync: Box<dyn Fn(Instant)>) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(Ivars { on_vsync });
            unsafe { msg_send![super(this), init] }
        }
    }

    /// A CADisplayLink of the window's view on the main run loop (common modes, so it runs through live
    /// resizes too), paused until [`DisplayLink::set_running`]. `on_vsync` gets the instant the frame drawn
    /// then reaches the screen.
    pub struct DisplayLink {
        link: Retained<CADisplayLink>,
        _target: Retained<Target>,
    }

    impl DisplayLink {
        /// `None` off the main thread or before macOS 14 (no view display links).
        pub fn new(window: &Window, on_vsync: impl Fn(Instant) + 'static) -> Option<Self> {
            let mtm = MainThreadMarker::new()?;
            let RawWindowHandle::AppKit(h) = window.window_handle().ok()?.as_raw() else {
                return None;
            };
            // SAFETY: winit's AppKit handle is its content NSView, alive while `window` is
            let view: &NSView = unsafe { h.ns_view.cast().as_ref() };
            if !view.respondsToSelector(sel!(displayLinkWithTarget:selector:)) {
                return None;
            }
            let target = Target::new(mtm, Box::new(on_vsync));
            // SAFETY: `target` implements `vsync:` taking the link
            let link = unsafe { view.displayLinkWithTarget_selector(&target, sel!(vsync:)) };
            link.setPaused(true);
            // SAFETY: the main run loop, on the main thread
            unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
            Some(Self { link, _target: target })
        }

        pub fn set_running(&self, on: bool) {
            if self.link.isPaused() == on {
                self.link.setPaused(!on);
            }
        }
    }

    impl Drop for DisplayLink {
        fn drop(&mut self) {
            // the link holds its target and the run loop holds the link
            self.link.invalidate();
        }
    }
}
