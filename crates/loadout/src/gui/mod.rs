//! The native window front end: winit for the window and input, the same [`App`] and [`Session`]
//! as the Kitty TUI. Drawing goes through a ratatui grid composed the way kitty composes cells,
//! images and sized text: on the GPU ([`gpu`], wgpu) when an adapter works, else by
//! [`paint::paint`] into pixels presented with softbuffer (`LOADOUT_GUI_RENDERER` forces either).

mod backdrop;
pub mod font;
pub mod gpu;
pub mod input;
pub mod paint;
mod placement;
pub mod screen;
#[cfg(target_os = "macos")]
mod titlebar;
mod vsync;

#[cfg(test)]
pub(crate) mod golden;

use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use loadout_kitty::term::PointerShape;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorIcon, Fullscreen, Window, WindowAttributes, WindowId};

use crate::app::{ANIMATION_FRAME, App, Waits, next_wait};
use crate::frontend::Effect;
use crate::session::Session;
use crate::settings::{Loaded, Settings};
use font::Fonts;
use input::Mouse;
use screen::Screen;

/// Test seam: after each presented frame the grid is written here as text.
pub const DUMP_ENV: &str = "LOADOUT_GUI_DUMP";
/// Test seam: while `<path>.req` exists, the next presented frame is written to `<path>` as a PNG. While
/// `<path>.hold` exists nothing new is presented, and requests are served from the frame on screen: a screen
/// copy then shows the same frame as the shots around it.
pub const SHOT_ENV: &str = "LOADOUT_GUI_SHOT";
/// Test seam: on the GPU renderer, the device is destroyed (as a driver reset would) after this many
/// presented frames, so the switch to the CPU painter can be checked on a real window.
pub const FAIL_GPU_AFTER_ENV: &str = "LOADOUT_GUI_FAIL_GPU_AFTER";

/// [`FAIL_GPU_AFTER_ENV`]'s frame count; unset or empty is none, anything else not a count an error.
pub fn fail_gpu_after(v: Option<&str>) -> io::Result<Option<u64>> {
    match v {
        None | Some("") => Ok(None),
        Some(v) => v
            .parse()
            .map(Some)
            .map_err(|_| io::Error::other(format!("{FAIL_GPU_AFTER_ENV}={v}: expected a frame count"))),
    }
}

/// A screenshot of `frame()` for a pending request at `path`. A frame that cannot be read (the GPU
/// read back failed) skips the shot and is returned as the reason: the renderer is then failed, the
/// next redraw falls back to the CPU painter and serves the request, which stays pending.
fn shot_or_failure(path: &Path, frame: impl FnOnce() -> io::Result<paint::Canvas>) -> io::Result<Option<String>> {
    if !shot_request(path).exists() {
        return Ok(None);
    }
    let canvas = match frame() {
        Ok(c) => c,
        Err(e) => return Ok(Some(format!("screenshot read back: {e}"))),
    };
    serve_shot(path, || canvas.to_png())?;
    Ok(None)
}

/// How often the GUI looks for a screenshot request while [`SHOT_ENV`] is set.
const SHOT_POLL: Duration = Duration::from_millis(100);

/// The request file of a screenshot path: `<path>.req`.
pub fn shot_request(path: &Path) -> PathBuf {
    let mut req = path.as_os_str().to_owned();
    req.push(".req");
    PathBuf::from(req)
}

/// The hold file of a screenshot path: `<path>.hold`.
pub fn shot_hold(path: &Path) -> PathBuf {
    let mut hold = path.as_os_str().to_owned();
    hold.push(".hold");
    PathBuf::from(hold)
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
    /// the display link fired; a frame drawn now shows at this instant
    Vsync(Instant),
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

/// What the dump header reports about the window: its display, renderer, size and frame count.
pub struct DumpHeader<'a> {
    pub display: &'a str,
    /// `gpu <backend> <adapter>` or `cpu`
    pub renderer: &'a str,
    /// the window shows `windowOpacity`
    pub transparent: bool,
    /// the `windowBlur` level set and the level shown (none behind an inactive window on Windows); `None` where
    /// the window system cannot blur
    pub blur: Option<(u32, u32)>,
    pub grid: (u16, u16),
    /// cells the graph images cover: (col, row, width, height)
    pub images: Vec<(u16, u16, u16, u16)>,
    /// a cell's size and the grid's top left in the window, device px
    pub cell: ((u16, u16), (u32, u32)),
    pub px: (u32, u32),
    pub scale: f64,
    pub frame: u64,
}

