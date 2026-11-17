//! The native window front end: winit for the window and input, softbuffer for presenting, the
//! same [`App`] and [`Session`] as the Kitty TUI. Drawing goes through a ratatui grid that
//! [`paint::paint`] turns into pixels the way kitty composes cells, images and sized text.

pub mod font;
pub mod input;
pub mod paint;
pub mod screen;

#[cfg(test)]
mod golden;

use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use insider_kitty::term::PointerShape;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorIcon, Window, WindowId};

use crate::app::{ANIMATION_FRAME, App, Waits, next_wait};
use crate::frontend::Effect;
use crate::session::Session;
use crate::settings::{Loaded, Settings};
use font::Fonts;
use input::Mouse;
use screen::Screen;

/// Test seam: after each presented frame the grid is written here as text.
pub const DUMP_ENV: &str = "INSIDER_GUI_DUMP";
/// Test seam: while `<path>.req` exists, the next presented frame is written to `<path>` as a PNG.
pub const SHOT_ENV: &str = "INSIDER_GUI_SHOT";

/// The request file of a screenshot path: `<path>.req`.
pub fn shot_request(path: &Path) -> PathBuf {
    let mut req = path.as_os_str().to_owned();
    req.push(".req");
    PathBuf::from(req)
}

/// Serves a pending screenshot request: when `<path>.req` exists, writes `png()` to `path`
/// atomically, then removes the request. Returns whether a shot was taken.
pub fn serve_shot(path: &Path, png: impl FnOnce() -> io::Result<Vec<u8>>) -> io::Result<bool> {
    let req = shot_request(path);
    if !req.exists() {
        return Ok(false);
    }
    write_atomic(path, png()?)?;
    match std::fs::remove_file(&req) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(true),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserEvent {
    /// the engine published a frame or an action result
    Wake,
}

/// The windowing system behind a raw window handle, as the display log and dump name it.
pub fn display_name(h: &RawWindowHandle) -> &'static str {
    match h {
        RawWindowHandle::Wayland(_) => "wayland",
        RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_) => "x11",
        RawWindowHandle::AppKit(_) => "appkit",
        RawWindowHandle::Win32(_) => "win32",
        _ => "other",
    }
}

/// The winit cursor for an app pointer shape; both use CSS cursor names.
pub fn cursor_icon(shape: PointerShape) -> CursorIcon {
    use PointerShape as P;
    match shape {
        P::Default => CursorIcon::Default,
        P::Text => CursorIcon::Text,
        P::Pointer => CursorIcon::Pointer,
        P::Help => CursorIcon::Help,
        P::Wait => CursorIcon::Wait,
        P::Progress => CursorIcon::Progress,
        P::Crosshair => CursorIcon::Crosshair,
        P::Cell => CursorIcon::Cell,
        P::VerticalText => CursorIcon::VerticalText,
        P::Move => CursorIcon::Move,
        P::EResize => CursorIcon::EResize,
        P::NeResize => CursorIcon::NeResize,
        P::NwResize => CursorIcon::NwResize,
        P::NResize => CursorIcon::NResize,
        P::SeResize => CursorIcon::SeResize,
        P::SwResize => CursorIcon::SwResize,
        P::SResize => CursorIcon::SResize,
        P::WResize => CursorIcon::WResize,
        P::EwResize => CursorIcon::EwResize,
        P::NsResize => CursorIcon::NsResize,
        P::NeswResize => CursorIcon::NeswResize,
        P::NwseResize => CursorIcon::NwseResize,
        P::ZoomIn => CursorIcon::ZoomIn,
        P::ZoomOut => CursorIcon::ZoomOut,
        P::Alias => CursorIcon::Alias,
        P::Copy => CursorIcon::Copy,
        P::NotAllowed => CursorIcon::NotAllowed,
        P::NoDrop => CursorIcon::NoDrop,
        P::Grab => CursorIcon::Grab,
        P::Grabbing => CursorIcon::Grabbing,
        P::ColResize => CursorIcon::ColResize,
        P::RowResize => CursorIcon::RowResize,
        P::ContextMenu => CursorIcon::ContextMenu,
        P::AllScroll => CursorIcon::AllScroll,
    }
}

