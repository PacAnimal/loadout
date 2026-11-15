//! Terminal lifecycle: raw mode, alternate screen, kitty protocols, restore on exit, panic and
//! SIGTERM; plus the raw input thread.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::Sender;
use crossterm::terminal;
use insider_kitty::caps::{self, Caps};
use insider_kitty::input::{ESC_TIMEOUT, Event, Parser};
use insider_kitty::term::{PointerShape, pointer_shape, window_title};
use insider_kitty::tty::{Tty, WinSize};
use insider_kitty::{keyboard, mouse};

use crate::gfx::Gfx;

static RESTORE: Mutex<String> = Mutex::new(String::new());
static ACTIVE: AtomicBool = AtomicBool::new(false);
static TERMINATE: AtomicBool = AtomicBool::new(false);
static RESIZED: AtomicBool = AtomicBool::new(false);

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
    s.push_str(mouse::FOCUS_OFF);
    s.push_str(mouse::BRACKETED_PASTE_OFF);
    s.push_str(&mouse::disable());
    if caps.kitty_keyboard.is_some() {
        s.push_str(&keyboard::pop(1));
    }
    s
}

/// Enters raw mode and the alternate screen, detects capabilities and enables input modes.
pub fn setup() -> io::Result<Session> {
    terminal::enable_raw_mode()?;
    ACTIVE.store(true, Ordering::SeqCst);
    install_panic_hook();
    signals::install();
    let mut out = io::stdout();
    crossterm::execute!(out, terminal::EnterAlternateScreen, crossterm::cursor::Hide)?;
    let detected = caps::detect(caps::DETECT_TIMEOUT).unwrap_or_default();
    let caps = detected.caps;
    let mut s = String::new();
    if caps.kitty_keyboard.is_some() {
        s.push_str(&keyboard::push(keyboard::DEFAULT_FLAGS));
    }
    s.push_str(&mouse::enable(caps.use_pixel_mouse()));
    s.push_str(mouse::BRACKETED_PASTE_ON);
    s.push_str(mouse::FOCUS_ON);
    s.push_str(&window_title("insider"));
    out.write_all(s.as_bytes())?;
    out.flush()?;
    if let Ok(mut r) = RESTORE.lock() {
        *r = restore_sequence(&caps);
    }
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
    TERMINATE.load(Ordering::SeqCst)
}

/// SIGWINCH arrived since the last call.
pub fn take_resized() -> bool {
    RESIZED.swap(false, Ordering::SeqCst)
}

/// Current size with pixel fields, from `TIOCGWINSZ` on the controlling terminal.
pub fn winsize() -> Option<WinSize> {
    Tty::open().ok()?.winsize().ok()
}

#[cfg(unix)]
mod signals {
    use std::sync::atomic::Ordering;

    use super::{RESIZED, TERMINATE};

    const SIGHUP: i32 = 1;
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    // same number on macOS and Linux
    const SIGWINCH: i32 = 28;

    unsafe extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }

    extern "C" fn on_terminate(_: i32) {
        TERMINATE.store(true, Ordering::SeqCst);
    }

    extern "C" fn on_winch(_: i32) {
        RESIZED.store(true, Ordering::SeqCst);
    }

    pub fn install() {
        let term = on_terminate as extern "C" fn(i32) as usize;
        let winch = on_winch as extern "C" fn(i32) as usize;
        for sig in [SIGTERM, SIGHUP, SIGINT] {
            // SAFETY: libc signal(2) with a handler that only stores to an atomic (async-signal-safe).
            unsafe { signal(sig, term) };
        }
        // SAFETY: as above.
        unsafe { signal(SIGWINCH, winch) };
    }
}

#[cfg(not(unix))]
mod signals {
    pub fn install() {}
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
    pub fn start(tx: Sender<Event>, pixel_cell: Option<(u16, u16)>) -> io::Result<Self> {
        let mut tty = Tty::open()?;
        let stop = Arc::new(AtomicBool::new(false));
        let cell = Arc::new(AtomicU32::new(pack(pixel_cell)));
        let (stop2, cell2) = (Arc::clone(&stop), Arc::clone(&cell));
        let thread = thread::Builder::new().name("insider-input".into()).spawn(move || {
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
                    Err(_) => break,
                };
                for e in events {
                    if tx.send(e).is_err() {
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
        assert!(!plain.contains("\x1b[<1u"));
        c.kitty_keyboard = Some(0);
        c.kitty_graphics = true;
        let k = restore_sequence(&c);
        assert!(k.contains("\x1b[<1u"));
        assert!(k.contains("a=d"));
    }
}