/// The dump file text: header lines, then the grid rows.
pub fn dump_text(h: &DumpHeader<'_>, rows: &[String]) -> String {
    let DumpHeader {
        display,
        renderer,
        transparent,
        blur,
        grid,
        images,
        cell: ((cw, ch), (cx, cy)),
        px,
        scale,
        frame,
    } = h;
    let transparent = if *transparent { "yes" } else { "no" };
    let blur = blur.map_or_else(
        || "unavailable".to_string(),
        |(level, shown)| format!("available, level {level}, shown {shown}"),
    );
    let images = if images.is_empty() {
        "-".to_string()
    } else {
        let at = |&(c, r, w, h): &(u16, u16, u16, u16)| format!("{c},{r} {w}x{h}");
        images.iter().map(at).collect::<Vec<_>>().join(" ")
    };
    let mut s = format!(
        "display: {display}\nrenderer: {renderer}\ntransparent: {transparent}\nblur: {blur}\nsize: {}x{} {}x{} scale {scale}\n\
         cell: {cw}x{ch} at {cx},{cy}\nimages: {images}\nframe: {frame}\n",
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
    // on Windows the replace fails (access denied or sharing violation) while a reader holds `path`
    // open without delete sharing; such a reader closes it within moments, so a short retry usually
    // gets through
    let mut tries = 0;
    loop {
        match std::fs::rename(&tmp, path) {
            // ERROR_SHARING_VIOLATION (32)
            Err(e)
                if cfg!(windows)
                    && tries < 3
                    && (e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32)) =>
            {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            r => return r,
        }
    }
}

/// The dump seam's writer: a failed write is logged once (and again only after one succeeded) and
/// tried afresh with the next frame; it never stops the GUI.
#[derive(Debug, Default)]
struct DumpWriter {
    failing: bool,
}

impl DumpWriter {
    /// Writes `text` to `path`; returns the message logged, when this failure is the first in a row.
    fn write(&mut self, path: &Path, text: &str) -> Option<String> {
        match write_atomic(path, text) {
            Ok(()) => {
                self.failing = false;
                None
            }
            Err(e) if !std::mem::replace(&mut self.failing, true) => Some(format!(
                "loadout: gui dump {}: {e} (retried every frame)",
                path.display()
            )),
            Err(_) => None,
        }
    }
}

fn terminate_requested() -> bool {
    #[cfg(unix)]
    return loadout_kitty::signals::terminate_requested();
    #[cfg(not(unix))]
    false
}

fn gui_error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

type Surface = softbuffer::Surface<Arc<Window>, Arc<Window>>;

/// Where frames go: a softbuffer surface the CPU painter's canvas is copied to, or the GPU's.
enum Output {
    Cpu {
        surface: Surface,
        /// size the surface was last resized to
        px: (u32, u32),
    },
    Gpu(gpu::Presenter),
    /// between the two: the GPU surface already released, softbuffer not attached yet
    None,
}

/// The output for `window` and the renderer it needs: the GPU when it starts (always when forced),
/// else the CPU painter. Returns the dump's renderer line.
fn output(window: &Arc<Window>, screen: &mut Screen) -> io::Result<(Output, String)> {
    let choice = gpu::choice()?;
    if choice != gpu::Choice::Cpu {
        match gpu::for_window(window.clone(), TRANSLUCENT) {
            Ok((renderer, presenter)) => {
                // the dump reports it; stderr stays the display line alone, as the e2e checks
                let what = gpu::describe(renderer.info());
                screen.use_gpu(renderer);
                return Ok((Output::Gpu(presenter), what));
            }
            Err(e) if choice == gpu::Choice::Gpu => {
                return Err(io::Error::other(format!("{}=gpu: {e}", gpu::RENDERER_ENV)));
            }
            Err(e) => eprintln!("loadout: gui renderer cpu (no GPU: {e})"),
        }
    }
    Ok((cpu_output(window)?, "cpu".into()))
}

/// The window is made translucent, for `windowOpacity`; whether it shows it is up to the surface.
const TRANSLUCENT: bool = true;

/// The attributes of loadout's window when it opens.
fn window_attributes() -> WindowAttributes {
    let attrs = Window::default_attributes()
        .with_transparent(TRANSLUCENT)
        .with_title(crate::APP_NAME)
        .with_inner_size(LogicalSize::new(1280.0, 800.0))
        .with_min_inner_size(LogicalSize::new(480.0, 300.0))
        .with_window_icon(window_icon());
    // win32 shows the window icon (ICON_SMALL) in the title bar only; the taskbar and Alt+Tab take ICON_BIG
    #[cfg(windows)]
    let attrs = {
        use winit::platform::windows::WindowAttributesExtWindows;
        // no GDI surface under the DirectComposition swapchain: winit's blur-behind shows it, at the window's
        // first size, through the translucent frame ([`redirected`] for any other output)
        attrs.with_taskbar_icon(window_icon()).with_no_redirection_bitmap(true)
    };
    attrs
}

/// The app icon for the title bar and taskbar (X11, Windows). macOS takes the bundle's; Wayland the
/// desktop entry's.
fn window_icon() -> Option<winit::window::Icon> {
    let (rgba, w, h) = decode_icon(ICON).ok()?;
    winit::window::Icon::from_rgba(rgba, w, h).ok()
}

const ICON: &[u8] = include_bytes!("../../assets/icon/loadout-64.png");

/// RGBA pixels and size of an RGBA PNG.
fn decode_icon(png: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("icon too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err(format!(
            "icon is {:?} {:?}, not 8-bit RGBA",
            info.color_type, info.bit_depth
        ));
    }
    buf.truncate(info.buffer_size());
    Ok((buf, info.width, info.height))
}

/// Whether the switch to the CPU painter needs a new window: on win32 a window that has had a DXGI
/// flip-model swapchain does not show GDI blits (softbuffer's presents) any more, even with the
/// swapchain gone, so the window would freeze. Elsewhere softbuffer attaches to the same window (and
/// on Wayland a new window could not be put back where the old one was).
fn replaces_window(display: &str) -> bool {
    display == "win32"
}

/// What a replacement window carries over from the one it replaces.
#[derive(Clone, Debug, PartialEq)]
struct WindowState {
    title: String,
    inner: PhysicalSize<u32>,
    position: Option<PhysicalPosition<i32>>,
    maximized: bool,
    fullscreen: Option<Fullscreen>,
    focused: bool,
    cursor: CursorIcon,
}

impl WindowState {
    fn of(window: &Window, cursor: CursorIcon) -> Self {
        WindowState {
            title: window.title(),
            inner: window.inner_size(),
            position: window.outer_position().ok(),
            maximized: window.is_maximized(),
            fullscreen: window.fullscreen(),
            focused: window.has_focus(),
            cursor,
        }
    }
}

/// `attrs` for a window with a GDI surface (win32): only a DirectComposition swapchain shows without one,
/// softbuffer and wgpu's other Windows backends present through it.
fn redirected(attrs: WindowAttributes) -> WindowAttributes {
    #[cfg(windows)]
    let attrs = winit::platform::windows::WindowAttributesExtWindows::with_no_redirection_bitmap(attrs, false);
    attrs
}

/// A window like the one `state` was taken from: same title, place, size (in device px, so the grid
/// stays), maximised or fullscreen state, focus and pointer.
fn replacement_attributes(state: &WindowState) -> WindowAttributes {
    let attrs = redirected(window_attributes())
        .with_title(state.title.clone())
        .with_inner_size(state.inner)
        .with_maximized(state.maximized)
        .with_fullscreen(state.fullscreen.clone())
        .with_active(state.focused)
        .with_cursor(state.cursor);
    match state.position {
        Some(p) => attrs.with_position(p),
        None => attrs,
    }
}

/// Whether an event for window `id` is for the live window `current`: a replaced window's last
/// events (its `Destroyed` above all) are not.
fn for_current(current: WindowId, id: WindowId) -> bool {
    current == id
}

fn cpu_output(window: &Arc<Window>) -> io::Result<Output> {
    let context = softbuffer::Context::new(window.clone()).map_err(gui_error)?;
    let surface = Surface::new(&context, window.clone()).map_err(gui_error)?;
    Ok(Output::Cpu { surface, px: (0, 0) })
}

/// A live window with its app and engine.
struct Running {
    window: Arc<Window>,
    /// a window replaced by [`Running::window`], dropped (destroyed) outside its own events
    retired: Option<Arc<Window>>,
    /// the pointer shape last set, carried over to a replacement window
    cursor: CursorIcon,
    output: Output,
    /// the dump's renderer line
    renderer: String,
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
    /// the last present found no surface texture: retry at the animation frame ([`redraw_due`])
    retry: bool,
    /// [`FAIL_GPU_AFTER_ENV`]: destroy the GPU device after this many presented frames
    fail_gpu_after: Option<u64>,
    dump_writer: DumpWriter,
    frames: u64,
    last_draw: Option<Instant>,
    occluded: bool,
    /// the display's refresh interval ([`Running::measure_refresh`])
    refresh: Duration,
    /// when the graph clock last ticked at a vsync-paced frame
    last_graph_frame: Option<GraphFrame>,
    last_present: Option<Instant>,
    /// minimised as of the last window event ([`Running::track_window`]); asking per frame costs an X11
    /// round trip
    minimized: bool,
    /// vsync from the window system ([`vsync::DisplayLink`]); without it a paced loop blocks in the present
    link: Option<vsync::DisplayLink>,
    /// the window's last normal (not maximised) placement this session and the monitor configuration it
    /// was under ([`placement::worth_saving`])
    normal: Option<(String, crate::settings::WindowPlacement)>,
    backdrop: backdrop::Backdrop,
}