/// The dump file text: header lines, then the grid rows.
pub fn dump_text(display: &str, grid: (u16, u16), px: (u32, u32), scale: f64, frame: u64, rows: &[String]) -> String {
    let mut s = format!(
        "display: {display}\nsize: {}x{} {}x{} scale {scale}\nframe: {frame}\n",
        grid.0, grid.1, px.0, px.1
    );
    for r in rows {
        s.push_str(r);
        s.push('\n');
    }
    s
}

/// Writes `data` to `path` through a temp file and a rename, so readers never see half a file.
pub fn write_atomic(path: &Path, data: impl AsRef<[u8]>) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data.as_ref())?;
        f.flush()?;
    }
    std::fs::rename(&tmp, path)
}

fn terminate_requested() -> bool {
    #[cfg(unix)]
    return insider_kitty::signals::terminate_requested();
    #[cfg(not(unix))]
    false
}

fn gui_error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

type Surface = softbuffer::Surface<Rc<Window>, Rc<Window>>;

/// A live window with its app and engine.
struct Running {
    window: Rc<Window>,
    surface: Surface,
    /// size the surface was last resized to
    surface_px: (u32, u32),
    screen: Screen,
    app: App,
    session: Session,
    mouse: Mouse,
    mods: ModifiersState,
    clipboard: Option<arboard::Clipboard>,
    display: &'static str,
    dirty: bool,
    /// the window system showed (part of) the window afresh since the last present ([`exposes`]):
    /// the next redraw presents even when nothing changed
    exposed: bool,
    frames: u64,
    last_draw: Option<Instant>,
}

/// Whether `event` may leave window contents to repaint: winit merges such an expose with a pending
/// app redraw into one `RedrawRequested`, so it must be remembered, not inferred from that event.
fn exposes(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } | WindowEvent::Occluded(false)
    )
}

/// Whether a redraw may skip presenting: the app asked for it (`asked`), nothing visible changed, no
/// expose is pending and a first frame is already on screen. Only on displays known to keep the
/// window's contents ([`display_name`]: wayland, appkit, win32). Never on X11, where a plain Expose
/// (part of the window uncovered) arrives only as a redraw request that winit may merge with the
/// app's (XPutImage is cheap next to a stale window), nor on a display not recognised.
fn skip_present(display: &str, asked: bool, changed: bool, exposed: bool, frames: u64) -> bool {
    matches!(display, "wayland" | "appkit" | "win32") && asked && !changed && !exposed && frames > 0
}

impl Running {
    fn px(&self) -> (u32, u32) {
        let s = self.window.inner_size();
        (s.width, s.height)
    }

    /// New size or scale: metrics, grid, caps and the app's width.
    fn relayout(&mut self) {
        let scale = self.window.scale_factor();
        let px = self.px();
        let (cols, _) = self.screen.set_size(scale, px);
        self.app.caps = screen::caps(&self.screen.metrics, px, self.app.theme.bg_rgb());
        self.app.resize(cols);
        self.dirty = true;
    }

    fn cell(&self) -> (u16, u16) {
        self.screen.metrics.cell()
    }

    fn on_input(&mut self, ev: insider_kitty::Event) {
        self.dirty |= self.app.on_event(ev);
    }

    /// Buttons released where the window can't see it (focus lost, pointer gone): tell the app
    /// so drags end.
    fn release_buttons(&mut self) {
        let cell = self.cell();
        for ev in self.mouse.release_all(cell) {
            self.on_input(ev);
        }
    }

    fn on_key(&mut self, event: &KeyEvent) {
        let mods = input::modifiers(self.mods);
        // with a command modifier the layout's unmodified key names the chord, not what it composes
        #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
        let key = if mods.ctrl || mods.alt || mods.super_ {
            use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
            event.key_without_modifiers()
        } else {
            event.logical_key.clone()
        };
        #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
        let key = event.logical_key.clone();
        if let Some(ev) = input::key_event(&key, event.text.as_deref(), event.state, event.repeat, mods) {
            self.on_input(ev);
        }
    }

