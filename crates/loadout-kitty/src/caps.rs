//! Terminal capability detection: one batch of queries at startup, a pure reply interpreter, env fallbacks.

use crate::graphics;
use crate::input::{Event, Parser, Reply};
use crate::keyboard;
use crate::term::{self, PointerShape};
#[cfg(unix)]
use crate::tty::Tty;
#[cfg(unix)]
use std::io;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

/// Default total time to wait for replies. Detection ends at the primary attributes reply, which every
/// terminal of note sends; this bounds only a terminal that sends none. A reply after the deadline loses
/// every capability, the theme background with them, so the bound is generous for a loaded machine.
pub const DETECT_TIMEOUT: Duration = Duration::from_secs(1);

const GRAPHICS_PROBE_ID: u32 = 31;
const SHM_PROBE_ID: u32 = 32;
const NOTIFY_PROBE_ID: &str = "loadout-probe";

/// What the terminal can do. Everything is `false` / `None` for an unknown terminal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Caps {
    pub kitty_graphics: bool,
    /// graphics via POSIX shared memory (`t=s`)
    pub graphics_shm: bool,
    /// current kitty keyboard flags when the protocol is supported
    pub kitty_keyboard: Option<u8>,
    /// OSC 66 scaled text (`s=`)
    pub text_sizing: bool,
    /// OSC 66 explicit width (`w=`)
    pub text_width: bool,
    /// SGR pixel mouse reports (mode 1016)
    pub sgr_pixel_mouse: bool,
    /// synchronized output (mode 2026)
    pub sync_output: bool,
    pub truecolor: bool,
    /// OSC 8
    pub hyperlinks: bool,
    pub clipboard_osc52: bool,
    pub notifications_osc99: bool,
    /// OSC 22
    pub pointer_shapes: bool,
    /// cell size in pixels `(w, h)`
    pub cell_px: Option<(u16, u16)>,
    /// text area size in pixels `(w, h)`
    pub window_px: Option<(u16, u16)>,
    pub is_kitty: bool,
    /// OSC 11 default background; `None` when the terminal did not answer the query
    pub default_bg: Option<[u8; 3]>,
    /// XTVERSION reply, e.g. `kitty(0.40.1)`
    pub version: Option<String>,
    /// the DA1 sentinel arrived, so the replies are complete
    pub answered: bool,
}

/// Environment hints used as a backup to replies.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Env {
    pub term: Option<String>,
    pub term_program: Option<String>,
    pub colorterm: Option<String>,
    pub kitty_window_id: Option<String>,
    pub vte_version: Option<String>,
    /// inside tmux or screen, which swallow most kitty protocols
    pub multiplexer: bool,
}

impl Env {
    pub fn from_process() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let term = var("TERM");
        let multiplexer =
            var("TMUX").is_some() || var("STY").is_some() || term.as_deref().is_some_and(|t| t.starts_with("screen"));
        Self {
            term,
            term_program: var("TERM_PROGRAM"),
            colorterm: var("COLORTERM"),
            kitty_window_id: var("KITTY_WINDOW_ID"),
            vte_version: var("VTE_VERSION"),
            multiplexer,
        }
    }

    pub fn is_kitty(&self) -> bool {
        self.term.as_deref() == Some("xterm-kitty")
            || self.kitty_window_id.is_some()
            || self
                .term_program
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case("kitty"))
    }

    fn program_is(&self, names: &[&str]) -> bool {
        self.term_program
            .as_deref()
            .is_some_and(|p| names.iter().any(|n| p.eq_ignore_ascii_case(n)))
    }

    fn truecolor(&self) -> bool {
        self.colorterm
            .as_deref()
            .is_some_and(|c| c == "truecolor" || c == "24bit")
            || self.term.as_deref().is_some_and(|t| t.ends_with("-direct"))
    }
}

/// Terminal size from `TIOCGWINSZ`; pixel fields are 0 when the terminal does not report them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WinSize {
    pub cols: u16,
    pub rows: u16,
    pub px_width: u16,
    pub px_height: u16,
}

