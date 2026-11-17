//! Incremental parser for terminal input: keys (kitty CSI u + legacy), SGR mouse, paste, focus, replies.

use std::time::Duration;

/// How long a lone `ESC` may wait for the rest of a sequence before [`Parser::flush`] should be called.
pub const ESC_TIMEOUT: Duration = Duration::from_millis(30);

const MAX_CSI: usize = 256;
const MAX_STRING: usize = 64 * 1024;
const MAX_PASTE: usize = 1024 * 1024;
const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub super_: bool,
    pub hyper: bool,
    pub meta: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
}

impl Modifiers {
    pub const NONE: Self = Self {
        shift: false,
        alt: false,
        ctrl: false,
        super_: false,
        hyper: false,
        meta: false,
        caps_lock: false,
        num_lock: false,
    };

    /// Decodes the kitty modifier parameter (`1 + bits`).
    pub fn from_kitty(value: u32) -> Self {
        Self::from_bits(value.saturating_sub(1) as u8)
    }

    /// Decodes raw bits: shift 1, alt 2, ctrl 4, super 8, hyper 16, meta 32, caps lock 64, num lock 128.
    pub fn from_bits(b: u8) -> Self {
        Self {
            shift: b & 1 != 0,
            alt: b & 2 != 0,
            ctrl: b & 4 != 0,
            super_: b & 8 != 0,
            hyper: b & 16 != 0,
            meta: b & 32 != 0,
            caps_lock: b & 64 != 0,
            num_lock: b & 128 != 0,
        }
    }

    pub fn bits(self) -> u8 {
        [
            self.shift,
            self.alt,
            self.ctrl,
            self.super_,
            self.hyper,
            self.meta,
            self.caps_lock,
            self.num_lock,
        ]
        .iter()
        .enumerate()
        .fold(0, |acc, (i, &on)| if on { acc | (1 << i) } else { acc })
    }

    /// Same modifiers with caps lock and num lock cleared (for key binding matches).
    pub fn without_locks(self) -> Self {
        Self {
            caps_lock: false,
            num_lock: false,
            ..self
        }
    }