/// Whether `event` may leave window contents to repaint: winit merges such an expose with a pending
/// app redraw into one `RedrawRequested`, so it must be remembered, not inferred from that event.
fn exposes(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } | WindowEvent::Occluded(false)
    )
}

/// Whether a frame that animates (a running animation, a held graph step, a present to retry) is
/// due at `now`: at most once per [`ANIMATION_FRAME`] since the last draw. A retried present waits
/// here rather than asking for a redraw from inside one, which would spin while a surface keeps
/// answering occluded or timeout; an expose (`Occluded(false)`) still redraws at once.
fn redraw_due(animating: bool, last_draw: Option<Instant>, now: Instant) -> bool {
    animating && last_draw.is_none_or(|t| now.saturating_duration_since(t) >= ANIMATION_FRAME)
}

/// How long a new sample's bend takes to settle in the GUI (loadout_render::path::tail_weight): the
/// graph is redrawn for it meanwhile, which the terminal, where each redraw is an upload, does not do.
const TAIL_EASE: Duration = Duration::from_millis(400);

/// Refresh interval assumed when the monitor does not report one.
const DEFAULT_REFRESH: Duration = Duration::from_micros(16_667);

/// What decides whether the loop is paced by vsync ([`paced`]).
#[derive(Clone, Copy, Debug)]
struct Pacing {
    /// the GPU presents (FIFO): acquiring a surface texture waits for a vsync
    gpu: bool,
    /// occluded, minimised or of no size: no present waits for a vsync, so a paced loop would spin
    hidden: bool,
    /// the last present found no surface texture
    retry: bool,
    /// the graph clock runs and a graph is on the page
    scrolling: bool,
}

/// Whether frames follow the display
/// limited to the visual rate): every vsync presents, and the graph clock ticks at the vsync
/// [`graph_frame_due`] picks, so its steps keep a steady cadence. Otherwise a timer drives the loop.
fn paced(p: &Pacing) -> bool {
    p.gpu && !p.hidden && !p.retry && p.scrolling
}

/// Whether a vsync `since` the clock's last tick is its next frame: the first within half a `refresh`
/// of the tick `interval`, so vsync jitter never moves a tick to a neighbouring vsync.
fn graph_frame_due(since: Duration, interval: Duration, refresh: Duration) -> bool {
    since + refresh / 2 >= interval
}

/// When a vsync-paced loop draws its next frame: half a `refresh` after the last present, which still
/// makes the next vsync (the surface waits for it) yet never spins where a present does not wait.
fn paced_redraw_at(paced: bool, last_present: Option<Instant>, refresh: Duration) -> Option<Instant> {
    last_present.filter(|_| paced).map(|t| t + refresh / 2)
}

/// When the frame drawn `now` reaches the screen: a paced present returns at a vsync, so the frame after
/// it shows one refresh later, whenever in between its redraw starts; `now` when no present is that recent.
fn shown_at(last_present: Option<Instant>, now: Instant, refresh: Duration) -> Instant {
    match last_present {
        Some(t) if now.saturating_duration_since(t) < refresh * 2 => t + refresh,
        _ => now,
    }
}

/// A graph frame: when it showed and the engine time the clock was ticked to.
#[derive(Clone, Copy, Debug)]
struct GraphFrame {
    at: Instant,
    ns: u64,
}

/// The engine time to tick the graph clock to for a frame that shows at `shows` (engine time `real`), or
/// `None` when that vsync is not the clock's next frame ([`graph_frame_due`]). Frames are counted in
/// whole refreshes since the last one, measured from when it actually showed, so a display whose true
/// rate differs from its reported one never drifts the count; the clock advances by exactly those
/// refreshes and is put back on `real` once it strays by more than one. Never before the clock's last tick
/// (`ticked`, which a timer may have moved on since), as its time is monotonic.
fn next_graph_frame(
    last: Option<GraphFrame>,
    shows: Instant,
    real: u64,
    ticked: Option<u64>,
    interval: Duration,
    refresh: Duration,
) -> Option<u64> {
    let floor = ticked.unwrap_or(0);
    let Some(last) = last else {
        return Some(real.max(floor));
    };
    let frames = (shows.saturating_duration_since(last.at).as_secs_f64() / refresh.as_secs_f64()).round();
    let since = refresh.mul_f64(frames);
    if !graph_frame_due(since, interval, refresh) {
        return None;
    }
    let ns = last.ns + since.as_nanos() as u64;
    let ns = if ns.abs_diff(real) > refresh.as_nanos() as u64 {
        real
    } else {
        ns
    };
    Some(ns.max(floor))
}

/// Whether a redraw may skip presenting: nothing visible changed, no expose is pending and a first frame
/// is already on screen. Only on displays known to keep the window's contents ([`display_name`]): on
/// wayland and win32 only a redraw the app asked for (`asked`); on appkit also one AppKit asked for (its
/// display pass after a resize already presented), as the Metal layer keeps what it shows, and a second
/// present in a frame would wait for a drawable. Never on X11, where a plain Expose (part of the window
/// uncovered) arrives only as a redraw request that winit may merge with the app's (XPutImage is cheap
/// next to a stale window), nor on a display not recognised.
fn skip_present(display: &str, asked: bool, changed: bool, exposed: bool, frames: u64) -> bool {
    let keeps = match display {
        "appkit" => true,
        "wayland" | "win32" => asked,
        _ => false,
    };
    keeps && !changed && !exposed && frames > 0
}

impl Running {
    fn px(&self) -> (u32, u32) {
        let s = self.window.inner_size();
        (s.width, s.height)
    }

    fn measure_refresh(&mut self) {
        self.refresh = self
            .window
            .current_monitor()
            .and_then(|m| m.refresh_rate_millihertz())
            .filter(|&mhz| mhz > 0)
            .map_or(DEFAULT_REFRESH, |mhz| Duration::from_secs_f64(1000.0 / f64::from(mhz)));
    }

    fn paced(&self) -> bool {
        let (w, h) = self.px();
        let graphs = self
            .app
            .slots
            .items
            .iter()
            .any(|s| matches!(s.render, crate::gfx::Render::Graph(_)));
        paced(&Pacing {
            gpu: matches!(self.output, Output::Gpu(_)),
            hidden: self.occluded || self.minimized || w == 0 || h == 0,
            retry: self.retry,
            scrolling: graphs && self.app.clock.is_running() && self.app.clock.tick_interval_ms().is_some(),
        })
    }