impl WinSize {
    /// Cell size in pixels, if the terminal reports pixel dimensions.
    pub fn cell_px(&self) -> Option<(u16, u16)> {
        if self.cols == 0 || self.rows == 0 {
            return None;
        }
        let (w, h) = (self.px_width / self.cols, self.px_height / self.rows);
        (w > 0 && h > 0).then_some((w, h))
    }
}

impl Caps {
    /// Interprets replies to [`queries`] (in arrival order) together with env hints.
    pub fn from_replies(replies: &[Reply], env: &Env) -> Self {
        let mut c = Caps::default();
        let mut cprs = Vec::new();
        let mut text_area_cells = None;
        for r in replies {
            match r {
                Reply::PrimaryAttributes(_) => c.answered = true,
                Reply::KeyboardFlags(f) => c.kitty_keyboard = Some(*f),
                Reply::Graphics(g) if g.id == Some(GRAPHICS_PROBE_ID) => c.kitty_graphics = g.ok,
                Reply::Graphics(g) if g.id == Some(SHM_PROBE_ID) => c.graphics_shm = g.ok,
                Reply::CellSize { width, height } if *width > 0 && *height > 0 => c.cell_px = Some((*width, *height)),
                Reply::WindowSize { width, height } if *width > 0 && *height > 0 => {
                    c.window_px = Some((*width, *height))
                }
                Reply::TextAreaCells { cols, rows } if *cols > 0 && *rows > 0 => text_area_cells = Some((*cols, *rows)),
                Reply::Mode {
                    mode: 2026,
                    private: true,
                    state,
                } => c.sync_output = state.is_supported(),
                Reply::Mode {
                    mode: 1016,
                    private: true,
                    state,
                } => c.sgr_pixel_mouse = state.is_supported(),
                Reply::CursorPosition { col, .. } => cprs.push(*col),
                Reply::Osc { code: 22, data } => c.pointer_shapes = data.split(',').next() == Some("1"),
                Reply::Osc { code: 99, data } => {
                    c.notifications_osc99 |= data.contains(&format!("i={NOTIFY_PROBE_ID}")) && data.contains("p=?")
                }
                Reply::Version(v) => c.version = Some(v.clone()),
                Reply::DefaultBg(rgb) => c.default_bg = Some(*rgb),
                _ => {}
            }
        }
        // each text-sizing probe starts at column 1 and prints a 2-cell space
        c.text_width = cprs.first() == Some(&3);
        c.text_sizing = cprs.get(1) == Some(&3);
        c.graphics_shm &= c.kitty_graphics;
        if c.cell_px.is_none()
            && let (Some((w, h)), Some((cols, rows))) = (c.window_px, text_area_cells)
        {
            c.cell_px = Some((w / cols, h / rows)).filter(|&(w, h)| w > 0 && h > 0);
        }

        let version_kitty = c.version.as_deref().is_some_and(|v| v.starts_with("kitty"));
        c.is_kitty = version_kitty || (env.is_kitty() && !env.multiplexer);
        if !c.answered && c.is_kitty {
            // no replies at all: trust the environment for long-standing kitty features
            c.kitty_graphics = true;
            c.kitty_keyboard.get_or_insert(0);
            c.sync_output = true;
            c.sgr_pixel_mouse = true;
            c.pointer_shapes = true;
            c.notifications_osc99 = true;
        }
        let modern = env.program_is(&["WezTerm", "iTerm.app", "ghostty", "vscode", "Hyper", "rio"])
            || env.vte_version.is_some()
            || env
                .term
                .as_deref()
                .is_some_and(|t| t.contains("ghostty") || t.contains("wezterm") || t == "foot");
        c.truecolor = c.is_kitty || env.truecolor() || modern;
        c.hyperlinks = c.is_kitty || modern;
        c.clipboard_osc52 = c.is_kitty || (modern && env.vte_version.is_none());
        c
    }

    /// Fills `cell_px` / `window_px` from `TIOCGWINSZ` when the replies did not provide them.
    pub fn apply_winsize(&mut self, ws: WinSize) {
        if self.cell_px.is_none() {
            self.cell_px = ws.cell_px();
        }
        if self.window_px.is_none() && ws.px_width > 0 && ws.px_height > 0 {
            self.window_px = Some((ws.px_width, ws.px_height));
        }
    }

