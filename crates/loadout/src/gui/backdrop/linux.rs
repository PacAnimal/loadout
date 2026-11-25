//! Linux: blur behind the window where the compositor offers it to clients: ext-background-effect-v1 (KWin 6.7+,
//! niri 26.04+), KWin's own Wayland blur (older KWin, through winit) or KWin's X11 window property. Neither takes
//! a strength. Elsewhere (sway, GNOME without the protocol, an X11 window manager other than KWin) nothing does.

use std::cell::Cell;
use std::ffi::{c_int, c_ulong, c_void};
use std::time::{Duration, Instant};

use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::{
    self, Capability, ExtBackgroundEffectManagerV1,
};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use winit::window::Window;
use x11_dl::xlib;

/// How the window system blurs behind this window, if it can.
pub enum Blur {
    Wayland(Box<Wayland>),
    X11(Box<X11>),
    None,
}

impl Blur {
    pub fn new(window: &Window) -> Self {
        let (Ok(d), Ok(w)) = (window.display_handle(), window.window_handle()) else {
            return Blur::None;
        };
        let blur = match (d.as_raw(), w.as_raw()) {
            (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) => {
                Wayland::new(d.display.as_ptr(), w.surface.as_ptr()).map(|b| Blur::Wayland(Box::new(b)))
            }
            (RawDisplayHandle::Xlib(d), RawWindowHandle::Xlib(w)) => d
                .display
                .and_then(|p| X11::new(p.as_ptr().cast(), w.window))
                .map(|b| Blur::X11(Box::new(b))),
            _ => None,
        };
        blur.unwrap_or(Blur::None)
    }

    pub fn available(&self) -> bool {
        match self {
            Blur::Wayland(_) => true,
            Blur::X11(x) => x.available(),
            Blur::None => false,
        }
    }

    pub fn set(&mut self, window: &Window, on: bool) {
        match self {
            Blur::Wayland(w) => w.set(window, on),
            Blur::X11(x) => x.set(on),
            Blur::None => {}
        }
    }
}

/// ext-background-effect-v1 on winit's own connection and surface, else KWin's blur through winit.
pub struct Wayland {
    conn: Connection,
    queue: EventQueue<State>,
    surface: WlSurface,
    /// the protocol's manager and a compositor for its region, when the compositor can blur through it
    ext: Option<(ExtBackgroundEffectManagerV1, WlCompositor)>,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
}

#[derive(Default)]
struct State {
    blur: bool,
}

impl Wayland {
    fn new(display: *mut c_void, surface: *mut c_void) -> Option<Self> {
        // SAFETY: winit's wl_display; the GUI drops this before the event loop closes it (`exiting`)
        let conn = Connection::from_backend(unsafe { Backend::from_foreign_display(display.cast()) });
        let (globals, mut queue) = registry_queue_init::<State>(&conn).ok()?;
        let qh = queue.handle();
        // SAFETY: winit's wl_surface of the window
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }.ok()?;
        let surface = WlSurface::from_id(&conn, id).ok()?;
        let mut state = State::default();
        let manager = globals.bind::<ExtBackgroundEffectManagerV1, _, _>(&qh, 1..=1, ()).ok();
        // the capabilities come right after the bind
        if manager.is_some() {
            queue.roundtrip(&mut state).ok()?;
        }
        let ext = manager
            .filter(|_| state.blur)
            .zip(globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()).ok());
        let kde = globals
            .contents()
            .with_list(|l| l.iter().any(|g| g.interface == "org_kde_kwin_blur_manager"));
        (ext.is_some() || kde).then_some(Self {
            conn,
            queue,
            surface,
            ext,
            effect: None,
        })
    }

    /// Takes effect at the surface's next commit (the next present).
    fn set(&mut self, window: &Window, on: bool) {
        // the registry's global announcements since (Xwayland starting, outputs) would only pile up
        let _ = self.queue.dispatch_pending(&mut State::default());
        let Some((manager, compositor)) = &self.ext else {
            window.set_blur(on);
            return;
        };
        let qh = self.queue.handle();
        if on {
            let effect = self
                .effect
                .get_or_insert_with(|| manager.get_background_effect(&self.surface, &qh, ()));
            let region = compositor.create_region(&qh, ());
            region.add(0, 0, i32::MAX, i32::MAX);
            effect.set_blur_region(Some(&region));
            region.destroy();
        } else if let Some(effect) = self.effect.take() {
            effect.destroy();
        }
        let _ = self.conn.flush();
    }
}