    fn apply_effects(&mut self) {
        for e in std::mem::take(&mut self.app.effects) {
            match e {
                Effect::Clipboard(text) => {
                    let result = match &mut self.clipboard {
                        Some(c) => c.set_text(text),
                        None => arboard::Clipboard::new().and_then(|mut c| {
                            let r = c.set_text(text);
                            self.clipboard = Some(c);
                            r
                        }),
                    };
                    if let Err(err) = result {
                        self.app.notice = Some(format!("Clipboard: {err}"));
                        self.dirty = true;
                    }
                }
                Effect::Pointer(shape) => self.window.set_cursor(cursor_icon(shape)),
            }
        }
    }

    fn redraw(&mut self, dump: Option<&Path>, shot: Option<&Path>) -> io::Result<()> {
        self.app.now_ns = self.session.now_ns();
        let changed = {
            let history = self.session.history();
            self.screen.draw(&mut self.app, &history)
        };
        // a redraw the app asked for (it was dirty) that changes nothing visible — the graph clock
        // between visible steps, an animation frame that settled — is not presented; one the window
        // system asked for, or that follows an expose, always is
        let asked = std::mem::take(&mut self.dirty);
        self.last_draw = Some(Instant::now());
        if skip_present(self.display, asked, changed, self.exposed, self.frames) {
            // the canvas still holds the frame on screen: a screenshot request is served from it
            if let Some(path) = shot {
                serve_shot(path, || self.screen.canvas.to_png())?;
            }
            return Ok(());
        }
        self.exposed = false;
        let (w, h) = (self.screen.canvas.width, self.screen.canvas.height);
        let (Some(nw), Some(nh)) = (NonZeroU32::new(w), NonZeroU32::new(h)) else {
            return Ok(());
        };
        if self.surface_px != (w, h) {
            self.surface.resize(nw, nh).map_err(gui_error)?;
            self.surface_px = (w, h);
        }
        let mut buf = self.surface.buffer_mut().map_err(gui_error)?;
        let n = buf.len().min(self.screen.canvas.pixels.len());
        buf[..n].copy_from_slice(&self.screen.canvas.pixels[..n]);
        buf.present().map_err(gui_error)?;
        self.frames += 1;
        if let Some(path) = dump {
            let text = dump_text(
                self.display,
                self.screen.grid(),
                (w, h),
                self.window.scale_factor(),
                self.frames,
                &self.screen.screen_rows(&self.app.overlays()),
            );
            write_atomic(path, &text)?;
        }
        if let Some(path) = shot {
            // the presented pixels: the canvas at the surface's physical size
            serve_shot(path, || self.screen.canvas.to_png())?;
        }
        Ok(())
    }
}

struct Gui {
    loaded: Option<Loaded>,
    settings_path: Option<PathBuf>,
    page: Option<String>,
    proxy: EventLoopProxy<UserEvent>,
    dump: Option<PathBuf>,
    shot: Option<PathBuf>,
    running: Option<Running>,
    error: Option<io::Error>,
}

impl Gui {
    fn start(&mut self, event_loop: &ActiveEventLoop) -> io::Result<Running> {
        let attrs = Window::default_attributes()
            .with_title("insider")
            .with_inner_size(LogicalSize::new(1280.0, 800.0))
            .with_min_inner_size(LogicalSize::new(480.0, 300.0));
        let window = Rc::new(event_loop.create_window(attrs).map_err(gui_error)?);
        let display = window.window_handle().map_or("other", |h| display_name(&h.as_raw()));
        eprintln!("insider: gui display {display}");
        let context = softbuffer::Context::new(window.clone()).map_err(gui_error)?;
        let surface = Surface::new(&context, window.clone()).map_err(gui_error)?;
        let fonts = Fonts::load()?;
        let size = window.inner_size();
        let px = (size.width, size.height);
        let screen = Screen::new(fonts, window.scale_factor(), px);
        let loaded = self.loaded.take().unwrap_or_default();
        let bg = crate::theme::Theme::new(loaded.settings.tint()).bg_rgb();
        let caps = screen::caps(&screen.metrics, px, bg);
        let mut app = App::new(loaded.settings, caps, self.page.as_deref());
        app.settings_path = self.settings_path.take();
        app.notice = loaded.errors.first().cloned();
        let proxy = Mutex::new(self.proxy.clone());
        let session = Session::start(
            &app,
            Arc::new(move || {
                if let Ok(p) = proxy.lock() {
                    let _ = p.send_event(UserEvent::Wake);
                }
            }),
        )?;
        app.resize(screen.grid().0);
        Ok(Running {
            window,
            surface,
            surface_px: (0, 0),
            screen,
            app,
            session,
            mouse: Mouse::default(),
            mods: ModifiersState::empty(),
            clipboard: None,
            display,
            dirty: true,
            exposed: true,
            frames: 0,
            last_draw: None,
        })
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, e: io::Error) {
        self.error.get_or_insert(e);
        event_loop.exit();
    }
}