    /// True when any of ctrl, alt, super, hyper or meta is held.
    pub fn has_command(self) -> bool {
        self.ctrl || self.alt || self.super_ || self.hyper || self.meta
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKey {
    Play,
    Pause,
    PlayPause,
    Reverse,
    Stop,
    FastForward,
    Rewind,
    TrackNext,
    TrackPrevious,
    Record,
    LowerVolume,
    RaiseVolume,
    MuteVolume,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModifierKey {
    LeftShift,
    LeftControl,
    LeftAlt,
    LeftSuper,
    LeftHyper,
    LeftMeta,
    RightShift,
    RightControl,
    RightAlt,
    RightSuper,
    RightHyper,
    RightMeta,
    IsoLevel3Shift,
    IsoLevel5Shift,
}

/// Key identity. Keypad keys are folded into their main-keyboard equivalents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    Char(char),
    Enter,
    Esc,
    Backspace,
    Tab,
    Insert,
    Delete,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    F(u8),
    CapsLock,
    ScrollLock,
    NumLock,
    PrintScreen,
    Pause,
    Menu,
    KeypadBegin,
    Media(MediaKey),
    Modifier(ModifierKey),
    /// a kitty functional key code this crate does not name
    Unknown(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum KeyKind {
    #[default]
    Press,
    Repeat,
    Release,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: Modifiers,
    pub kind: KeyKind,
    /// text the key produces (from kitty or synthesized); `None` for releases and command chords
    pub text: Option<String>,
    /// kitty alternate key: the shifted form of `code`
    pub shifted: Option<KeyCode>,
    /// kitty alternate key: the key at this position in the standard (us) layout
    pub base: Option<KeyCode>,
}

impl KeyEvent {
    pub fn new(code: KeyCode, modifiers: Modifiers) -> Self {
        Self {
            code,
            modifiers,
            kind: KeyKind::Press,
            text: None,
            shifted: None,
            base: None,
        }
    }

    pub fn with_kind(mut self, kind: KeyKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn with_text(mut self, text: &str) -> Self {
        self.text = Some(text.to_owned());
        self
    }

    pub fn is_press(&self) -> bool {
        self.kind != KeyKind::Release
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    None,
    /// buttons 8..=11 (8 = back, 9 = forward)
    Extra(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseKind {
    Down,
    Up,
    Drag,
    Move,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MouseEvent {
    pub kind: MouseKind,
    pub button: MouseButton,
    /// 0-based position as reported: pixels when `pixel`, else cells
    pub x: u32,
    pub y: u32,
    pub pixel: bool,
    /// 0-based cell position (derived from pixels when `pixel`)
    pub col: u16,
    pub row: u16,
    pub modifiers: Modifiers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModeState {
    NotRecognized,
    Set,
    Reset,
    PermanentlySet,
    PermanentlyReset,
}

impl ModeState {
    pub fn from_code(v: u32) -> Self {
        match v {
            1 => Self::Set,
            2 => Self::Reset,
            3 => Self::PermanentlySet,
            4 => Self::PermanentlyReset,
            _ => Self::NotRecognized,
        }
    }

    /// The terminal knows the mode and it can be (or is) enabled.
    pub fn is_supported(self) -> bool {
        matches!(self, Self::Set | Self::Reset | Self::PermanentlySet)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsReply {
    pub id: Option<u32>,
    pub number: Option<u32>,
    pub placement: Option<u32>,
    pub ok: bool,
    pub message: String,
}

/// Terminal responses to queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// DA1 `CSI ? ... c`
    PrimaryAttributes(Vec<u32>),
    /// DA2 `CSI > ... c`
    SecondaryAttributes(Vec<u32>),
    /// kitty keyboard flags `CSI ? flags u`
    KeyboardFlags(u8),
    /// kitty graphics `ESC _ G ... ; msg ESC \`
    Graphics(GraphicsReply),
    /// `CSI 6 ; h ; w t`
    CellSize { width: u16, height: u16 },
    /// `CSI 4 ; h ; w t`
    WindowSize { width: u16, height: u16 },
    /// `CSI 8 ; rows ; cols t`
    TextAreaCells { cols: u16, rows: u16 },
    /// DECRPM `CSI ? mode ; state $ y`
    Mode { mode: u32, private: bool, state: ModeState },
    /// CPR `CSI row ; col R` (1-based)
    CursorPosition { row: u16, col: u16 },
    /// XTVERSION `DCS > | text ST`
    Version(String),
    /// OSC 11 default background reply `rgb:RRRR/GGGG/BBBB`, scaled to 8 bit
    DefaultBg([u8; 3]),
    /// any OSC reply, e.g. 99 (notifications) or 22 (pointer shape)
    Osc { code: u32, data: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    Focus(bool),
    Reply(Reply),
    /// kitty in-band resize notification (mode 2048)
    Resize {
        cols: u16,
        rows: u16,
        width_px: u16,
        height_px: u16,
    },
}

enum Parsed {
    Event(Event),
    PasteStart,
}

/// Skipping the rest of an oversized sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Discard {
    Csi,
    Str { bel_ends: bool },
}

enum Step {
    /// need more bytes; carries how far the sequence was already scanned
    Incomplete(usize),
    Done(usize, Option<Parsed>),
    Discard(usize, Discard),
}

struct Ctx {
    cell: Option<(u16, u16)>,
    cpr: bool,
}

fn ev(e: Event) -> Option<Parsed> {
    Some(Parsed::Event(e))
}

fn key(code: KeyCode, modifiers: Modifiers) -> Option<Parsed> {
    ev(Event::Key(KeyEvent::new(code, modifiers)))
}

fn ctrl() -> Modifiers {
    Modifiers {
        ctrl: true,
        ..Modifiers::NONE
    }
}

/// Streaming input parser. Feed raw tty bytes; partial sequences are kept until completed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Parser {
    buf: Vec<u8>,
    /// how far the sequence at `buf[0]` was already scanned
    scan: usize,
    paste: Option<Vec<u8>>,
    discard: Option<Discard>,
    pixel_mouse: bool,
    cell_px: Option<(u16, u16)>,
    cpr_expected: u32,
}

impl Parser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Declares that SGR mouse reports are in pixels (mode 1016) with the given cell size `(w, h)`.
    /// `None` switches back to cell reports.
    pub fn set_pixel_mouse(&mut self, cell_px: Option<(u16, u16)>) {
        let cell_px = cell_px.filter(|&(w, h)| w > 0 && h > 0);
        self.pixel_mouse = cell_px.is_some();
        self.cell_px = cell_px;
    }

    /// Cell size used for pixel mouse conversion; updated by [`Event::Resize`].
    pub fn cell_px(&self) -> Option<(u16, u16)> {
        self.cell_px
    }

    /// Announces one outstanding `CSI 6 n`; until answered, `CSI r ; c R` is a cursor report
    /// rather than modified F3.
    pub fn expect_cpr(&mut self) {
        self.cpr_expected += 1;
    }

    /// Forgets outstanding cursor position queries.
    pub fn cancel_cpr(&mut self) {
        self.cpr_expected = 0;
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut out = Vec::new();
        self.feed_into(bytes, &mut out);
        out
    }

    pub fn feed_into(&mut self, bytes: &[u8], out: &mut Vec<Event>) {
        self.buf.extend_from_slice(bytes);
        let mut pos = 0;
        loop {
            if self.paste.is_some() {
                let rest = &self.buf[pos..];
                if let Some(i) = find(rest, PASTE_END) {
                    self.paste_push(i, pos);
                    pos += i + PASTE_END.len();
                    let data = self.paste.take().unwrap_or_default();
                    out.push(Event::Paste(normalize_paste(&data)));
                    continue;
                }
                let take = rest.len() - partial_suffix(rest, PASTE_END);
                self.paste_push(take, pos);
                pos += take;
                break;
            }
            if let Some(d) = self.discard {
                let (n, ended) = skip_discard(&self.buf[pos..], d);
                pos += n;
                if ended {
                    self.discard = None;
                    continue;
                }
                break;
            }
            if pos >= self.buf.len() {
                break;
            }
            let ctx = Ctx {
                cell: self.cell_px.filter(|_| self.pixel_mouse),
                cpr: self.cpr_expected > 0,
            };
            match parse_one(&self.buf[pos..], self.scan, &ctx) {
                Step::Incomplete(scanned) => {
                    self.scan = scanned;
                    break;
                }
                Step::Discard(n, d) => {
                    self.scan = 0;
                    pos += n;
                    self.discard = Some(d);
                }
                Step::Done(n, parsed) => {
                    self.scan = 0;
                    pos += n.max(1);
                    match parsed {
                        Some(Parsed::Event(e)) => {
                            self.observe(&e);
                            out.push(e);
                        }
                        Some(Parsed::PasteStart) => self.paste = Some(Vec::new()),
                        None => {}
                    }
                }
            }
        }
        self.buf.drain(..pos);
    }

    fn paste_push(&mut self, n: usize, pos: usize) {
        if let Some(p) = self.paste.as_mut() {
            let room = MAX_PASTE.saturating_sub(p.len());
            p.extend_from_slice(&self.buf[pos..pos + n.min(room)]);
        }
    }

    fn observe(&mut self, e: &Event) {
        match e {
            Event::Reply(Reply::CursorPosition { .. }) => self.cpr_expected = self.cpr_expected.saturating_sub(1),
            &Event::Resize {
                cols,
                rows,
                width_px,
                height_px,
            } if cols > 0 && rows > 0 => {
                let cell = (width_px / cols, height_px / rows);
                if cell.0 > 0 && cell.1 > 0 {
                    self.cell_px = Some(cell);
                }
            }
            _ => {}
        }
    }

    /// True when the parser holds unfinished input: a partial sequence, a paste or a discarded sequence.
    /// Call [`Parser::flush`] after [`ESC_TIMEOUT`] of silence.
    pub fn has_pending(&self) -> bool {
        !self.buf.is_empty() || self.paste.is_some() || self.discard.is_some()
    }

    /// Resolves buffered bytes after [`ESC_TIMEOUT`] of silence: lone `ESC` becomes the Esc key,
    /// `ESC` + introducer becomes alt+char, an unterminated paste is emitted as is, anything else is dropped.
    pub fn flush(&mut self) -> Vec<Event> {
        self.scan = 0;
        self.discard = None;
        if self.paste.is_some() {
            let n = self.buf.len();
            self.paste_push(n, 0);
            self.buf.clear();
            let data = self.paste.take().unwrap_or_default();
            return vec![Event::Paste(normalize_paste(&data))];
        }
        if self.buf.is_empty() {
            return Vec::new();
        }
        let buf = std::mem::take(&mut self.buf);
        let mut out = Vec::new();
        if buf[0] == 0x1b {
            match buf.get(1) {
                None => out.push(Event::Key(KeyEvent::new(KeyCode::Esc, Modifiers::NONE))),
                Some(&c @ (b'[' | b'O' | b'P' | b']' | b'_')) if buf.len() == 2 => {
                    let modifiers = Modifiers {
                        alt: true,
                        shift: c.is_ascii_uppercase(),
                        ..Modifiers::NONE
                    };
                    out.push(Event::Key(KeyEvent::new(KeyCode::Char(c as char), modifiers)));
                }
                _ => {}
            }
        }
        out
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn partial_suffix(hay: &[u8], needle: &[u8]) -> usize {
    (1..needle.len())
        .rev()
        .find(|&k| hay.ends_with(&needle[..k]))
        .unwrap_or(0)
}

fn normalize_paste(data: &[u8]) -> String {
    String::from_utf8_lossy(data).replace("\r\n", "\n").replace('\r', "\n")
}

fn skip_discard(buf: &[u8], d: Discard) -> (usize, bool) {
    match d {
        Discard::Csi => match buf.iter().position(|b| (0x40..=0x7e).contains(b)) {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        },
        Discard::Str { bel_ends } => {
            let mut i = 0;
            while i < buf.len() {
                match buf[i] {
                    0x07 if bel_ends => return (i + 1, true),
                    0x18 | 0x1a => return (i + 1, true),
                    0x1b => match buf.get(i + 1) {
                        // keep the esc: it may start the terminator
                        None => return (i, false),
                        Some(b'\\') => return (i + 2, true),
                        Some(_) => i += 1,
                    },
                    _ => i += 1,
                }
            }
            (buf.len(), false)
        }
    }
}

fn parse_one(buf: &[u8], scan: usize, ctx: &Ctx) -> Step {
    if buf[0] == 0x1b {
        parse_escape(buf, scan, ctx)
    } else {
        parse_plain(buf)
    }
}

fn utf8_len(b: u8) -> usize {
    match b {
        0x00..=0x7f => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 0,
    }
}

fn parse_plain(buf: &[u8]) -> Step {
    let b = buf[0];
    let parsed = match b {
        b'\r' => key(KeyCode::Enter, Modifiers::NONE),
        b'\t' => key(KeyCode::Tab, Modifiers::NONE),
        0x7f | 0x08 => key(KeyCode::Backspace, Modifiers::NONE),
        0x00 => key(KeyCode::Char(' '), ctrl()),
        0x01..=0x1a => key(KeyCode::Char((b - 1 + b'a') as char), ctrl()),
        0x1c..=0x1f => key(KeyCode::Char((b - 0x1c + b'4') as char), ctrl()),
        _ => {
            let len = utf8_len(b);
            if len == 0 {
                return Step::Done(1, None);
            }
            if buf.len() < len {
                return Step::Incomplete(0);
            }
            let Some(c) = std::str::from_utf8(&buf[..len]).ok().and_then(|s| s.chars().next()) else {
                return Step::Done(1, None);
            };
            let modifiers = Modifiers {
                shift: c.is_uppercase(),
                ..Modifiers::NONE
            };
            let mut k = KeyEvent::new(KeyCode::Char(c), modifiers);
            k.text = Some(c.to_string());
            return Step::Done(len, ev(Event::Key(k)));
        }
    };
    Step::Done(1, parsed)
}

fn parse_escape(buf: &[u8], scan: usize, ctx: &Ctx) -> Step {
    let Some(&next) = buf.get(1) else {
        return Step::Incomplete(0);
    };
    match next {
        b'[' => parse_csi(buf, scan, ctx),
        b'O' => parse_ss3(buf),
        b']' | b'P' | b'_' => parse_string(buf, next, scan),
        0x1b => Step::Done(1, key(KeyCode::Esc, Modifiers::NONE)),
        _ => match parse_plain(&buf[1..]) {
            Step::Done(n, Some(Parsed::Event(Event::Key(mut k)))) => {
                k.modifiers.alt = true;
                k.text = None;
                Step::Done(n + 1, ev(Event::Key(k)))
            }
            Step::Done(n, other) => Step::Done(n + 1, other),
            other => other,
        },
    }
}

/// Keys shared by SS3 (`ESC O x`) and legacy CSI letter finals (`CSI 1 ; mods x`).
fn letter_code(f: u8) -> Option<KeyCode> {
    use KeyCode::*;
    Some(match f {
        b'A' => Up,
        b'B' => Down,
        b'C' => Right,
        b'D' => Left,
        b'E' => KeypadBegin,
        b'F' => End,
        b'H' => Home,
        b'P' => F(1),
        b'Q' => F(2),
        b'R' => F(3),
        b'S' => F(4),
        _ => return None,
    })
}

fn parse_ss3(buf: &[u8]) -> Step {
    let Some(&f) = buf.get(2) else {
        return Step::Incomplete(0);
    };
    let code = match f {
        b'M' => Some(KeyCode::Enter),
        _ => letter_code(f),
    };
    Step::Done(3, code.and_then(|c| key(c, Modifiers::NONE)))
}

fn parse_csi(buf: &[u8], scan: usize, ctx: &Ctx) -> Step {
    let start = 2;
    let mut i = scan.max(start);
    while i < buf.len() {
        match buf[i] {
            0x20..=0x3f => i += 1,
            f @ 0x40..=0x7e => return Step::Done(i + 1, dispatch_csi(&buf[start..i], f, ctx)),
            _ => return Step::Done(i, None),
        }
        if i - start > MAX_CSI {
            return Step::Discard(i, Discard::Csi);
        }
    }
    Step::Incomplete(i)
}

fn parse_string(buf: &[u8], kind: u8, scan: usize) -> Step {
    let start = 2;
    let mut i = scan.max(start);
    while i < buf.len() {
        match buf[i] {
            0x07 if kind == b']' => return Step::Done(i + 1, dispatch_string(kind, &buf[start..i])),
            0x1b => {
                let Some(&n) = buf.get(i + 1) else {
                    return Step::Incomplete(i);
                };
                if n == b'\\' {
                    return Step::Done(i + 2, dispatch_string(kind, &buf[start..i]));
                }
                return Step::Done(i, None);
            }
            0x18 | 0x1a => return Step::Done(i + 1, None),
            _ => i += 1,
        }
        if i - start > MAX_STRING {
            return Step::Discard(i, Discard::Str { bel_ends: kind == b']' });
        }
    }
    Step::Incomplete(i)
}

/// `;`-separated params, each with `:`-separated sub-params; empty fields are `None`.
struct Params(Vec<Vec<Option<u32>>>);

impl Params {
    fn parse(s: &str) -> Self {
        if s.is_empty() {
            return Self(Vec::new());
        }
        Self(
            s.split(';')
                .map(|p| p.split(':').map(|v| v.parse().ok()).collect())
                .collect(),
        )
    }

    fn get(&self, i: usize, j: usize) -> Option<u32> {
        self.0.get(i).and_then(|p| p.get(j).copied().flatten())
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn firsts(&self) -> Vec<u32> {
        (0..self.len()).filter_map(|i| self.get(i, 0)).collect()
    }
}

fn u16_of(v: Option<u32>) -> u16 {
    v.unwrap_or(0).min(u16::MAX as u32) as u16
}

fn dispatch_csi(body: &[u8], f: u8, ctx: &Ctx) -> Option<Parsed> {
    let (prefix, body) = match body.first() {
        Some(&c @ (b'<' | b'=' | b'>' | b'?')) => (Some(c), &body[1..]),
        _ => (None, body),
    };
    let split = body
        .iter()
        .rposition(|b| !(0x20..=0x2f).contains(b))
        .map_or(0, |p| p + 1);
    let (params, inter) = body.split_at(split);
    let p = Params::parse(std::str::from_utf8(params).ok()?);
    let reply = |r: Reply| ev(Event::Reply(r));
    match (prefix, inter, f) {
        (Some(b'<'), b"", b'M' | b'm') => mouse(&p, f == b'm', ctx.cell),
        (Some(b'?'), b"", b'u') => reply(Reply::KeyboardFlags(p.get(0, 0).unwrap_or(0) as u8)),
        (Some(b'?'), b"", b'c') => reply(Reply::PrimaryAttributes(p.firsts())),
        (Some(b'>'), b"", b'c') => reply(Reply::SecondaryAttributes(p.firsts())),
        (Some(b'?') | None, b"$", b'y') => reply(Reply::Mode {
            mode: p.get(0, 0)?,
            private: prefix.is_some(),
            state: ModeState::from_code(p.get(1, 0).unwrap_or(0)),
        }),
        (None, b"", b'u') => kitty_key(&p),
        (None, b"", b'~') => tilde_key(&p),
        (None, b"", b't') => {
            let (a, b) = (u16_of(p.get(1, 0)), u16_of(p.get(2, 0)));
            match p.get(0, 0)? {
                6 => reply(Reply::CellSize { width: b, height: a }),
                4 => reply(Reply::WindowSize { width: b, height: a }),
                8 => reply(Reply::TextAreaCells { cols: b, rows: a }),
                48 => ev(Event::Resize {
                    rows: a,
                    cols: b,
                    height_px: u16_of(p.get(3, 0)),
                    width_px: u16_of(p.get(4, 0)),
                }),
                _ => None,
            }
        }
        (None, b"", b'R') if ctx.cpr && p.len() >= 2 => reply(Reply::CursorPosition {
            row: u16_of(p.get(0, 0)),
            col: u16_of(p.get(1, 0)),
        }),
        (None, b"", b'I') if p.len() == 0 => ev(Event::Focus(true)),
        (None, b"", b'O') if p.len() == 0 => ev(Event::Focus(false)),
        (None, b"", b'A'..=b'Z') => letter_key(&p, f),
        _ => None,
    }
}

/// `rgb:R/G/B` with 1–4 hex digits per channel (XParseColor), scaled to 8 bit
fn xparse_color(s: &str) -> Option<[u8; 3]> {
    let mut parts = s.strip_prefix("rgb:")?.split('/');
    let mut out = [0u8; 3];
    for c in &mut out {
        let h = parts.next()?;
        if !(1..=4).contains(&h.len()) || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let max = (1u32 << (4 * h.len())) - 1;
        let v = u32::from_str_radix(h, 16).ok()?;
        *c = ((v * 255 + max / 2) / max) as u8;
    }
    parts.next().is_none().then_some(out)
}

fn dispatch_string(kind: u8, data: &[u8]) -> Option<Parsed> {
    let text = String::from_utf8_lossy(data);
    let reply = match kind {
        b']' => {
            let (code, rest) = text.split_once(';').unwrap_or((&text, ""));
            let code = code.parse().ok()?;
            match (code, xparse_color(rest)) {
                (11, Some(rgb)) => Reply::DefaultBg(rgb),
                _ => Reply::Osc {
                    code,
                    data: rest.to_owned(),
                },
            }
        }
        b'P' => Reply::Version(text.strip_prefix(">|")?.to_owned()),
        _ => Reply::Graphics(graphics_reply(text.strip_prefix('G')?)),
    };
    ev(Event::Reply(reply))
}

fn graphics_reply(s: &str) -> GraphicsReply {
    let (control, message) = s.split_once(';').unwrap_or((s, ""));
    let mut r = GraphicsReply {
        id: None,
        number: None,
        placement: None,
        ok: message == "OK",
        message: message.to_owned(),
    };
    for kv in control.split(',') {
        let Some((k, v)) = kv.split_once('=') else {
            continue;
        };
        let v = v.parse().ok();
        match k {
            "i" => r.id = v,
            "I" => r.number = v,
            "p" => r.placement = v,
            _ => {}
        }
    }
    r
}

fn mods_kind(p: &Params) -> (Modifiers, KeyKind) {
    let mods = Modifiers::from_kitty(p.get(1, 0).unwrap_or(1));
    let kind = match p.get(1, 1) {
        Some(2) => KeyKind::Repeat,
        Some(3) => KeyKind::Release,
        _ => KeyKind::Press,
    };
    (mods, kind)
}

fn kitty_code(n: u32) -> Option<KeyCode> {
    use KeyCode::*;
    Some(match n {
        9 => Tab,
        13 => Enter,
        27 => Esc,
        127 => Backspace,
        57358 => CapsLock,
        57359 => ScrollLock,
        57360 => NumLock,
        57361 => PrintScreen,
        57362 => Pause,
        57363 => Menu,
        57376..=57398 => F((n - 57376 + 13) as u8),
        57399..=57408 => Char(char::from(b'0' + (n - 57399) as u8)),
        57409 => Char('.'),
        57410 => Char('/'),
        57411 => Char('*'),
        57412 => Char('-'),
        57413 => Char('+'),
        57414 => Enter,
        57415 => Char('='),
        57416 => Char(','),
        57417 => Left,
        57418 => Right,
        57419 => Up,
        57420 => Down,
        57421 => PageUp,
        57422 => PageDown,
        57423 => Home,
        57424 => End,
        57425 => Insert,
        57426 => Delete,
        57427 => KeypadBegin,
        57428..=57440 => Media(
            [
                MediaKey::Play,
                MediaKey::Pause,
                MediaKey::PlayPause,
                MediaKey::Reverse,
                MediaKey::Stop,
                MediaKey::FastForward,
                MediaKey::Rewind,
                MediaKey::TrackNext,
                MediaKey::TrackPrevious,
                MediaKey::Record,
                MediaKey::LowerVolume,
                MediaKey::RaiseVolume,
                MediaKey::MuteVolume,
            ][(n - 57428) as usize],
        ),
        57441..=57454 => Modifier(
            [
                ModifierKey::LeftShift,
                ModifierKey::LeftControl,
                ModifierKey::LeftAlt,
                ModifierKey::LeftSuper,
                ModifierKey::LeftHyper,
                ModifierKey::LeftMeta,
                ModifierKey::RightShift,
                ModifierKey::RightControl,
                ModifierKey::RightAlt,
                ModifierKey::RightSuper,
                ModifierKey::RightHyper,
                ModifierKey::RightMeta,
                ModifierKey::IsoLevel3Shift,
                ModifierKey::IsoLevel5Shift,
            ][(n - 57441) as usize],
        ),
        57344..=63743 => Unknown(n),
        _ => Char(char::from_u32(n)?),
    })
}

fn synth_text(k: &KeyEvent) -> Option<String> {
    let KeyCode::Char(c) = k.code else {
        return None;
    };
    if k.kind == KeyKind::Release || k.modifiers.has_command() || c.is_control() {
        return None;
    }
    let shifted = match (k.modifiers.shift, k.shifted) {
        (true, Some(KeyCode::Char(s))) => s.to_string(),
        (true, _) => c.to_uppercase().collect(),
        (false, _) if k.modifiers.caps_lock => c.to_uppercase().collect(),
        _ => c.to_string(),
    };
    Some(shifted)
}

fn kitty_key(p: &Params) -> Option<Parsed> {
    let code = kitty_code(p.get(0, 0)?)?;
    let (modifiers, kind) = mods_kind(p);
    let mut k = KeyEvent::new(code, modifiers).with_kind(kind);
    k.shifted = p.get(0, 1).and_then(kitty_code);
    k.base = p.get(0, 2).and_then(kitty_code);
    let text: String =
        p.0.get(2)
            .map(|cps| cps.iter().filter_map(|c| c.and_then(char::from_u32)).collect())
            .unwrap_or_default();
    k.text = if text.is_empty() { synth_text(&k) } else { Some(text) };
    ev(Event::Key(k))
}

fn tilde_key(p: &Params) -> Option<Parsed> {
    use KeyCode::*;
    let n = p.get(0, 0)?;
    if n == 200 {
        return Some(Parsed::PasteStart);
    }
    let code = match n {
        1 | 7 => Home,
        2 => Insert,
        3 => Delete,
        4 | 8 => End,
        5 => PageUp,
        6 => PageDown,
        11..=15 => F((n - 10) as u8),
        17..=21 => F((n - 11) as u8),
        23 | 24 => F((n - 12) as u8),
        29 => Menu,
        57344..=63743 => kitty_code(n)?,
        _ => return None,
    };
    let (modifiers, kind) = mods_kind(p);
    ev(Event::Key(KeyEvent::new(code, modifiers).with_kind(kind)))
}

fn letter_key(p: &Params, f: u8) -> Option<Parsed> {
    let code = match f {
        b'Z' => KeyCode::Tab,
        _ => letter_code(f)?,
    };
    let (mut modifiers, kind) = mods_kind(p);
    if f == b'Z' {
        modifiers.shift = true;
    }
    ev(Event::Key(KeyEvent::new(code, modifiers).with_kind(kind)))
}

fn mouse(p: &Params, release: bool, cell: Option<(u16, u16)>) -> Option<Parsed> {
    let b = p.get(0, 0)?;
    let (rx, ry) = (p.get(1, 0)?, p.get(2, 0)?);
    let modifiers = Modifiers {
        shift: b & 4 != 0,
        alt: b & 8 != 0,
        ctrl: b & 16 != 0,
        ..Modifiers::NONE
    };
    let low = (b & 3) as u8;
    let motion = b & 32 != 0;
    let (kind, button) = if b & 64 != 0 && b & 128 == 0 {
        let k = [
            MouseKind::ScrollUp,
            MouseKind::ScrollDown,
            MouseKind::ScrollLeft,
            MouseKind::ScrollRight,
        ][low as usize];
        (k, MouseButton::None)
    } else {
        let button = if b & 128 != 0 {
            // 128 alone is 8..=11; 128 | 64 would be 12..=15, kept as extras too
            MouseButton::Extra(8 + low + if b & 64 != 0 { 4 } else { 0 })
        } else {
            [
                MouseButton::Left,
                MouseButton::Middle,
                MouseButton::Right,
                MouseButton::None,
            ][low as usize]
        };
        let kind = match (release, motion, button) {
            (true, _, _) => MouseKind::Up,
            (false, true, MouseButton::None) => MouseKind::Move,
            (false, true, _) => MouseKind::Drag,
            (false, false, _) => MouseKind::Down,
        };
        (kind, button)
    };
    let (x, y, col, row, pixel) = match cell {
        Some((cw, ch)) => (rx, ry, u16_of(Some(rx / cw as u32)), u16_of(Some(ry / ch as u32)), true),
        None => {
            let (x, y) = (rx.saturating_sub(1), ry.saturating_sub(1));
            (x, y, u16_of(Some(x)), u16_of(Some(y)), false)
        }
    };
    ev(Event::Mouse(MouseEvent {
        kind,
        button,
        x,
        y,
        pixel,
        col,
        row,
        modifiers,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(bytes: &[u8]) -> Vec<Event> {
        Parser::new().feed(bytes)
    }

    fn one(bytes: &[u8]) -> Event {
        let evs = parse(bytes);
        assert_eq!(evs.len(), 1, "{bytes:?} -> {evs:?}");
        evs.into_iter().next().unwrap()
    }

    fn k(bytes: &[u8]) -> KeyEvent {
        match one(bytes) {
            Event::Key(k) => k,
            other => panic!("not a key: {other:?}"),
        }
    }

    fn m(bits: u8) -> Modifiers {
        Modifiers::from_bits(bits)
    }

    fn reply(bytes: &[u8]) -> Reply {
        match one(bytes) {
            Event::Reply(r) => r,
            other => panic!("not a reply: {other:?}"),
        }
    }

    fn mouse_ev(p: &mut Parser, bytes: &[u8]) -> MouseEvent {
        match p.feed(bytes).as_slice() {
            [Event::Mouse(e)] => *e,
            other => panic!("not a mouse event: {other:?}"),
        }
    }

    // kitty csi u

    #[test]
    fn csi_u_plain_letter_press_synthesizes_text() {
        let e = k(b"\x1b[97u");
        assert_eq!(e.code, KeyCode::Char('a'));
        assert_eq!(e.modifiers, Modifiers::NONE);
        assert_eq!(e.kind, KeyKind::Press);
        assert_eq!(e.text.as_deref(), Some("a"));
    }

    #[test]
    fn csi_u_event_types() {
        assert_eq!(k(b"\x1b[97;1:1u").kind, KeyKind::Press);
        assert_eq!(k(b"\x1b[97;1:2u").kind, KeyKind::Repeat);
        let rel = k(b"\x1b[97;1:3u");
        assert_eq!(rel.kind, KeyKind::Release);
        assert_eq!(rel.text, None);
    }

    #[test]
    fn csi_u_modifiers() {
        let e = k(b"\x1b[97;5u");
        assert_eq!(e.modifiers, m(4));
        assert!(e.modifiers.ctrl);
        assert_eq!(e.text, None);
        assert_eq!(k(b"\x1b[97;3u").modifiers, m(2));
        assert_eq!(k(b"\x1b[97;9u").modifiers, m(8));
        assert!(k(b"\x1b[97;9u").modifiers.super_);
        assert!(k(b"\x1b[97;17u").modifiers.hyper);
        assert!(k(b"\x1b[97;33u").modifiers.meta);
        assert!(k(b"\x1b[97;65u").modifiers.caps_lock);
        assert!(k(b"\x1b[97;129u").modifiers.num_lock);
        assert_eq!(k(b"\x1b[97;8u").modifiers, m(7));
    }

    #[test]
    fn csi_u_ctrl_digit() {
        let e = k(b"\x1b[49;5u");
        assert_eq!(e.code, KeyCode::Char('1'));
        assert!(e.modifiers.ctrl);
        assert_eq!(e.text, None);
    }

    #[test]
    fn csi_u_shift_alternate_keys_and_text() {
        let e = k(b"\x1b[97:65;2u");
        assert_eq!(e.code, KeyCode::Char('a'));
        assert_eq!(e.shifted, Some(KeyCode::Char('A')));
        assert!(e.modifiers.shift);
        assert_eq!(e.text.as_deref(), Some("A"));
        let e = k(b"\x1b[49:33;2u");
        assert_eq!(e.text.as_deref(), Some("!"));
        let e = k(b"\x1b[1092::97;5u");
        assert_eq!(e.code, KeyCode::Char('ф'));
        assert_eq!(e.shifted, None);
        assert_eq!(e.base, Some(KeyCode::Char('a')));
    }

    #[test]
    fn csi_u_explicit_text() {
        let e = k(b"\x1b[97;1;97u");
        assert_eq!(e.text.as_deref(), Some("a"));
        let e = k(b"\x1b[97;2;65:66u");
        assert_eq!(e.text.as_deref(), Some("AB"));
    }

    #[test]
    fn csi_u_caps_lock_uppercases_text() {
        assert_eq!(k(b"\x1b[97;65u").text.as_deref(), Some("A"));
    }

    #[test]
    fn csi_u_special_keys() {
        assert_eq!(k(b"\x1b[13u").code, KeyCode::Enter);
        assert_eq!(k(b"\x1b[27u").code, KeyCode::Esc);
        assert_eq!(k(b"\x1b[127u").code, KeyCode::Backspace);
        assert_eq!(k(b"\x1b[9u").code, KeyCode::Tab);
        assert_eq!(k(b"\x1b[13u").text, None);
        let st = k(b"\x1b[9;2u");
        assert_eq!(st.code, KeyCode::Tab);
        assert!(st.modifiers.shift);
        assert_eq!(k(b"\x1b[32u").text.as_deref(), Some(" "));
    }

    #[test]
    fn csi_u_functional_keys() {
        assert_eq!(k(b"\x1b[57376u").code, KeyCode::F(13));
        assert_eq!(k(b"\x1b[57398u").code, KeyCode::F(35));
        assert_eq!(k(b"\x1b[57399u").code, KeyCode::Char('0'));
        assert_eq!(k(b"\x1b[57414u").code, KeyCode::Enter);
        assert_eq!(k(b"\x1b[57417u").code, KeyCode::Left);
        assert_eq!(k(b"\x1b[57358u").code, KeyCode::CapsLock);
        assert_eq!(k(b"\x1b[57363u").code, KeyCode::Menu);
        assert_eq!(k(b"\x1b[57430u").code, KeyCode::Media(MediaKey::PlayPause));
        let ls = k(b"\x1b[57441;2u");
        assert_eq!(ls.code, KeyCode::Modifier(ModifierKey::LeftShift));
        assert_eq!(ls.text, None);
        assert_eq!(k(b"\x1b[57454u").code, KeyCode::Modifier(ModifierKey::IsoLevel5Shift));
        assert_eq!(k(b"\x1b[60000u").code, KeyCode::Unknown(60000));
    }

    #[test]
    fn legacy_letter_forms() {
        assert_eq!(k(b"\x1b[A").code, KeyCode::Up);
        assert_eq!(k(b"\x1b[B").code, KeyCode::Down);
        assert_eq!(k(b"\x1b[C").code, KeyCode::Right);
        assert_eq!(k(b"\x1b[D").code, KeyCode::Left);
        assert_eq!(k(b"\x1b[H").code, KeyCode::Home);
        assert_eq!(k(b"\x1b[F").code, KeyCode::End);
        assert_eq!(k(b"\x1b[E").code, KeyCode::KeypadBegin);
        assert_eq!(k(b"\x1b[P").code, KeyCode::F(1));
        assert_eq!(k(b"\x1b[Q").code, KeyCode::F(2));
        assert_eq!(k(b"\x1b[S").code, KeyCode::F(4));
        let e = k(b"\x1b[1;5A");
        assert_eq!(e.code, KeyCode::Up);
        assert!(e.modifiers.ctrl);
        let e = k(b"\x1b[1;1:3B");
        assert_eq!(e.code, KeyCode::Down);
        assert_eq!(e.kind, KeyKind::Release);
        let e = k(b"\x1b[1;2:2P");
        assert_eq!(e.code, KeyCode::F(1));
        assert_eq!(e.kind, KeyKind::Repeat);
        assert!(e.modifiers.shift);
    }

    #[test]
    fn shift_tab_legacy() {
        let e = k(b"\x1b[Z");
        assert_eq!(e.code, KeyCode::Tab);
        assert_eq!(e.modifiers, m(1));
    }

    #[test]
    fn tilde_forms() {
        assert_eq!(k(b"\x1b[2~").code, KeyCode::Insert);
        assert_eq!(k(b"\x1b[3~").code, KeyCode::Delete);
        assert_eq!(k(b"\x1b[5~").code, KeyCode::PageUp);
        assert_eq!(k(b"\x1b[6~").code, KeyCode::PageDown);
        assert_eq!(k(b"\x1b[1~").code, KeyCode::Home);
        assert_eq!(k(b"\x1b[7~").code, KeyCode::Home);
        assert_eq!(k(b"\x1b[4~").code, KeyCode::End);
        assert_eq!(k(b"\x1b[8~").code, KeyCode::End);
        assert_eq!(k(b"\x1b[57427~").code, KeyCode::KeypadBegin);
        let e = k(b"\x1b[5;5:3~");
        assert_eq!(e.code, KeyCode::PageUp);
        assert!(e.modifiers.ctrl);
        assert_eq!(e.kind, KeyKind::Release);
    }

    #[test]
    fn function_keys_f1_to_f12() {
        let fixtures: [(&[u8], u8); 12] = [
            (b"\x1b[P", 1),
            (b"\x1b[Q", 2),
            (b"\x1b[13~", 3),
            (b"\x1b[S", 4),
            (b"\x1b[15~", 5),
            (b"\x1b[17~", 6),
            (b"\x1b[18~", 7),
            (b"\x1b[19~", 8),
            (b"\x1b[20~", 9),
            (b"\x1b[21~", 10),
            (b"\x1b[23~", 11),
            (b"\x1b[24~", 12),
        ];
        for (bytes, n) in fixtures {
            assert_eq!(k(bytes).code, KeyCode::F(n), "{bytes:?}");
        }
        assert_eq!(k(b"\x1b[11~").code, KeyCode::F(1));
        assert_eq!(k(b"\x1b[14~").code, KeyCode::F(4));
        assert!(k(b"\x1b[24;3~").modifiers.alt);
    }

    #[test]
    fn ss3_keys() {
        assert_eq!(k(b"\x1bOA").code, KeyCode::Up);
        assert_eq!(k(b"\x1bOD").code, KeyCode::Left);
        assert_eq!(k(b"\x1bOH").code, KeyCode::Home);
        assert_eq!(k(b"\x1bOF").code, KeyCode::End);
        assert_eq!(k(b"\x1bOP").code, KeyCode::F(1));
        assert_eq!(k(b"\x1bOR").code, KeyCode::F(3));
        assert_eq!(k(b"\x1bOS").code, KeyCode::F(4));
    }

    // legacy bytes

    #[test]
    fn legacy_plain_bytes() {
        let e = k(b"a");
        assert_eq!(e.code, KeyCode::Char('a'));
        assert_eq!(e.text.as_deref(), Some("a"));
        let e = k(b"A");
        assert_eq!(e.code, KeyCode::Char('A'));
        assert!(e.modifiers.shift);
        assert_eq!(k(b"\r").code, KeyCode::Enter);
        assert_eq!(k(b"\t").code, KeyCode::Tab);
        assert_eq!(k(b"\x7f").code, KeyCode::Backspace);
        assert_eq!(k(b"\x08").code, KeyCode::Backspace);
        let e = k("é".as_bytes());
        assert_eq!(e.code, KeyCode::Char('é'));
        assert_eq!(e.text.as_deref(), Some("é"));
    }

    #[test]
    fn legacy_ctrl_chars() {
        let e = k(b"\x01");
        assert_eq!(e.code, KeyCode::Char('a'));
        assert_eq!(e.modifiers, m(4));
        assert_eq!(e.text, None);
        assert_eq!(k(b"\x1a").code, KeyCode::Char('z'));
        assert_eq!(k(b"\x00").code, KeyCode::Char(' '));
        assert_eq!(k(b"\x1c").code, KeyCode::Char('4'));
        assert_eq!(k(b"\x1f").code, KeyCode::Char('7'));
    }

    #[test]
    fn legacy_alt_chars() {
        let e = k(b"\x1bx");
        assert_eq!(e.code, KeyCode::Char('x'));
        assert_eq!(e.modifiers, m(2));
        assert_eq!(e.text, None);
        let e = k(b"\x1b\x01");
        assert_eq!(e.modifiers, m(6));
        let e = k(b"\x1b\r");
        assert_eq!(e.code, KeyCode::Enter);
        assert!(e.modifiers.alt);
    }

    #[test]
    fn multiple_events_in_one_feed() {
        let evs = parse(b"ab\x1b[A\x1b[97;5u");
        assert_eq!(evs.len(), 4);
    }

    // escape timeout

    #[test]
    fn lone_esc_waits_then_flushes() {
        let mut p = Parser::new();
        assert!(p.feed(b"\x1b").is_empty());
        assert!(p.has_pending());
        let evs = p.flush();
        assert_eq!(evs, vec![Event::Key(KeyEvent::new(KeyCode::Esc, Modifiers::NONE))]);
        assert!(!p.has_pending());
    }

    #[test]
    fn esc_bracket_flushes_as_alt_bracket() {
        let mut p = Parser::new();
        assert!(p.feed(b"\x1b[").is_empty());
        let evs = p.flush();
        assert_eq!(evs, vec![Event::Key(KeyEvent::new(KeyCode::Char('['), m(2)))]);
    }

    #[test]
    fn truncated_sequence_flush_drops() {
        let mut p = Parser::new();
        assert!(p.feed(b"\x1b[1;5").is_empty());
        assert!(p.flush().is_empty());
        assert_eq!(p.feed(b"a").len(), 1);
    }

    #[test]
    fn double_esc() {
        let mut p = Parser::new();
        let evs = p.feed(b"\x1b\x1b");
        assert_eq!(evs, vec![Event::Key(KeyEvent::new(KeyCode::Esc, Modifiers::NONE))]);
        assert_eq!(p.flush().len(), 1);
    }

    // partial sequences

    #[test]
    fn partial_csi_u_across_feeds() {
        let mut p = Parser::new();
        assert!(p.feed(b"\x1b").is_empty());
        assert!(p.feed(b"[9").is_empty());
        assert!(p.feed(b"7;5").is_empty());
        let evs = p.feed(b"ub");
        assert_eq!(evs.len(), 2);
        let Event::Key(e) = &evs[0] else { panic!() };
        assert_eq!(e.code, KeyCode::Char('a'));
        assert!(e.modifiers.ctrl);
    }

    #[test]
    fn every_split_point_gives_same_events() {
        let input: &[u8] =
            b"x\x1b[97;5:3u\x1b[<0;10;20M\x1b[200~hi\r\nthere\x1b[201~\x1b[I\x1b_Gi=31;OK\x1b\\\x1b[?62;4c\xc3\xa9";
        let whole = parse(input);
        assert_eq!(whole.len(), 8);
        for split in 1..input.len() {
            let mut p = Parser::new();
            let mut evs = p.feed(&input[..split]);
            evs.extend(p.feed(&input[split..]));
            assert_eq!(evs, whole, "split at {split}");
        }
        let mut p = Parser::new();
        let evs: Vec<Event> = input.iter().flat_map(|b| p.feed(std::slice::from_ref(b))).collect();
        assert_eq!(evs, whole);
    }

    #[test]
    fn partial_utf8() {
        let mut p = Parser::new();
        assert!(p.feed(&[0xe2, 0x82]).is_empty());
        let evs = p.feed(&[0xac]);
        let Event::Key(e) = &evs[0] else { panic!() };
        assert_eq!(e.code, KeyCode::Char('€'));
    }

    // mouse

    #[test]
    fn sgr_mouse_cells() {
        let mut p = Parser::new();
        let e = mouse_ev(&mut p, b"\x1b[<0;10;5M");
        assert_eq!(e.kind, MouseKind::Down);
        assert_eq!(e.button, MouseButton::Left);
        assert_eq!((e.x, e.y, e.col, e.row, e.pixel), (9, 4, 9, 4, false));
        let e = mouse_ev(&mut p, b"\x1b[<0;10;5m");
        assert_eq!(e.kind, MouseKind::Up);
        assert_eq!(e.button, MouseButton::Left);
        let e = mouse_ev(&mut p, b"\x1b[<2;1;1M");
        assert_eq!(e.button, MouseButton::Right);
        assert_eq!((e.col, e.row), (0, 0));
        let e = mouse_ev(&mut p, b"\x1b[<1;3;3M");
        assert_eq!(e.button, MouseButton::Middle);
    }

    #[test]
    fn sgr_mouse_drag_move_and_wheel() {
        let mut p = Parser::new();
        let e = mouse_ev(&mut p, b"\x1b[<32;4;4M");
        assert_eq!((e.kind, e.button), (MouseKind::Drag, MouseButton::Left));
        let e = mouse_ev(&mut p, b"\x1b[<35;7;8M");
        assert_eq!((e.kind, e.button), (MouseKind::Move, MouseButton::None));
        assert_eq!((e.col, e.row), (6, 7));
        assert_eq!(mouse_ev(&mut p, b"\x1b[<64;1;1M").kind, MouseKind::ScrollUp);
        assert_eq!(mouse_ev(&mut p, b"\x1b[<65;1;1M").kind, MouseKind::ScrollDown);
        assert_eq!(mouse_ev(&mut p, b"\x1b[<66;1;1M").kind, MouseKind::ScrollLeft);
        assert_eq!(mouse_ev(&mut p, b"\x1b[<67;1;1M").kind, MouseKind::ScrollRight);
        let e = mouse_ev(&mut p, b"\x1b[<128;1;1M");
        assert_eq!((e.kind, e.button), (MouseKind::Down, MouseButton::Extra(8)));
    }

    #[test]
    fn sgr_mouse_modifiers() {
        let mut p = Parser::new();
        let e = mouse_ev(&mut p, b"\x1b[<28;1;1M");
        assert!(e.modifiers.shift && e.modifiers.alt && e.modifiers.ctrl);
        let e = mouse_ev(&mut p, b"\x1b[<80;1;1M");
        assert_eq!(e.kind, MouseKind::ScrollUp);
        assert!(e.modifiers.ctrl);
    }

    #[test]
    fn sgr_pixel_mouse() {
        let mut p = Parser::new();
        p.set_pixel_mouse(Some((10, 20)));
        let e = mouse_ev(&mut p, b"\x1b[<0;105;47M");
        assert!(e.pixel);
        assert_eq!((e.x, e.y), (105, 47));
        assert_eq!((e.col, e.row), (10, 2));
        let e = mouse_ev(&mut p, b"\x1b[<35;0;0M");
        assert_eq!((e.kind, e.col, e.row), (MouseKind::Move, 0, 0));
        p.set_pixel_mouse(None);
        assert!(!mouse_ev(&mut p, b"\x1b[<0;1;1M").pixel);
    }

    // paste and focus

    #[test]
    fn bracketed_paste() {
        assert_eq!(one(b"\x1b[200~hello\x1b[201~"), Event::Paste("hello".into()));
        assert_eq!(
            one(b"\x1b[200~a\r\nb\rc\x1b[A\x1b[201~"),
            Event::Paste("a\nb\nc\x1b[A".into())
        );
        assert_eq!(one(b"\x1b[200~\x1b[201~"), Event::Paste(String::new()));
    }

    #[test]
    fn paste_split_inside_terminator() {
        let mut p = Parser::new();
        assert!(p.feed(b"\x1b[200~ab\x1b[20").is_empty());
        assert!(p.has_pending());
        assert_eq!(p.feed(b"1~x").len(), 2);
        assert!(!p.has_pending());
    }

    #[test]
    fn paste_idle_flush_ends_paste_mode() {
        let mut p = Parser::new();
        assert!(p.feed(b"\x1b[200~abc\x1b[2").is_empty());
        assert!(p.has_pending());
        assert_eq!(p.flush(), vec![Event::Paste("abc\x1b[2".into())]);
        assert!(!p.has_pending());
        assert_eq!(p.feed(b"q").len(), 1);
    }

    #[test]
    fn paste_is_capped() {
        let mut p = Parser::new();
        p.feed(b"\x1b[200~");
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..20 {
            assert!(p.feed(&chunk).is_empty());
        }
        let evs = p.feed(b"\x1b[201~k");
        let [Event::Paste(s), Event::Key(_)] = evs.as_slice() else {
            panic!("{evs:?}")
        };
        assert_eq!(s.len(), MAX_PASTE);
    }

    #[test]
    fn focus() {
        assert_eq!(one(b"\x1b[I"), Event::Focus(true));
        assert_eq!(one(b"\x1b[O"), Event::Focus(false));
    }

    // replies

    #[test]
    fn reply_da1_and_da2() {
        assert_eq!(reply(b"\x1b[?62;22c"), Reply::PrimaryAttributes(vec![62, 22]));
        assert_eq!(
            reply(b"\x1b[>1;4000;29c"),
            Reply::SecondaryAttributes(vec![1, 4000, 29])
        );
    }

    #[test]
    fn reply_keyboard_flags() {
        assert_eq!(reply(b"\x1b[?0u"), Reply::KeyboardFlags(0));
        assert_eq!(reply(b"\x1b[?15u"), Reply::KeyboardFlags(15));
    }

    #[test]
    fn reply_graphics() {
        assert_eq!(
            reply(b"\x1b_Gi=31;OK\x1b\\"),
            Reply::Graphics(GraphicsReply {
                id: Some(31),
                number: None,
                placement: None,
                ok: true,
                message: "OK".into()
            })
        );
        let Reply::Graphics(g) = reply(b"\x1b_Gi=32,p=4;EBADF:could not open shm\x1b\\") else {
            panic!()
        };
        assert_eq!((g.id, g.placement, g.ok), (Some(32), Some(4), false));
        assert_eq!(g.message, "EBADF:could not open shm");
    }

    #[test]
    fn reply_window_reports() {
        assert_eq!(reply(b"\x1b[6;20;10t"), Reply::CellSize { width: 10, height: 20 });
        assert_eq!(
            reply(b"\x1b[4;800;1200t"),
            Reply::WindowSize {
                width: 1200,
                height: 800
            }
        );
        assert_eq!(reply(b"\x1b[8;40;120t"), Reply::TextAreaCells { cols: 120, rows: 40 });
    }

    #[test]
    fn reply_decrpm() {
        assert_eq!(
            reply(b"\x1b[?2026;2$y"),
            Reply::Mode {
                mode: 2026,
                private: true,
                state: ModeState::Reset
            }
        );
        assert_eq!(
            reply(b"\x1b[?1016;0$y"),
            Reply::Mode {
                mode: 1016,
                private: true,
                state: ModeState::NotRecognized
            }
        );
        assert!(ModeState::PermanentlySet.is_supported());
        assert!(!ModeState::PermanentlyReset.is_supported());
    }

    #[test]
    fn reply_cpr() {
        let mut p = Parser::new();
        p.expect_cpr();
        assert_eq!(
            p.feed(b"\x1b[12;3R"),
            vec![Event::Reply(Reply::CursorPosition { row: 12, col: 3 })]
        );
        // answered: the same bytes are modified f3 again
        let e = k(b"\x1b[1;5R");
        assert_eq!(e.code, KeyCode::F(3));
        assert!(e.modifiers.ctrl);
        let evs = p.feed(b"\x1b[1;2R");
        let [Event::Key(e)] = evs.as_slice() else { panic!() };
        assert_eq!(e.code, KeyCode::F(3));
        p.expect_cpr();
        p.expect_cpr();
        assert_eq!(p.feed(b"\x1b[1;2R\x1b[1;4R").len(), 2);
        p.expect_cpr();
        p.cancel_cpr();
        assert!(matches!(p.feed(b"\x1b[1;2R").as_slice(), [Event::Key(_)]));
    }

    #[test]
    fn resize_notification_updates_pixel_cell() {
        let mut p = Parser::new();
        p.set_pixel_mouse(Some((10, 20)));
        assert_eq!(
            p.feed(b"\x1b[48;40;120;960;1440t"),
            vec![Event::Resize {
                cols: 120,
                rows: 40,
                width_px: 1440,
                height_px: 960
            }]
        );
        assert_eq!(p.cell_px(), Some((12, 24)));
        let e = mouse_ev(&mut p, b"\x1b[<0;25;50M");
        assert_eq!((e.col, e.row), (2, 2));
        // a zero pixel size keeps the old cell
        p.feed(b"\x1b[48;40;120;0;0t");
        assert_eq!(p.cell_px(), Some((12, 24)));
        // cell mode stays cell mode
        let mut q = Parser::new();
        q.feed(b"\x1b[48;40;120;960;1440t");
        assert!(!mouse_ev(&mut q, b"\x1b[<0;1;1M").pixel);
    }

    #[test]
    fn oversized_csi_is_discarded() {
        let mut input = b"\x1b[".to_vec();
        input.extend(std::iter::repeat_n(b'1', 300));
        input.extend(b";5u");
        input.push(b'z');
        assert_eq!(parse(&input).len(), 1);
        let mut p = Parser::new();
        let mut evs = Vec::new();
        for c in input.chunks(7) {
            evs.extend(p.feed(c));
        }
        let [Event::Key(e)] = evs.as_slice() else {
            panic!("{evs:?}")
        };
        assert_eq!(e.code, KeyCode::Char('z'));
    }

    #[test]
    fn oversized_string_is_discarded() {
        for (intro, end) in [
            (&b"\x1b]"[..], &b"\x07"[..]),
            (b"\x1b_G", b"\x1b\\"),
            (b"\x1bP", b"\x1b\\"),
        ] {
            let mut input = intro.to_vec();
            input.extend(std::iter::repeat_n(b'a', MAX_STRING + 100));
            input.extend(b"\x1b[A");
            input.extend(std::iter::repeat_n(b'b', 50));
            input.extend(end);
            input.push(b'z');
            let mut p = Parser::new();
            let mut evs = Vec::new();
            for c in input.chunks(4093) {
                evs.extend(p.feed(c));
            }
            let [Event::Key(e)] = evs.as_slice() else {
                panic!("{evs:?}")
            };
            assert_eq!(e.code, KeyCode::Char('z'));
            assert!(!p.has_pending());
        }
    }

    #[test]
    fn long_string_split_in_many_feeds() {
        let mut input = b"\x1b]99;".to_vec();
        input.extend(std::iter::repeat_n(b'a', 10_000));
        input.extend(b"\x1b\\");
        let mut p = Parser::new();
        let mut evs = Vec::new();
        for c in input.chunks(3) {
            evs.extend(p.feed(c));
        }
        let [Event::Reply(Reply::Osc { code: 99, data })] = evs.as_slice() else {
            panic!()
        };
        assert_eq!(data.len(), 10_000);
    }

    #[test]
    fn extra_buttons_keep_motion_and_release() {
        let mut p = Parser::new();
        let e = mouse_ev(&mut p, b"\x1b[<128;1;1M");
        assert_eq!((e.kind, e.button), (MouseKind::Down, MouseButton::Extra(8)));
        let e = mouse_ev(&mut p, b"\x1b[<160;1;1M");
        assert_eq!((e.kind, e.button), (MouseKind::Drag, MouseButton::Extra(8)));
        let e = mouse_ev(&mut p, b"\x1b[<161;1;1M");
        assert_eq!((e.kind, e.button), (MouseKind::Drag, MouseButton::Extra(9)));
        let e = mouse_ev(&mut p, b"\x1b[<129;1;1m");
        assert_eq!((e.kind, e.button), (MouseKind::Up, MouseButton::Extra(9)));
        let e = mouse_ev(&mut p, b"\x1b[<192;1;1M");
        assert_eq!((e.kind, e.button), (MouseKind::Down, MouseButton::Extra(12)));
        let e = mouse_ev(&mut p, b"\x1b[<33;1;1M");
        assert_eq!((e.kind, e.button), (MouseKind::Drag, MouseButton::Middle));
        let e = mouse_ev(&mut p, b"\x1b[<34;1;1M");
        assert_eq!((e.kind, e.button), (MouseKind::Drag, MouseButton::Right));
        let e = mouse_ev(&mut p, b"\x1b[<3;1;1m");
        assert_eq!((e.kind, e.button), (MouseKind::Up, MouseButton::None));
        let e = mouse_ev(&mut p, b"\x1b[<52;1;1M");
        assert_eq!((e.kind, e.button), (MouseKind::Drag, MouseButton::Left));
        assert!(e.modifiers.shift && e.modifiers.ctrl);
        let e = mouse_ev(&mut p, b"\x1b[<96;1;1M");
        assert_eq!(e.kind, MouseKind::ScrollUp);
    }

    #[test]
    fn associated_text_wins_over_synthesis() {
        // option-layer / dead key text differs from the key
        let e = k(b"\x1b[101;3;233u");
        assert_eq!(e.text.as_deref(), Some("é"));
        assert!(e.modifiers.alt);
        let e = k(b"\x1b[97;3u");
        assert_eq!(e.text, None);
    }

    #[test]
    fn reply_xtversion_and_osc() {
        assert_eq!(
            reply(b"\x1bP>|kitty(0.40.1)\x1b\\"),
            Reply::Version("kitty(0.40.1)".into())
        );
        assert_eq!(
            reply(b"\x1b]99;i=insider:p=?;a=focus\x1b\\"),
            Reply::Osc {
                code: 99,
                data: "i=insider:p=?;a=focus".into()
            }
        );
        assert_eq!(
            reply(b"\x1b]22;default\x07"),
            Reply::Osc {
                code: 22,
                data: "default".into()
            }
        );
    }

    #[test]
    fn reply_default_bg_split_mid_sequence() {
        let mut p = Parser::new();
        assert!(p.feed(b"\x1b]11;rgb:2828/0d").is_empty());
        assert_eq!(
            p.feed(b"0d/0505\x1b\\"),
            vec![Event::Reply(Reply::DefaultBg([0x28, 0x0d, 0x05]))]
        );
    }

    #[test]
    fn reply_default_bg_split_inside_st() {
        let mut p = Parser::new();
        assert!(p.feed(b"\x1b]11;rgb:fafa/fafa/f0f0\x1b").is_empty());
        assert_eq!(p.feed(b"\\"), vec![Event::Reply(Reply::DefaultBg([0xfa, 0xfa, 0xf0]))]);
    }

    #[test]
    fn reply_default_bg() {
        assert_eq!(
            reply(b"\x1b]11;rgb:2828/0d0d/0505\x1b\\"),
            Reply::DefaultBg([0x28, 0x0d, 0x05])
        );
        assert_eq!(reply(b"\x1b]11;rgb:ff/80/00\x07"), Reply::DefaultBg([0xff, 0x80, 0x00]));
        assert_eq!(reply(b"\x1b]11;rgb:f/0/8\x07"), Reply::DefaultBg([0xff, 0x00, 0x88]));
        assert_eq!(
            reply(b"\x1b]11;rgb:fff/000/800\x1b\\"),
            Reply::DefaultBg([0xff, 0x00, 0x80])
        );
        for bad in [
            &b"\x1b]11;rgb:zz/00/00\x07"[..],
            b"\x1b]11;rgb:00/00\x07",
            b"\x1b]11;rgb:00/00/00/00\x07",
            b"\x1b]11;rgb:00000/00/00\x07",
            b"\x1b]11;rgb://\x07",
            b"\x1b]11;#000000\x07",
            b"\x1b]11;?\x07",
        ] {
            assert!(!matches!(reply(bad), Reply::DefaultBg(_)), "{bad:?}");
        }
        // other osc codes with a colour payload stay generic
        assert!(matches!(
            reply(b"\x1b]10;rgb:ff/ff/ff\x07"),
            Reply::Osc { code: 10, .. }
        ));
    }

    #[test]
    fn unknown_sequences_are_dropped() {
        assert!(parse(b"\x1b[?1;2;3x").is_empty());
        assert!(parse(b"\x1bP1$r0m\x1b\\").is_empty());
        assert_eq!(parse(b"\x1b[99zq").len(), 1);
    }

    #[test]
    fn modifier_bits_round_trip() {
        for b in 0..=255u8 {
            assert_eq!(Modifiers::from_bits(b).bits(), b);
        }
    }
}