impl Drop for Wayland {
    /// What was made on winit's display goes back to the compositor, while that display is still open.
    fn drop(&mut self) {
        if let Some(effect) = self.effect.take() {
            effect.destroy();
        }
        if let Some((manager, _)) = &self.ext {
            manager.destroy();
        }
        let _ = self.queue.dispatch_pending(&mut State::default());
        let _ = self.conn.flush();
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtBackgroundEffectManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtBackgroundEffectManagerV1,
        event: ext_background_effect_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_background_effect_manager_v1::Event::Capabilities { flags: WEnum::Value(f) } = event {
            state.blur = f.contains(Capability::Blur);
        }
    }
}

delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlRegion);
delegate_noop!(State: ignore ExtBackgroundEffectSurfaceV1);

/// KWin's `_KDE_NET_WM_BLUR_BEHIND_REGION` on winit's Xlib window; empty = the whole window.
pub struct X11 {
    xlib: xlib::Xlib,
    display: *mut xlib::Display,
    window: c_ulong,
    atom: c_ulong,
    /// whether the window manager blurs, as last seen, and when
    seen: Cell<(Instant, bool)>,
}

/// How long a look at the root window's properties holds: KWin announces blur on Xwayland only once Xwayland
/// is up, which the window's own connection may have just started.
const X11_RECHECK: Duration = Duration::from_secs(2);

impl X11 {
    fn new(display: *mut xlib::Display, window: c_ulong) -> Option<Self> {
        let xlib = xlib::Xlib::open().ok()?;
        // SAFETY: winit's open display, used on its thread
        let atom = unsafe { (xlib.XInternAtom)(display, c"_KDE_NET_WM_BLUR_BEHIND_REGION".as_ptr(), xlib::False) };
        let x = Self {
            xlib,
            display,
            window,
            atom,
            seen: Cell::new((Instant::now(), false)),
        };
        x.seen.set((Instant::now(), x.announced()));
        Some(x)
    }

    /// Whether the window manager blurs X11 windows: KWin announces it as a property of that name on the root
    /// window (as KWindowEffects looks for it).
    fn available(&self) -> bool {
        let (at, seen) = self.seen.get();
        if at.elapsed() < X11_RECHECK {
            return seen;
        }
        let now = self.announced();
        self.seen.set((Instant::now(), now));
        now
    }

    fn announced(&self) -> bool {
        let mut n: c_int = 0;
        // SAFETY: winit's open display, used on its thread; Xlib's list is freed below
        unsafe {
            let root = (self.xlib.XDefaultRootWindow)(self.display);
            let list = (self.xlib.XListProperties)(self.display, root, &mut n);
            if list.is_null() {
                return false;
            }
            let found = std::slice::from_raw_parts(list, n as usize).contains(&self.atom);
            (self.xlib.XFree)(list.cast());
            found
        }
    }

    fn set(&mut self, on: bool) {
        // SAFETY: winit's open display and window, used on its thread
        unsafe {
            if on {
                (self.xlib.XChangeProperty)(
                    self.display,
                    self.window,
                    self.atom,
                    xlib::XA_CARDINAL,
                    32,
                    xlib::PropModeReplace,
                    std::ptr::null(),
                    0,
                );
            } else {
                (self.xlib.XDeleteProperty)(self.display, self.window, self.atom);
            }
            (self.xlib.XFlush)(self.display);
        }
    }
}