impl ApplicationHandler<UserEvent> for Gui {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.running.is_some() || self.error.is_some() {
            return;
        }
        match self.start(event_loop) {
            Ok(r) => {
                r.window.request_redraw();
                self.running = Some(r);
            }
            Err(e) => self.fail(event_loop, e),
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, _: UserEvent) {
        // the engine woke us; about_to_wait pumps the session
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let (dump, shot) = (self.dump.clone(), self.shot.clone());
        let Some(r) = self.running.as_mut() else {
            return;
        };
        if exposes(&event) {
            r.exposed = true;
            r.window.request_redraw();
        }
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => event_loop.exit(),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => r.relayout(),
            WindowEvent::RedrawRequested => {
                if let Err(e) = r.redraw(dump.as_deref(), shot.as_deref()) {
                    self.fail(event_loop, e);
                }
            }
            WindowEvent::ModifiersChanged(m) => {
                r.mods = m.state();
                r.mouse.mods = input::modifiers(r.mods);
            }
            WindowEvent::KeyboardInput {
                event, is_synthetic, ..
            } if !is_synthetic => r.on_key(&event),
            WindowEvent::CursorMoved { position, .. } => {
                let ev = r.mouse.moved((position.x, position.y), r.cell());
                r.on_input(ev);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let ev = r.mouse.button(button, state, r.cell());
                r.on_input(ev);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let cell = r.cell();
                for ev in r.mouse.wheel(delta, f64::from(cell.1), cell) {
                    r.on_input(ev);
                }
            }
            WindowEvent::Focused(false) => {
                r.release_buttons();
                r.mods = ModifiersState::empty();
                r.mouse.mods = input::modifiers(r.mods);
            }
            WindowEvent::CursorLeft { .. } => {
                r.release_buttons();
                r.dirty |= r.app.pointer_left();
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(r) = self.running.as_mut() else {
            return;
        };
        r.dirty |= r.session.pump(&mut r.app);
        r.dirty |= r.session.tick(&mut r.app);
        // kitty's in-band resize only; the window reports its own size
        r.app.resize_pending = false;
        r.apply_effects();
        if r.app.quit || terminate_requested() {
            event_loop.exit();
            return;
        }
        let now = Instant::now();
        if r.app.animating && r.last_draw.is_none_or(|t| now.duration_since(t) >= ANIMATION_FRAME) {
            r.dirty = true;
        }
        if r.dirty {
            r.window.request_redraw();
        }
        let wait = next_wait(&Waits {
            now,
            tick: r.session.tick_deadline(&r.app),
            animating: r.app.animating,
        });
        event_loop.set_control_flow(ControlFlow::WaitUntil(now + wait));
    }
}

/// Opens the window and runs until the user quits, the window closes or (Unix) a termination
/// signal arrives.
pub fn run(args: crate::Args) -> io::Result<()> {
    #[cfg(unix)]
    insider_kitty::signals::install();
    let path = crate::settings::default_path();
    let loaded = path.as_deref().map(Settings::load).unwrap_or_default();
    let event_loop = EventLoop::<UserEvent>::with_user_event().build().map_err(gui_error)?;
    let mut gui = Gui {
        loaded: Some(loaded),
        settings_path: path,
        page: args.page,
        proxy: event_loop.create_proxy(),
        dump: std::env::var_os(DUMP_ENV).filter(|v| !v.is_empty()).map(PathBuf::from),
        shot: std::env::var_os(SHOT_ENV).filter(|v| !v.is_empty()).map(PathBuf::from),
        running: None,
        error: None,
    };
    let result = event_loop.run_app(&mut gui).map_err(gui_error);
    if let Some(r) = gui.running.take() {
        r.session.shutdown();
    }
    match gui.error.take() {
        Some(e) => Err(e),
        None => result,
    }
}

/// The window's physical size for a logical size at `scale`, as winit computes it.
pub fn physical(logical: (f64, f64), scale: f64) -> (u32, u32) {
    let p: PhysicalSize<u32> = LogicalSize::new(logical.0, logical.1).to_physical(scale);
    (p.width, p.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_force_a_present() {
        assert!(exposes(&WindowEvent::Resized(PhysicalSize::new(10, 10))));
        assert!(exposes(&WindowEvent::Occluded(false)));
        assert!(!exposes(&WindowEvent::Occluded(true)));
        assert!(!exposes(&WindowEvent::RedrawRequested));
        assert!(!exposes(&WindowEvent::Focused(true)));
        // an app tick with nothing new is skipped; an expose merged into it is not
        for d in ["wayland", "appkit", "win32"] {
            assert!(skip_present(d, true, false, false, 1), "{d}");
            assert!(!skip_present(d, true, false, true, 1), "{d}: an expose is pending");
            assert!(!skip_present(d, true, true, false, 1), "{d}: something changed");
            assert!(!skip_present(d, false, false, false, 1), "{d}: the window system asked");
            assert!(!skip_present(d, true, false, false, 0), "{d}: the first frame");
        }
        // X11: a plain Expose may hide in a merged redraw request, so every redraw presents
        assert!(!skip_present("x11", true, false, false, 1), "x11 always presents");
        assert!(
            !skip_present("other", true, false, false, 1),
            "an unknown display always presents"
        );
    }

    #[test]
    fn dump_format() {
        let rows = vec!["INSIDER".to_string(), String::new(), "x".to_string()];
        let t = dump_text("appkit", (110, 34), (1280, 800), 2.0, 3, &rows);
        assert_eq!(
            t,
            "display: appkit\nsize: 110x34 1280x800 scale 2\nframe: 3\nINSIDER\n\nx\n"
        );
        let dir = std::env::temp_dir().join(format!("insider-dump-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("dump.txt");
        write_atomic(&p, "a").unwrap();
        write_atomic(&p, &t).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), t);
        assert!(!dir.join("dump.txt.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shot_only_on_request() {
        let dir = std::env::temp_dir().join(format!("insider-shot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shot = dir.join("shot.png");
        assert_eq!(shot_request(&shot), dir.join("shot.png.req"));
        let calls = std::cell::Cell::new(0);
        let png = || {
            calls.set(calls.get() + 1);
            Ok(vec![1, 2, 3])
        };
        assert!(!serve_shot(&shot, png).unwrap(), "no request, no shot");
        assert_eq!(calls.get(), 0, "nothing encoded");
        assert!(!shot.exists());
        std::fs::write(shot_request(&shot), "").unwrap();
        assert!(serve_shot(&shot, png).unwrap());
        assert_eq!(std::fs::read(&shot).unwrap(), [1, 2, 3]);
        assert!(!shot_request(&shot).exists(), "request consumed");
        assert!(!dir.join("shot.png.tmp").exists());
        assert!(!serve_shot(&shot, png).unwrap(), "one shot per request");
        assert_eq!(calls.get(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cursors_keep_their_css_names() {
        for shape in [
            PointerShape::Default,
            PointerShape::Pointer,
            PointerShape::EwResize,
            PointerShape::Text,
        ] {
            assert_eq!(cursor_icon(shape).name(), shape.name());
        }
    }

    #[test]
    fn hidpi_sizes() {
        assert_eq!(physical((1280.0, 800.0), 2.0), (2560, 1600));
        assert_eq!(physical((1280.0, 800.0), 1.25), (1600, 1000));
        let fonts = Fonts::load().unwrap();
        let m1 = fonts.metrics(1.0);
        let want = (1280 / u32::from(m1.width), 800 / u32::from(m1.height));
        let want = (want.0 as u16, want.1 as u16);
        // the same logical window shows the same grid on a 1x and a Retina screen
        assert_eq!(m1.grid(physical((1280.0, 800.0), 1.0)), want);
        assert_eq!(fonts.metrics(2.0).grid(physical((1280.0, 800.0), 2.0)), want);
    }
}
