//! Terminal lifecycle: raw mode, alternate screen, kitty protocols, restore on exit, panic and
//! SIGTERM; plus the raw input thread.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::Sender;
use crossterm::terminal;
use loadout_kitty::caps::{self, Caps};
use loadout_kitty::input::{ESC_TIMEOUT, Event, Parser};
use loadout_kitty::term::{
    DEFAULT_BG_RESET, DEFAULT_FG_RESET, PointerShape, TITLE_POP, TITLE_PUSH, default_bg, default_fg, pointer_shape,
    window_title,
};
use loadout_kitty::tty::{Tty, WinSize};
use loadout_kitty::{keyboard, mouse, signals};

use crate::gfx::Gfx;
use crate::tui::LoopEvent;

static RESTORE: Mutex<String> = Mutex::new(String::new());
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// What `setup` turned on; `restore` undoes it in reverse.
pub struct Session {
    pub caps: Caps,
    /// input that arrived during detection
    pub early_events: Vec<Event>,
}

fn restore_sequence(caps: &Caps) -> String {
    let mut s = String::new();
    if caps.kitty_graphics {
        s.push_str(&Gfx::delete_all());
    }
    if caps.pointer_shapes {
        s.push_str(&pointer_shape(PointerShape::Default));
    }
    if caps.is_kitty {
        s.push_str(mouse::IN_BAND_RESIZE_OFF);
    }
    s.push_str(mouse::FOCUS_OFF);
    s.push_str(mouse::BRACKETED_PASTE_OFF);
    s.push_str(&mouse::disable());
    if caps.kitty_keyboard.is_some() {
        s.push_str(&keyboard::pop(1));
    }
    if let Some(bg) = caps.default_bg {
        // 111 first (ignored where unsupported), then the queried colour so both kinds end on it
        s.push_str(DEFAULT_FG_RESET);
        s.push_str(DEFAULT_BG_RESET);
        s.push_str(&default_bg(bg));
    }
    s.push_str(TITLE_POP);
    s
}

/// The theme's default colours: OSC 11 background and OSC 10 foreground, only for a terminal that
/// answered the OSC 11 query (otherwise the theme paints its background explicitly).
pub fn theme_colors(caps: &Caps, bg: [u8; 3], fg: [u8; 3]) -> String {
    match caps.default_bg {
        Some(_) => default_bg(bg) + &default_fg(fg),
        None => String::new(),
    }
}

/// `bg`, `fg`: the default colours for the session ([`theme_colors`])
fn setup_sequence(caps: &Caps, bg: [u8; 3], fg: [u8; 3]) -> String {
    let mut s = theme_colors(caps, bg, fg);
    if caps.kitty_keyboard.is_some() {
        s.push_str(&keyboard::push(keyboard::DEFAULT_FLAGS));
    }
    s.push_str(&mouse::enable(caps.use_pixel_mouse()));
    s.push_str(mouse::BRACKETED_PASTE_ON);
    s.push_str(mouse::FOCUS_ON);
    if caps.is_kitty {
        s.push_str(mouse::IN_BAND_RESIZE_ON);
    }
    s.push_str(TITLE_PUSH);
    s.push_str(&window_title(crate::APP_NAME));
    s
}

/// Enters raw mode and the alternate screen, detects capabilities and enables input modes.
/// `bg` and `fg` become the terminal default colours for the session.
pub fn setup(bg: [u8; 3], fg: [u8; 3]) -> io::Result<Session> {
    terminal::enable_raw_mode()?;
    ACTIVE.store(true, Ordering::SeqCst);
    install_panic_hook();
    signals::install();
    let mut out = io::stdout();
    crossterm::execute!(out, terminal::EnterAlternateScreen, crossterm::cursor::Hide)?;
    let detected = caps::detect(caps::DETECT_TIMEOUT).unwrap_or_default();
    let caps = detected.caps;
    // armed before writing so a failed write or flush still gets undone
    if let Ok(mut r) = RESTORE.lock() {
        *r = restore_sequence(&caps);
    }
    out.write_all(setup_sequence(&caps, bg, fg).as_bytes())?;
    out.flush()?;
    Ok(Session {
        caps,
        early_events: detected.events,
    })
}

/// Undoes `setup`. Idempotent; safe from the panic hook.
pub fn restore() {
    if !ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let mut out = io::stdout();
    let seq = RESTORE.lock().map(|s| s.clone()).unwrap_or_default();
    let _ = out.write_all(seq.as_bytes());
    let _ = crossterm::execute!(out, crossterm::cursor::Show, terminal::LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
    let _ = out.flush();
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        prev(info);
    }));
}

/// SIGTERM, SIGHUP or SIGINT arrived.
pub fn terminate_requested() -> bool {
    signals::terminate_requested()
}

/// SIGWINCH arrived since the last call.
pub fn take_resized() -> bool {
    signals::take_resized()
}

/// Current size with pixel fields, from `TIOCGWINSZ` on the controlling terminal.
pub fn winsize() -> Option<WinSize> {
    Tty::open().ok()?.winsize().ok()
}