    /// Follows the window's state at an event that may change it: minimised, and its normal placement.
    fn track_window(&mut self) {
        let now = placement::observe(&self.window);
        self.minimized = now.minimized;
        if now.maximized {
            return;
        }
        let key = placement::config_key(&placement::monitors(self.window.available_monitors()));
        let prev = self.normal.as_ref().filter(|(k, _)| *k == key).map(|(_, p)| p);
        if let Some(p) = placement::worth_saving(&now, prev) {
            self.normal = Some((key, p));
        }
    }

    /// Saves where the window is for the current monitor configuration, so the next start opens there.
    fn remember_placement(&mut self, event_loop: &ActiveEventLoop) {
        let key = placement::config_key(&placement::monitors(event_loop.available_monitors()));
        // a window quit while maximised un-maximises to its normal bounds of this session, else the saved ones
        let normal = self.normal.as_ref().filter(|(k, _)| *k == key).map(|(_, p)| p);
        let saved = normal.or(self.app.settings.window_placements.get(&key));
        let Some(p) = placement::worth_saving(&placement::observe(&self.window), saved) else {
            return;
        };
        if self.app.settings.window_placements.insert(key, p) != Some(p) {
            self.app.save();
        }
    }

    /// New size or scale: metrics, grid, caps and the app's width.
    fn relayout(&mut self) {
        self.measure_refresh();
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

    fn on_input(&mut self, ev: loadout_kitty::Event) {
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
                Effect::Pointer(shape) => {
                    self.cursor = cursor_icon(shape);
                    self.window.set_cursor(self.cursor);
                }
            }
        }
    }

    /// Serves a pending screenshot at `path`; a frame that cannot be read fails the GPU renderer and
    /// leaves the request for the next redraw (on the CPU painter).
    fn shot(&mut self, path: &Path) -> io::Result<()> {
        if let Some(reason) = shot_or_failure(path, || self.screen.frame())? {
            if let Some(r) = self.screen.gpu() {
                r.fail(reason);
            }
            self.exposed = true;
            self.retry = true;
        }
        Ok(())
    }

    /// Switches to the CPU painter and softbuffer when the GPU renderer failed; logged once. Where
    /// the window cannot show softbuffer's presents after the GPU's ([`replaces_window`]), softbuffer
    /// goes to a new window like it, and the old one is retired.
    fn fall_back_if_gpu_failed(&mut self, event_loop: &ActiveEventLoop) -> io::Result<()> {
        let Some(reason) = self.screen.fall_back_if_failed() else {
            return Ok(());
        };
        eprintln!("loadout: gui renderer cpu ({reason})");
        // the wgpu surface (on Windows its DXGI swapchain) goes first
        self.output = Output::None;
        if replaces_window(self.display) {
            let state = WindowState::of(&self.window, self.cursor);
            let window = Arc::new(
                event_loop
                    .create_window(replacement_attributes(&state))
                    .map_err(gui_error)?,
            );
            self.output = cpu_output(&window)?;
            if state.focused {
                window.focus_window();
            }
            self.retired = Some(std::mem::replace(&mut self.window, window));
            self.backdrop = backdrop::Backdrop::new(&self.window);
            // the pointer and its buttons are the new window's to report
            self.release_buttons();
            self.relayout();
        } else {
            self.output = cpu_output(&self.window)?;
        }
        self.renderer = "cpu".into();
        self.exposed = true;
        Ok(())
    }

    /// Ticks the graph clock when the vsync this frame shows at ([`shown_at`]) is its next frame, by whole
    /// refreshes ([`next_graph_frame`]).
    fn tick_at_vsync(&mut self, shows: Instant) {
        let now = Instant::now();
        let interval = self
            .app
            .clock
            .tick_interval_ms()
            .map_or(ANIMATION_FRAME, |ms| Duration::from_secs_f64(ms / 1000.0));
        // engine time of the instant the frame shows
        let real = {
            let ns = self.session.now_ns();
            match shows.checked_duration_since(now) {
                Some(ahead) => ns + ahead.as_nanos() as u64,
                None => ns.saturating_sub(now.duration_since(shows).as_nanos() as u64),
            }
        };
        let ticked = self.app.clock.last_tick();
        let Some(ns) = next_graph_frame(self.last_graph_frame, shows, real, ticked, interval, self.refresh) else {
            return;
        };
        self.last_graph_frame = Some(GraphFrame { at: shows, ns });
        // graphs follow the clock between pixels (`gfx::Motion::Exact`): any advance redraws
        let shown = self.app.clock.shown();
        self.dirty |= self.session.tick_at_frame(&mut self.app, ns) || self.app.clock.shown() != shown;
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop, dump: Option<&Path>, shot: Option<&Path>) -> io::Result<()> {
        self.fall_back_if_gpu_failed(event_loop)?;
        if let Some(path) = shot.filter(|p| shot_hold(p).exists()) {
            // as if drawn: an animating page waits its frame instead of asking again at once
            self.dirty = false;
            self.last_draw = Some(Instant::now());
            return self.shot(path);
        }
        // a changed blur shows from the next present on
        self.exposed |= self.backdrop.sync(&self.window, self.app.settings.window_blur);
        self.app.window_blur = Some(self.backdrop.available());
        // without a display link the present paces the loop: every vsync presents, and the graph clock ticks here
        let paced = self.paced() && self.link.is_none();
        if paced {
            self.tick_at_vsync(shown_at(self.last_present, Instant::now(), self.refresh));
        }
        // a paced vsync with nothing new presents the last frame again: that present waits for the vsync
        let repeat = paced && !self.dirty && !self.exposed && self.frames > 0;
        let changed = !repeat && {
            self.app.now_ns = self.session.now_ns();
            let history = self.session.history();
            self.screen.draw(&mut self.app, &history)
        };
        // a redraw the app asked for (it was dirty) that changes nothing visible — the graph clock
        // between visible steps, an animation frame that settled — is not presented; one the window
        // system asked for, or that follows an expose, always is
        let asked = std::mem::take(&mut self.dirty);
        if !repeat {
            self.last_draw = Some(Instant::now());
        }
        if !paced && skip_present(self.display, asked, changed, self.exposed, self.frames) {
            // the frame on screen is still the last one drawn: a screenshot request is served from it
            if let Some(path) = shot {
                self.shot(path)?;
            }
            return Ok(());
        }
        let (w, h) = self.screen.px();
        let (Some(nw), Some(nh)) = (NonZeroU32::new(w), NonZeroU32::new(h)) else {
            return Ok(());
        };
        match &mut self.output {
            Output::Cpu { surface, px } => {
                if *px != (w, h) {
                    surface.resize(nw, nh).map_err(gui_error)?;
                    *px = (w, h);
                }
                let mut buf = surface.buffer_mut().map_err(gui_error)?;
                // opaque: a translucent window's surface may read the top byte as alpha
                for (d, s) in buf.iter_mut().zip(&self.screen.canvas.pixels) {
                    *d = s | 0xff00_0000;
                }
                buf.present().map_err(gui_error)?;
            }
            Output::None => return Ok(()),
            Output::Gpu(presenter) => {
                let Some(renderer) = self.screen.gpu() else {
                    return Ok(());
                };
                // with a display link no present waits for vsync (blocking the main thread): the link paces the
                // scrolling graphs and input paces the rest, which the compositor shows tear-free; fullscreen keeps
                // vsync, where macOS may show the surface without compositing
                let vsync = self.link.is_none() || self.window.fullscreen().is_some();
                let presented = match presenter.present(renderer, (w, h), vsync) {
                    Ok(p) => p,
                    Err(e) => {
                        // a surface that errors is the GPU failing: paint on the CPU from the next frame
                        renderer.fail(e.to_string());
                        self.exposed = true;
                        self.retry = true;
                        return Ok(());
                    }
                };
                if !presented {
                    // no surface texture this time (occluded, timeout, reconfigured): the frame stays
                    // due and about_to_wait retries it at the animation frame, never at once, so a
                    // surface that keeps refusing does not spin a core
                    self.exposed = true;
                    self.retry = true;
                    return Ok(());
                }
            }
        }
        self.exposed = false;
        self.retry = false;
        self.frames += 1;
        self.last_present = Some(Instant::now());
        if let Some(path) = dump.filter(|_| !repeat) {
            let text = dump_text(
                &DumpHeader {
                    display: self.display,
                    renderer: &self.renderer,
                    transparent: matches!(&self.output, Output::Gpu(p) if p.translucent()),
                    blur: self
                        .backdrop
                        .available()
                        .then(|| (self.app.settings.window_blur, self.backdrop.shown())),
                    grid: self.screen.grid(),
                    images: self
                        .app
                        .slots
                        .items
                        .iter()
                        .map(|s| (s.area.x, s.area.y, s.area.width, s.area.height))
                        .collect(),
                    cell: (self.screen.metrics.cell(), self.screen.metrics.inset),
                    px: (w, h),
                    scale: self.window.scale_factor(),
                    frame: self.frames,
                },
                &self.screen.screen_rows(&self.app.overlays()),
            );
            if let Some(msg) = self.dump_writer.write(path, &text) {
                eprintln!("{msg}");
            }
        }
        if let Some(path) = shot {
            // the presented pixels, at the surface's physical size (read back from the GPU there)
            self.shot(path)?;
        }
        if self.fail_gpu_after.is_some_and(|n| self.frames >= n)
            && let Some(r) = self.screen.gpu()
        {
            self.fail_gpu_after = None;
            r.destroy_device();
        }
        Ok(())
    }
}