    /// Pixel mouse is only useful when the cell size is known for conversion.
    pub fn use_pixel_mouse(&self) -> bool {
        self.sgr_pixel_mouse && self.cell_px.is_some()
    }
}

/// The detection query batch, ending with the DA1 sentinel. `shm_name` adds the shared-memory probe.
pub fn queries(shm_name: Option<&str>) -> String {
    let mut q = String::new();
    // text-sizing probes: width then scale, each from column 1, then erase
    q.push_str("\r\x1b]66;w=2; \x1b\\\x1b[6n");
    q.push_str("\r\x1b]66;s=2; \x1b\\\x1b[6n");
    q.push_str("\r\x1b[K");
    q.push_str(keyboard::QUERY);
    q.push_str(&format!("\x1b_Gi={GRAPHICS_PROBE_ID},s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\"));
    if let Some(name) = shm_name {
        q.push_str(&graphics::shm_probe(SHM_PROBE_ID, name));
    }
    q.push_str("\x1b[16t\x1b[14t\x1b[18t");
    q.push_str("\x1b[?2026$p\x1b[?1016$p");
    q.push_str(&term::pointer_query(&[PointerShape::Default]));
    q.push_str(&term::notify_query(NOTIFY_PROBE_ID));
    q.push_str(term::DEFAULT_BG_QUERY);
    q.push_str("\x1b[>q");
    q.push_str("\x1b[c");
    q
}

/// Detection outcome; `events` holds any user input that arrived interleaved with the replies.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Detected {
    pub caps: Caps,
    pub events: Vec<Event>,
    /// the parser used for the replies, possibly holding a partial sequence; keep feeding it.
    /// pixel mouse is already configured from `caps`.
    pub parser: Parser,
}

/// Queries the terminal on `/dev/tty`. Call with raw mode on, inside the alternate screen.
#[cfg(unix)]
pub fn detect(timeout: Duration) -> io::Result<Detected> {
    let mut tty = Tty::open()?;
    detect_on(&mut tty, timeout, &Env::from_process())
}

/// Like [`detect`] on an already opened tty.
#[cfg(unix)]
pub fn detect_on(tty: &mut Tty, timeout: Duration, env: &Env) -> io::Result<Detected> {
    let shm = graphics::SharedMemory::create(&[0, 0, 0]).ok();
    let result = exchange(tty, timeout, &queries(shm.as_ref().map(|s| s.name())));
    if let Some(s) = shm {
        // the terminal unlinks on success; clean up otherwise
        s.unlink();
    }
    let (replies, events, mut parser) = result?;
    let mut caps = Caps::from_replies(&replies, env);
    if let Ok(ws) = tty.winsize() {
        caps.apply_winsize(ws);
    }
    parser.cancel_cpr();
    if caps.use_pixel_mouse() {
        parser.set_pixel_mouse(caps.cell_px);
    }
    Ok(Detected { caps, events, parser })
}

#[cfg(unix)]
type Exchange = (Vec<Reply>, Vec<Event>, Parser);

#[cfg(unix)]
fn exchange(tty: &mut Tty, timeout: Duration, queries: &str) -> io::Result<Exchange> {
    tty.write_all(queries.as_bytes())?;
    let deadline = Instant::now() + timeout;
    let mut parser = Parser::new();
    for _ in 0..queries.matches("\x1b[6n").count() {
        parser.expect_cpr();
    }
    let mut replies = Vec::new();
    let mut events = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        // sleeps in select/poll until data or the deadline
        let n = tty.read_timeout(&mut buf, left)?;
        if n == 0 {
            continue;
        }
        let mut done = false;
        for e in parser.feed(&buf[..n]) {
            match e {
                Event::Reply(r) => {
                    done |= matches!(r, Reply::PrimaryAttributes(_));
                    replies.push(r);
                }
                other => events.push(other),
            }
        }
        if done {
            break;
        }
    }
    Ok((replies, events, parser))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{GraphicsReply, ModeState};

    fn g(id: u32, ok: bool) -> Reply {
        Reply::Graphics(GraphicsReply {
            id: Some(id),
            number: None,
            placement: None,
            ok,
            message: if ok { "OK".into() } else { "EINVAL:bad".into() },
        })
    }

    fn mode(mode: u32, state: ModeState) -> Reply {
        Reply::Mode {
            mode,
            private: true,
            state,
        }
    }

    fn kitty_env() -> Env {
        Env {
            term: Some("xterm-kitty".into()),
            kitty_window_id: Some("1".into()),
            ..Env::default()
        }
    }

    fn kitty_replies() -> Vec<Reply> {
        vec![
            Reply::CursorPosition { row: 10, col: 3 },
            Reply::CursorPosition { row: 10, col: 3 },
            Reply::KeyboardFlags(0),
            g(31, true),
            g(32, true),
            Reply::CellSize { width: 10, height: 21 },
            Reply::WindowSize {
                width: 1200,
                height: 840,
            },
            Reply::TextAreaCells { cols: 120, rows: 40 },
            mode(2026, ModeState::Reset),
            mode(1016, ModeState::Reset),
            Reply::Osc {
                code: 22,
                data: "1".into(),
            },
            Reply::Osc {
                code: 99,
                data: "i=loadout-probe:p=?;a=focus,report:o=always:u=0,1,2:p=title,body".into(),
            },
            Reply::DefaultBg([0x1e, 0x1e, 0x2e]),
            Reply::Version("kitty(0.42.0)".into()),
            Reply::PrimaryAttributes(vec![62, 22]),
        ]
    }

    #[test]
    fn real_kitty_has_everything() {
        let c = Caps::from_replies(&kitty_replies(), &kitty_env());
        assert_eq!(
            c,
            Caps {
                kitty_graphics: true,
                graphics_shm: true,
                kitty_keyboard: Some(0),
                text_sizing: true,
                text_width: true,
                sgr_pixel_mouse: true,
                sync_output: true,
                truecolor: true,
                hyperlinks: true,
                clipboard_osc52: true,
                notifications_osc99: true,
                pointer_shapes: true,
                cell_px: Some((10, 21)),
                window_px: Some((1200, 840)),
                is_kitty: true,
                default_bg: Some([0x1e, 0x1e, 0x2e]),
                version: Some("kitty(0.42.0)".into()),
                answered: true,
            }
        );
        assert!(c.use_pixel_mouse());
    }

    #[test]
    fn kitty_replies_without_env_still_detect_kitty() {
        let c = Caps::from_replies(&kitty_replies(), &Env::default());
        assert!(c.is_kitty && c.kitty_graphics && c.truecolor);
    }

    #[test]
    fn da1_only_is_all_false() {
        let c = Caps::from_replies(&[Reply::PrimaryAttributes(vec![1, 2])], &Env::default());
        assert_eq!(
            c,
            Caps {
                answered: true,
                ..Caps::default()
            }
        );
        assert!(!c.use_pixel_mouse());
    }

    #[test]
    fn nothing_at_all_is_all_false() {
        assert_eq!(Caps::from_replies(&[], &Env::default()), Caps::default());
    }

    #[test]
    fn env_only_kitty_hints() {
        let c = Caps::from_replies(&[], &kitty_env());
        assert!(c.is_kitty);
        assert!(c.kitty_graphics);
        assert_eq!(c.kitty_keyboard, Some(0));
        assert!(c.sync_output && c.sgr_pixel_mouse && c.truecolor && c.hyperlinks && c.clipboard_osc52);
        assert!(!c.graphics_shm && !c.text_sizing);
        assert!(!c.answered);
    }

    #[test]
    fn env_kitty_but_da1_only_trusts_replies() {
        let c = Caps::from_replies(&[Reply::PrimaryAttributes(vec![62])], &kitty_env());
        assert!(c.is_kitty && c.truecolor);
        assert!(!c.kitty_graphics && c.kitty_keyboard.is_none() && !c.sync_output);
    }

    #[test]
    fn env_kitty_inside_tmux_is_not_kitty() {
        let env = Env {
            multiplexer: true,
            ..kitty_env()
        };
        let c = Caps::from_replies(&[], &env);
        assert!(!c.is_kitty && !c.kitty_graphics);
    }

    #[test]
    fn env_truecolor_and_other_terminals() {
        let env = Env {
            colorterm: Some("truecolor".into()),
            ..Env::default()
        };
        let c = Caps::from_replies(&[Reply::PrimaryAttributes(vec![1])], &env);
        assert!(c.truecolor && !c.hyperlinks && !c.is_kitty);
        let env = Env {
            term_program: Some("WezTerm".into()),
            ..Env::default()
        };
        let c = Caps::from_replies(&[], &env);
        assert!(c.truecolor && c.hyperlinks && c.clipboard_osc52 && !c.kitty_graphics);
    }

    #[test]
    fn partial_support() {
        let replies = vec![
            Reply::CursorPosition { row: 1, col: 3 },
            Reply::CursorPosition { row: 1, col: 1 },
            g(31, true),
            g(32, false),
            mode(2026, ModeState::Set),
            mode(1016, ModeState::NotRecognized),
            Reply::Osc {
                code: 22,
                data: "0".into(),
            },
            Reply::WindowSize {
                width: 800,
                height: 600,
            },
            Reply::TextAreaCells { cols: 80, rows: 30 },
            Reply::PrimaryAttributes(vec![62]),
        ];
        let c = Caps::from_replies(&replies, &Env::default());
        assert!(c.kitty_graphics && !c.graphics_shm);
        assert!(c.text_width && !c.text_sizing);
        assert!(c.sync_output && !c.sgr_pixel_mouse && !c.pointer_shapes);
        assert_eq!(c.cell_px, Some((10, 20)));
        assert_eq!(c.kitty_keyboard, None);
    }

    #[test]
    fn shm_without_graphics_is_false() {
        let c = Caps::from_replies(&[g(32, true), Reply::PrimaryAttributes(vec![])], &Env::default());
        assert!(!c.graphics_shm);
    }

    #[test]
    fn cell_px_from_winsize() {
        let ws = WinSize {
            cols: 100,
            rows: 50,
            px_width: 1000,
            px_height: 1100,
        };
        assert_eq!(ws.cell_px(), Some((10, 22)));
        assert_eq!(WinSize::default().cell_px(), None);
        let tiny = WinSize {
            cols: 100,
            rows: 50,
            px_width: 50,
            px_height: 1100,
        };
        assert_eq!(tiny.cell_px(), None);
    }

    #[test]
    fn winsize_fallback() {
        let mut c = Caps::default();
        c.apply_winsize(WinSize {
            cols: 100,
            rows: 50,
            px_width: 1000,
            px_height: 1000,
        });
        assert_eq!(c.cell_px, Some((10, 20)));
        assert_eq!(c.window_px, Some((1000, 1000)));
    }

    #[test]
    fn replies_parse_into_caps() {
        let bytes = b"\x1b[10;3R\x1b[10;3R\x1b[?15u\x1b_Gi=31;OK\x1b\\\x1b_Gi=32;OK\x1b\\\x1b[6;20;10t\x1b[?2026;2$y\x1b[?1016;2$y\x1b]22;1\x1b\\\x1b]11;rgb:1e1e/1e1e/2e2e\x07\x1bP>|kitty(0.42.0)\x1b\\\x1b[?62;22c";
        let mut parser = Parser::new();
        parser.expect_cpr();
        parser.expect_cpr();
        let replies: Vec<Reply> = parser
            .feed(bytes)
            .into_iter()
            .filter_map(|e| match e {
                Event::Reply(r) => Some(r),
                _ => None,
            })
            .collect();
        let c = Caps::from_replies(&replies, &Env::default());
        assert!(c.answered && c.is_kitty && c.kitty_graphics && c.graphics_shm && c.text_sizing);
        assert_eq!(c.kitty_keyboard, Some(15));
        assert_eq!(c.cell_px, Some((10, 20)));
        assert_eq!(c.default_bg, Some([0x1e, 0x1e, 0x2e]));
    }

    #[test]
    fn query_batch_ends_with_da1() {
        let q = queries(None);
        assert!(q.ends_with("\x1b[c"));
        assert!(q.contains("\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\"));
        assert!(q.contains("\x1b[?u"));
        assert!(q.contains("\x1b[16t\x1b[14t"));
        assert!(q.contains("\x1b[?2026$p\x1b[?1016$p"));
        assert!(!q.contains("t=s"));
        let bg = q.find("\x1b]11;?\x1b\\").expect("osc 11 query");
        assert!(bg < q.rfind("\x1b[c").unwrap());
        assert!(queries(Some("/x")).contains("\x1b_Gi=32,s=1,v=1,a=q,t=s,f=24;L3g=\x1b\\"));
    }

    /// Runs detection against a scripted terminal on the master side of a pty. The peer reads the whole
    /// query batch (up to the DA1 sentinel) before answering; the timeout only bounds a hang.
    #[cfg(unix)]
    fn detect_with(reply: &'static [u8]) -> Detected {
        use std::io::{Read, Write};
        let (master, slave) = crate::tty::pty::open_pair().unwrap();
        let mut tty = Tty::from_file(slave);
        let peer = std::thread::spawn(move || {
            let mut m = master;
            let mut seen = Vec::new();
            let mut buf = [0u8; 4096];
            while !seen.ends_with(b"\x1b[c") {
                match m.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => seen.extend_from_slice(&buf[..n]),
                }
            }
            m.write_all(reply).unwrap();
            (m, seen)
        });
        let d = detect_on(&mut tty, Duration::from_secs(2), &Env::default()).unwrap();
        let (m, seen) = peer.join().unwrap();
        assert!(seen.starts_with(b"\r\x1b]66;w=2; "));
        assert!(seen.ends_with(b"\x1b[c"));
        drop(m);
        d
    }

    #[test]
    #[cfg(unix)]
    fn pty_detection_kitty() {
        // 'q' is user input typed while the replies arrive
        let replies: &[u8] = b"\x1b[10;3R\x1b[10;3R\x1b[?0u\x1b_Gi=31;OK\x1b\\\x1b_Gi=32;OK\x1b\\\x1b[6;20;10t\x1b[4;480;800tq\x1b[?2026;2$y\x1b[?1016;2$y\x1b]22;1\x1b\\\x1bP>|kitty(0.42.0)\x1b\\\x1b[?62;22c";
        let mut d = detect_with(replies);
        let c = &d.caps;
        assert!(c.answered && c.is_kitty && c.kitty_graphics && c.text_sizing && c.text_width);
        assert!(c.sync_output && c.sgr_pixel_mouse && c.pointer_shapes);
        assert_eq!(c.kitty_keyboard, Some(0));
        assert_eq!(c.cell_px, Some((10, 20)));
        assert_eq!(c.window_px, Some((800, 480)));
        assert!(matches!(d.events.as_slice(), [Event::Key(k)] if k.code == crate::input::KeyCode::Char('q')));
        // the returned parser is configured for pixel mouse and no longer expects cursor reports
        assert_eq!(d.parser.cell_px(), Some((10, 20)));
        assert!(
            matches!(d.parser.feed(b"\x1b[<0;25;45M").as_slice(), [Event::Mouse(m)] if m.pixel && m.col == 2 && m.row == 2)
        );
        assert!(matches!(d.parser.feed(b"\x1b[1;2R").as_slice(), [Event::Key(_)]));
    }

    #[test]
    #[cfg(unix)]
    fn pty_detection_da1_only() {
        let d = detect_with(b"\x1b[?1;2c");
        assert_eq!(
            d.caps,
            Caps {
                answered: true,
                cell_px: Some((10, 20)),
                window_px: Some((800, 480)),
                ..Caps::default()
            }
        );
        assert!(d.events.is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn pty_silent_terminal_gives_no_answer() {
        let (master, slave) = crate::tty::pty::open_pair().unwrap();
        let mut tty = Tty::from_file(slave);
        let d = detect_on(&mut tty, Duration::from_millis(50), &Env::default()).unwrap();
        // only the pty winsize is known
        assert_eq!(
            d.caps,
            Caps {
                cell_px: Some((10, 20)),
                window_px: Some((800, 480)),
                ..Caps::default()
            }
        );
        assert!(d.events.is_empty());
        drop(master);
    }
}