fn pack(cell: Option<(u16, u16)>) -> u32 {
    cell.map_or(0, |(w, h)| (u32::from(w) << 16) | u32::from(h))
}

fn unpack(v: u32) -> Option<(u16, u16)> {
    (v != 0).then_some(((v >> 16) as u16, (v & 0xffff) as u16))
}

/// The raw input reader thread: tty bytes → parser → events.
pub struct Input {
    stop: Arc<AtomicBool>,
    cell: Arc<AtomicU32>,
    thread: Option<JoinHandle<()>>,
}

impl Input {
    /// `pixel_cell`: cell size for SGR-pixel mouse conversion, `None` when pixel mouse is off.
    /// Ends with [`LoopEvent::Closed`] on a read error or hang-up.
    pub fn start(tx: Sender<LoopEvent>, pixel_cell: Option<(u16, u16)>) -> io::Result<Self> {
        let mut tty = Tty::open()?;
        let stop = Arc::new(AtomicBool::new(false));
        let cell = Arc::new(AtomicU32::new(pack(pixel_cell)));
        let (stop2, cell2) = (Arc::clone(&stop), Arc::clone(&cell));
        let thread = thread::Builder::new().name("loadout-input".into()).spawn(move || {
            let mut parser = Parser::new();
            let mut cur = cell2.load(Ordering::Relaxed);
            parser.set_pixel_mouse(unpack(cur));
            let mut buf = [0u8; 4096];
            while !stop2.load(Ordering::Relaxed) {
                let c = cell2.load(Ordering::Relaxed);
                if c != cur {
                    cur = c;
                    parser.set_pixel_mouse(unpack(c));
                }
                let pending = parser.has_pending();
                let wait = if pending {
                    ESC_TIMEOUT
                } else {
                    Duration::from_millis(100)
                };
                let events = match tty.read_timeout(&mut buf, wait) {
                    Ok(0) if pending => parser.flush(),
                    Ok(0) => continue,
                    Ok(n) => parser.feed(&buf[..n]),
                    Err(_) => {
                        let _ = tx.send(LoopEvent::Closed);
                        break;
                    }
                };
                for e in events {
                    if tx.send(LoopEvent::Input(e)).is_err() {
                        return;
                    }
                }
            }
        })?;
        Ok(Self {
            stop,
            cell,
            thread: Some(thread),
        })
    }

    pub fn set_pixel_cell(&self, cell: Option<(u16, u16)>) {
        self.cell.store(pack(cell), Ordering::Relaxed);
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_packing() {
        assert_eq!(unpack(pack(Some((9, 18)))), Some((9, 18)));
        assert_eq!(unpack(pack(None)), None);
    }

    #[test]
    fn restore_sequence_matches_caps() {
        let mut c = Caps::default();
        let plain = restore_sequence(&c);
        assert!(plain.contains("\x1b[?1000l"));
        assert!(!plain.contains("\x1b]11"), "unknown default bg: no osc 11 / 111");
        assert!(!plain.contains("\x1b[<1u"));
        c.kitty_keyboard = Some(0);
        c.kitty_graphics = true;
        let k = restore_sequence(&c);
        assert!(k.contains("\x1b[<1u"));
        assert!(k.contains("a=d"));
        assert!(k.ends_with(TITLE_POP));
        assert!(!k.contains(mouse::IN_BAND_RESIZE_OFF));
        c.is_kitty = true;
        assert!(restore_sequence(&c).contains(mouse::IN_BAND_RESIZE_OFF));
    }

    #[test]
    fn restore_sequence_puts_back_the_known_default_bg() {
        let c = Caps {
            default_bg: Some([0xfa, 0xfa, 0xf0]),
            ..Caps::default()
        };
        assert!(
            restore_sequence(&c).ends_with("\x1b]110\x1b\\\x1b]111\x1b\\\x1b]11;#fafaf0\x1b\\\x1b[23;0t"),
            "{:?}",
            restore_sequence(&c)
        );
    }

    #[test]
    fn setup_sequence_matches_caps() {
        let mut c = Caps::default();
        let plain = setup_sequence(&c, [0x1c, 0x08, 0x03], [0xe8, 0x9b, 0x64]);
        assert!(!plain.contains("\x1b]1"), "unknown default bg: no osc 10 or 11");
        assert!(plain.contains(TITLE_PUSH));
        assert!(plain.find(TITLE_PUSH) < plain.find("\x1b]2;LoadOut"));
        assert!(!plain.contains(mouse::IN_BAND_RESIZE_ON));
        c.is_kitty = true;
        c.kitty_keyboard = Some(0);
        let k = setup_sequence(&c, [0, 0, 0], [0, 0, 0]);
        assert!(k.contains(mouse::IN_BAND_RESIZE_ON));
        assert!(k.contains(&keyboard::push(keyboard::DEFAULT_FLAGS)));
        c.default_bg = Some([0xff, 0xff, 0xff]);
        assert!(
            setup_sequence(&c, [0x1c, 0x08, 0x03], [0xe8, 0x9b, 0x64])
                .starts_with("\x1b]11;#1c0803\x1b\\\x1b]10;#e89b64\x1b\\\x1b[>")
        );
    }
}