struct Gui {
    loaded: Option<Loaded>,
    settings_path: Option<PathBuf>,
    page: Option<String>,
    /// `--transparency` and `--blur`
    transparency: Option<u32>,
    blur: Option<u32>,
    theme: Option<String>,
    proxy: EventLoopProxy<UserEvent>,
    dump: Option<PathBuf>,
    shot: Option<PathBuf>,
    running: Option<Running>,
    error: Option<io::Error>,
}

impl Gui {
    fn start(&mut self, event_loop: &ActiveEventLoop) -> io::Result<Running> {
        let key = placement::config_key(&placement::monitors(event_loop.available_monitors()));
        let place = self
            .loaded
            .as_ref()
            .and_then(|l| l.settings.window_placements.get(&key).copied());
        let attrs = match &place {
            Some(p) => placement::apply(window_attributes(), p),
            None => window_attributes(),
        };
        let open = |attrs: WindowAttributes| -> io::Result<Arc<Window>> {
            let window = Arc::new(event_loop.create_window(attrs).map_err(gui_error)?);
            if let Some(p) = &place {
                placement::move_to(&window, p);
            }
            Ok(window)
        };
        let mut window = open(attrs.clone())?;
        let display = window.window_handle().map_or("other", |h| display_name(&h.as_raw()));
        eprintln!("loadout: gui display {display}");
        #[cfg(target_os = "macos")]
        titlebar::keep_system_title_bar(&window);
        let fonts = Fonts::load()?;
        let size = window.inner_size();
        let px = (size.width, size.height);
        let mut screen = Screen::new(fonts, window.scale_factor(), px);
        let (output, renderer) = output(&window, &mut screen)?;
        let (output, renderer) = if replaces_window(display)
            && !screen
                .gpu()
                .is_some_and(|r| matches!(&output, Output::Gpu(p) if p.can_be_translucent(r)))
        {
            // the surface goes before its window
            drop(output);
            window = open(redirected(attrs))?;
            self::output(&window, &mut screen)?
        } else {
            (output, renderer)
        };
        let link = {
            let proxy = Mutex::new(self.proxy.clone());
            vsync::DisplayLink::new(&window, move |shows| {
                if let Ok(p) = proxy.lock() {
                    let _ = p.send_event(UserEvent::Vsync(shows));
                }
            })
        };
        if let Some(r) = screen.gpu() {
            // a device lost or an error while the GUI is idle wakes it to switch to the CPU painter
            let proxy = Mutex::new(self.proxy.clone());
            r.on_failure(Arc::new(move || {
                if let Ok(p) = proxy.lock() {
                    let _ = p.send_event(UserEvent::Wake);
                }
            }));
        }
        let mut loaded = self.loaded.take().unwrap_or_default();
        let themed = crate::settings::apply_theme_arg(&mut loaded, self.theme.as_deref());
        let overridden = loaded.settings.apply_window_overrides(self.transparency, self.blur) | themed;
        let bg = crate::theme::Theme::for_settings(&loaded.settings).bg_rgb();
        let caps = screen::caps(&screen.metrics, px, bg);
        let notice = crate::settings::first_notice(&loaded);
        let mut app = App::new(loaded.settings, caps, self.page.as_deref());
        app.tail_ease_ns = TAIL_EASE.as_nanos() as u64;
        app.settings_path = self.settings_path.take();
        app.notice = notice;
        if overridden {
            app.save();
        }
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
        let backdrop = backdrop::Backdrop::new(&window);
        Ok(Running {
            window,
            retired: None,
            cursor: CursorIcon::Default,
            output,
            renderer,
            screen,
            app,
            session,
            mouse: Mouse::default(),
            mods: ModifiersState::empty(),
            clipboard: None,
            display,
            dirty: true,
            exposed: true,
            retry: false,
            fail_gpu_after: fail_gpu_after(std::env::var(FAIL_GPU_AFTER_ENV).ok().as_deref())?,
            dump_writer: DumpWriter::default(),
            frames: 0,
            last_draw: None,
            occluded: false,
            refresh: DEFAULT_REFRESH,
            last_graph_frame: None,
            last_present: None,
            minimized: false,
            normal: None,
            backdrop,
            link,
        })
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, e: io::Error) {
        self.error.get_or_insert(e);
        event_loop.exit();
    }
}

impl ApplicationHandler<UserEvent> for Gui {
    /// Ends the session while the display connection is still open: what holds on to it (the window, its
    /// surfaces, the blur's Wayland objects) must go before the event loop closes it.
    fn exiting(&mut self, _: &ActiveEventLoop) {
        if let Some(r) = self.running.take() {
            r.session.shutdown();
        }
    }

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

    fn user_event(&mut self, _: &ActiveEventLoop, event: UserEvent) {
        let Some(r) = self.running.as_mut() else {
            return;
        };
        match event {
            // the engine or a failing GPU woke us; about_to_wait pumps the session and redraws
            UserEvent::Wake => {
                if r.screen.gpu().is_some_and(|g| g.failure().is_some()) {
                    r.exposed = true;
                    r.dirty = true;
                }
            }
            // a frame drawn now shows at `shows`: tick the graph clock for it, and draw only if it moved
            UserEvent::Vsync(shows) => {
                if r.paced() {
                    r.tick_at_vsync(shows);
                    if r.dirty {
                        r.window.request_redraw();
                    }
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let (dump, shot) = (self.dump.clone(), self.shot.clone());
        let Some(r) = self.running.as_mut() else {
            return;
        };
        if !for_current(r.window.id(), id) {
            return;
        }
        if exposes(&event) {
            r.exposed = true;
            r.window.request_redraw();
        }
        match event {
            WindowEvent::CloseRequested => {
                r.remember_placement(event_loop);
                event_loop.exit();
            }
            WindowEvent::Destroyed => event_loop.exit(),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                r.relayout();
                r.track_window();
            }
            WindowEvent::Moved(_) => {
                r.measure_refresh();
                r.track_window();
            }
            WindowEvent::Occluded(o) => {
                r.occluded = o;
                r.track_window();
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = r.redraw(event_loop, dump.as_deref(), shot.as_deref()) {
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
                // pointer px count from the grid's top left, inside the padding (as kitty's)
                let (x, y) = r.screen.metrics.inset;
                let ev = r
                    .mouse
                    .moved((position.x - f64::from(x), position.y - f64::from(y)), r.cell());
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
            WindowEvent::Focused(true) => {
                r.backdrop.set_focused(true);
                r.dirty = true;
            }
            WindowEvent::Focused(false) => {
                r.backdrop.set_focused(false);
                r.dirty = true;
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
        // a replaced window goes here, outside its own events
        r.retired = None;
        r.dirty |= r.session.pump(&mut r.app);
        // a vsync-paced loop ticks the clock at its frames instead
        let paced = r.paced();
        if let Some(link) = &r.link {
            link.set_running(paced);
        }
        if !paced {
            r.dirty |= r.session.tick(&mut r.app);
        }
        // a display link wakes the loop at each vsync ([`UserEvent::Vsync`]); without one the present paces it
        let paced = paced && r.link.is_none();
        // kitty's in-band resize only; the window reports its own size
        r.app.resize_pending = false;
        r.apply_effects();
        if r.app.quit || terminate_requested() {
            r.remember_placement(event_loop);
            event_loop.exit();
            return;
        }
        let now = Instant::now();
        // a graph step held by the scroll cap shows at a later frame, as an animation does
        let animating = r.app.animating || r.screen.needs_sync() || r.retry;
        if redraw_due(animating, r.last_draw, now) {
            r.dirty = true;
        }
        // the window system started or stopped offering blur (Xwayland come up, transparency effects toggled)
        if r.app.window_blur != Some(r.backdrop.available()) {
            r.dirty = true;
        }
        // a screenshot request is served at a redraw, even of a frame that never changes (`--demo=still`)
        let shot = self.shot.as_deref();
        if shot.is_some_and(|p| shot_request(p).exists()) {
            r.dirty = true;
        }
        // a held screen presents nothing, so the paced loop waits too
        let paced = paced && !shot.is_some_and(|p| shot_hold(p).exists());
        let vsync_wait = paced_redraw_at(paced, r.last_present, r.refresh).filter(|&t| t > now);
        if r.dirty || (paced && vsync_wait.is_none()) {
            r.window.request_redraw();
        }
        let wait = next_wait(&Waits {
            now,
            tick: r.session.tick_deadline(&r.app),
            animating,
        });
        let wait = if shot.is_some() { wait.min(SHOT_POLL) } else { wait };
        let wait = vsync_wait.map_or(wait, |t| wait.min(t - now));
        event_loop.set_control_flow(ControlFlow::WaitUntil(now + wait));
    }
}

/// Opens the window and runs until the user quits, the window closes or (Unix) a termination
/// signal arrives.
pub fn run(args: crate::Args) -> io::Result<()> {
    #[cfg(unix)]
    loadout_kitty::signals::install();
    let path = crate::settings::default_path().filter(|_| !crate::demo::active());
    let loaded = path.as_deref().map(Settings::load).unwrap_or_default();
    let event_loop = EventLoop::<UserEvent>::with_user_event().build().map_err(gui_error)?;
    let mut gui = Gui {
        loaded: Some(loaded),
        settings_path: path,
        page: args.page,
        transparency: args.transparency,
        blur: args.blur,
        theme: args.theme,
        proxy: event_loop.create_proxy(),
        dump: std::env::var_os(DUMP_ENV).filter(|v| !v.is_empty()).map(PathBuf::from),
        shot: std::env::var_os(SHOT_ENV).filter(|v| !v.is_empty()).map(PathBuf::from),
        running: None,
        error: None,
    };
    let result = event_loop.run_app(&mut gui).map_err(gui_error);
    // the loop ended without `exiting` (an error out of it): the display is closed, so the blur's Wayland
    // objects on it are left alone
    if let Some(r) = gui.running.take() {
        #[cfg(all(unix, not(target_os = "macos")))]
        std::mem::forget(r.backdrop);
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
    fn the_window_icon_decodes() {
        let (rgba, w, h) = decode_icon(ICON).unwrap();
        assert_eq!((w, h, rgba.len()), (64, 64, 64 * 64 * 4));
        assert!(window_icon().is_some());
    }

    #[test]
    fn a_failing_dump_write_is_reported_once_and_retried() {
        let dir = std::env::temp_dir().join(format!("loadout-dumpfail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // the dump path is a directory: every write fails
        let path = dir.join("dump.txt");
        std::fs::create_dir_all(&path).unwrap();
        let mut w = DumpWriter::default();
        let first = w.write(&path, "frame: 1\n");
        assert!(
            first.is_some_and(|m| m.contains("gui dump")),
            "the first failure is reported"
        );
        for n in 2..10 {
            assert_eq!(
                w.write(&path, &format!("frame: {n}\n")),
                None,
                "later failures are quiet"
            );
        }
        // the path becomes writable: the next frame's dump goes through, and a new failure is
        // reported again
        std::fs::remove_dir_all(&path).unwrap();
        let _ = std::fs::remove_file(dir.join("dump.txt.tmp"));
        assert_eq!(w.write(&path, "frame: 10\n"), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "frame: 10\n");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir_all(&path).unwrap();
        assert!(
            w.write(&path, "frame: 11\n").is_some(),
            "reported again after a success"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fail_gpu_after_seam() {
        assert_eq!(fail_gpu_after(None).unwrap(), None);
        assert_eq!(fail_gpu_after(Some("")).unwrap(), None);
        assert_eq!(fail_gpu_after(Some("3")).unwrap(), Some(3));
        assert!(fail_gpu_after(Some("soon")).is_err());
    }

    #[test]
    fn a_failed_read_back_skips_the_shot_and_keeps_the_request() {
        let dir = std::env::temp_dir().join(format!("loadout-shotfail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shot = dir.join("shot.png");
        // no request: nothing read
        let read = std::cell::Cell::new(false);
        let none = shot_or_failure(&shot, || {
            read.set(true);
            Ok(paint::Canvas::new(1, 1))
        });
        assert_eq!(none.unwrap(), None);
        assert!(!read.get(), "no request, no read back");
        std::fs::write(shot_request(&shot), "").unwrap();
        let failed = shot_or_failure(&shot, || Err(io::Error::other("device lost"))).unwrap();
        assert!(
            failed.is_some_and(|r| r.contains("device lost")),
            "the failure is returned, not raised"
        );
        assert!(shot_request(&shot).exists(), "the request waits for the next frame");
        assert!(!shot.exists());
        // the next frame (on the CPU painter) serves it
        assert_eq!(shot_or_failure(&shot, || Ok(paint::Canvas::new(2, 2))).unwrap(), None);
        assert!(shot.exists() && !shot_request(&shot).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_lost_device_wakes_the_event_loop_once() {
        let r = golden::test_renderer();
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let w = wakes.clone();
        r.on_failure(Arc::new(move || {
            w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 0);
        // lost while idle: the callback alone (no redraw) wakes the loop
        r.destroy_device();
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1, "woken by the loss");
        assert!(r.failure().is_some());
        r.fail("again".into());
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1, "once");
    }

    #[test]
    fn a_refused_present_retries_at_the_animation_frame() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        // just drawn and refused: not before the animation frame
        assert!(!redraw_due(true, Some(t0), at(0)));
        assert!(!redraw_due(true, Some(t0), at(32)));
        assert!(redraw_due(true, Some(t0), at(33)));
        assert!(redraw_due(true, None, t0), "nothing drawn yet");
        assert!(!redraw_due(false, Some(t0), at(1000)), "nothing to retry");
        // a surface answering occluded every frame: at most one redraw per animation frame
        let mut last = Some(t0);
        let mut draws = 0;
        for ms in 0..1000 {
            if redraw_due(true, last, at(ms)) {
                draws += 1;
                last = Some(at(ms));
            }
        }
        assert!(draws <= 1000 / 33 + 1, "{draws} redraws in a second");
    }

    #[test]
    fn graph_frames_land_on_a_steady_vsync_cadence() {
        let ms = Duration::from_millis;
        // the vsyncs at which the clock ticks, over a second of `hz` presents at an `interval`
        let ticks = |hz: f64, interval: Duration| {
            let refresh = Duration::from_secs_f64(1.0 / hz);
            let mut last: Option<Duration> = None;
            let mut at = Vec::new();
            for i in 0..hz as u32 {
                let t = refresh * i;
                if last.is_none_or(|l| graph_frame_due(t - l, interval, refresh)) {
                    last = Some(t);
                    at.push(i);
                }
            }
            at.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>()
        };
        // the 34 ms of 30 fps: every other vsync at 60 Hz, every fourth at 120 Hz, never drifting
        assert!(ticks(60.0, ms(34)).iter().all(|&n| n == 2));
        assert!(ticks(120.0, ms(34)).iter().all(|&n| n == 4));
        // 60 fps (17 ms): every vsync at 60 Hz, every other at 120 Hz
        assert!(ticks(60.0, ms(17)).iter().all(|&n| n == 1));
        assert!(ticks(120.0, ms(17)).iter().all(|&n| n == 2));
        // the 67 ms cap of a slow scroll: every fourth vsync at 60 Hz
        assert!(ticks(60.0, ms(67)).iter().all(|&n| n == 4));
    }

    #[test]
    fn a_paced_loop_never_draws_faster_than_twice_the_refresh() {
        let t0 = Instant::now();
        let refresh = Duration::from_micros(16_667);
        // a present that returned at once (no vsync wait): the next frame waits half a refresh
        assert_eq!(paced_redraw_at(true, Some(t0), refresh), Some(t0 + refresh / 2));
        assert_eq!(
            paced_redraw_at(true, None, refresh),
            None,
            "nothing presented yet: draw now"
        );
        assert_eq!(paced_redraw_at(false, Some(t0), refresh), None, "the timer paces it");
    }

    #[test]
    fn a_frame_shows_at_the_vsync_after_the_last_present() {
        let t0 = Instant::now();
        let refresh = Duration::from_micros(16_667);
        let us = Duration::from_micros;
        // the redraw may start just after the present returned or late in the frame: the same vsync
        for start in [100, 4_000, 9_000, 15_000] {
            assert_eq!(shown_at(Some(t0), t0 + us(start), refresh), t0 + refresh, "{start}");
        }
        // no present lately (the timer paced the last frames): now
        let late = t0 + refresh * 3;
        assert_eq!(shown_at(Some(t0), late, refresh), late);
        assert_eq!(shown_at(None, t0, refresh), t0);
        // two frames from redraws at either end of their frames still show two vsyncs apart
        let first = shown_at(Some(t0), t0 + us(500), refresh);
        let p2 = t0 + refresh * 2;
        assert_eq!(shown_at(Some(p2), p2 + us(14_000), refresh) - first, refresh * 2);
    }

    #[test]
    fn graph_frames_count_whole_refreshes_without_drifting() {
        let t0 = Instant::now();
        let ms = |v: u64| Duration::from_micros(v * 1000);
        let refresh = Duration::from_micros(16_667);
        let interval = ms(34);
        let r_ns = refresh.as_nanos() as u64;
        assert_eq!(
            next_graph_frame(None, t0, 5_000, None, interval, refresh),
            Some(5_000),
            "the first frame: real time"
        );
        let last = GraphFrame { at: t0, ns: 5_000 };
        // one refresh later is not the next frame of a 34 ms clock; two are, give or take a few ms
        assert_eq!(
            next_graph_frame(Some(last), t0 + refresh, 0, None, interval, refresh),
            None
        );
        for jitter in [0i64, 4, -4, 7, -7] {
            let shows = t0 + Duration::from_micros((33_334 + jitter * 1000) as u64);
            let real = 5_000 + 2 * r_ns;
            assert_eq!(
                next_graph_frame(Some(last), shows, real, None, interval, refresh),
                Some(5_000 + 2 * r_ns)
            );
        }
        // a display slower than it reports (59.9 Hz against 60): a long run of frames, each counted from when the
        // last one really showed, stays two refreshes apart; a grid of whole reported refreshes would slip a frame
        let true_refresh = Duration::from_secs_f64(1.0 / 59.9);
        let mut last = GraphFrame { at: t0, ns: 0 };
        for i in 1..=2000u32 {
            let shows = t0 + true_refresh * (2 * i);
            let real = (true_refresh * (2 * i)).as_nanos() as u64;
            let ns = next_graph_frame(Some(last), shows, real, None, interval, refresh);
            assert!(ns.is_some(), "frame {i} two true refreshes on was not taken");
            last = GraphFrame {
                at: shows,
                ns: ns.unwrap(),
            };
            assert!(
                last.ns.abs_diff(real) <= r_ns,
                "frame {i}: the clock strayed from real time"
            );
        }
        // a timer tick since (the window hidden a moment): never before it, so no gap is counted twice
        let last = GraphFrame { at: t0, ns: 5_000 };
        let ticked = Some(5_000 + 3 * r_ns);
        let shows = t0 + refresh * 2;
        assert_eq!(
            next_graph_frame(Some(last), shows, 5_000 + 2 * r_ns, ticked, interval, refresh),
            ticked
        );
        assert_eq!(next_graph_frame(None, t0, 5_000, ticked, interval, refresh), ticked);
    }

    #[test]
    fn vsync_pacing_needs_a_gpu_present_that_can_block() {
        let ok = Pacing {
            gpu: true,
            hidden: false,
            retry: false,
            scrolling: true,
        };
        assert!(paced(&ok));
        assert!(
            !paced(&Pacing { gpu: false, ..ok }),
            "softbuffer does not wait for vsync"
        );
        assert!(
            !paced(&Pacing { hidden: true, ..ok }),
            "a hidden or minimised window may not wait"
        );
        assert!(
            !paced(&Pacing { retry: true, ..ok }),
            "a refusing surface retries on the timer"
        );
        assert!(
            !paced(&Pacing { scrolling: false, ..ok }),
            "no graph scrolls (clock stopped, no graph on the page)"
        );
    }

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
            assert!(!skip_present(d, true, false, false, 0), "{d}: the first frame");
        }
        // a redraw the window system asked for: AppKit's display pass after a presented resize is skipped (the
        // Metal layer keeps its contents); elsewhere it presents
        assert!(skip_present("appkit", false, false, false, 1));
        assert!(
            !skip_present("appkit", false, false, true, 1),
            "appkit: an expose is pending"
        );
        assert!(
            !skip_present("wayland", false, false, false, 1),
            "wayland: the window system asked"
        );
        assert!(
            !skip_present("win32", false, false, false, 1),
            "win32: the window system asked"
        );
        // X11: a plain Expose may hide in a merged redraw request, so every redraw presents
        assert!(!skip_present("x11", true, false, false, 1), "x11 always presents");
        assert!(
            !skip_present("other", true, false, false, 1),
            "an unknown display always presents"
        );
    }

    #[test]
    fn only_win32_replaces_the_window_on_fallback() {
        assert!(replaces_window("win32"));
        for d in ["x11", "wayland", "appkit", "other"] {
            assert!(!replaces_window(d), "{d}");
        }
    }

    #[test]
    fn a_replacement_window_carries_the_old_ones_state() {
        let state = WindowState {
            title: crate::APP_NAME.into(),
            inner: PhysicalSize::new(2560, 1600),
            position: Some(PhysicalPosition::new(62, -7)),
            maximized: true,
            fullscreen: None,
            focused: true,
            cursor: CursorIcon::Pointer,
        };
        let a = replacement_attributes(&state);
        assert_eq!(a.title, crate::APP_NAME);
        assert_eq!(a.inner_size, Some(PhysicalSize::new(2560, 1600).into()));
        assert_eq!(a.position, Some(PhysicalPosition::new(62, -7).into()));
        assert!(a.maximized);
        assert!(a.active);
        assert_eq!(a.min_inner_size, window_attributes().min_inner_size);
        assert_eq!(a.cursor, CursorIcon::Pointer.into());
        let a = replacement_attributes(&WindowState {
            position: None,
            maximized: false,
            focused: false,
            ..state
        });
        assert_eq!(a.position, None);
        assert!(!a.maximized);
        assert!(!a.active);
    }

    #[test]
    fn events_of_a_replaced_window_are_ignored() {
        let (old, new) = (WindowId::from(1), WindowId::from(2));
        assert!(for_current(new, new));
        assert!(
            !for_current(new, old),
            "the old window's Destroyed must not end the GUI"
        );
    }

    #[test]
    fn dump_format() {
        let rows = vec!["LOADOUT".to_string(), String::new(), "x".to_string()];
        let t = dump_text(
            &DumpHeader {
                display: "appkit",
                renderer: "gpu Metal Apple M1",
                transparent: true,
                blur: Some((3, 0)),
                grid: (110, 34),
                images: vec![(2, 7, 46, 6), (50, 3, 10, 1)],
                cell: ((17, 35), (9, 9)),
                px: (1280, 800),
                scale: 2.0,
                frame: 3,
            },
            &rows,
        );
        assert_eq!(
            t,
            "display: appkit\nrenderer: gpu Metal Apple M1\ntransparent: yes\nblur: available, level 3, shown 0\nsize: 110x34 1280x800 scale 2\n\
             cell: 17x35 at 9,9\nimages: 2,7 46x6 50,3 10x1\nframe: 3\nLOADOUT\n\nx\n"
        );
        let dir = std::env::temp_dir().join(format!("loadout-dump-{}", std::process::id()));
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
        let dir = std::env::temp_dir().join(format!("loadout-shot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shot = dir.join("shot.png");
        assert_eq!(shot_request(&shot), dir.join("shot.png.req"));
        assert_eq!(shot_hold(&shot), dir.join("shot.png.hold"));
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
        // kitty's cells (macOS 9×16, else 8×17) + 2 px padding at 1x; 17×35 + 4 px at 2x
        let one = if cfg!(target_os = "macos") {
            (141, 49)
        } else {
            (159, 46)
        };
        assert_eq!(fonts.metrics(1.0).grid(physical((1280.0, 800.0), 1.0)), one);
        assert_eq!(fonts.metrics(2.0).grid(physical((1280.0, 800.0), 2.0)), (150, 45));
    }
}
