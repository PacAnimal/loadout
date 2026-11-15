//! Escape string helpers: synchronized output, text sizing, hyperlinks, clipboard, pointer shapes,
//! notifications and the window title.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use std::fmt::Write as _;

pub const SYNC_BEGIN: &str = "\x1b[?2026h";
pub const SYNC_END: &str = "\x1b[?2026l";
/// Kitty in-band resize notifications (mode 2048).
pub const RESIZE_REPORTS_ON: &str = crate::mouse::RESIZE_REPORTS_ON;
pub const RESIZE_REPORTS_OFF: &str = crate::mouse::RESIZE_REPORTS_OFF;
const ST: &str = "\x1b\\";

fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// Horizontal alignment of text within its OSC 66 box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HAlign {
    #[default]
    Left,
    Right,
    Center,
}

/// Vertical alignment of text within its OSC 66 box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VAlign {
    #[default]
    Top,
    Bottom,
    Center,
}

/// OSC 66 text-sizing metadata. Zero / default fields are omitted from the sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextSize {
    /// scale 1..=7 (cells per side); 0 or 1 means unscaled
    pub scale: u8,
    /// width in cells 0..=7; 0 lets the terminal measure the text
    pub width: u8,
    /// fractional scale numerator 0..=15
    pub numerator: u8,
    /// fractional scale denominator 0..=15 (must exceed numerator to take effect)
    pub denominator: u8,
    pub valign: VAlign,
    pub halign: HAlign,
}

impl TextSize {
    pub fn scaled(scale: u8) -> Self {
        Self {
            scale,
            ..Self::default()
        }
    }

    fn metadata(&self) -> String {
        let mut parts = Vec::new();
        if self.scale > 1 {
            parts.push(format!("s={}", self.scale.min(7)));
        }
        if self.width > 0 {
            parts.push(format!("w={}", self.width.min(7)));
        }
        if self.numerator > 0 {
            parts.push(format!("n={}", self.numerator.min(15)));
        }
        if self.denominator > 0 {
            parts.push(format!("d={}", self.denominator.min(15)));
        }
        match self.valign {
            VAlign::Top => {}
            VAlign::Bottom => parts.push("v=1".into()),
            VAlign::Center => parts.push("v=2".into()),
        }
        match self.halign {
            HAlign::Left => {}
            HAlign::Right => parts.push("h=1".into()),
            HAlign::Center => parts.push("h=2".into()),
        }
        parts.join(":")
    }
}

/// Characters that attach to the previous one; text is never split before them.
fn is_extender(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036f | 0x0483..=0x0489 | 0x0591..=0x05bd | 0x0610..=0x061a | 0x064b..=0x065f
        | 0x0900..=0x0903 | 0x093a..=0x094f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x200c | 0x200d
        | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0xfe20..=0xfe2f | 0x1f3fb..=0x1f3ff | 0xe0020..=0xe007f
        | 0xe0100..=0xe01ef)
}

/// Splits `text` into pieces of at most `max` bytes, only between user-perceived characters.
fn split_clusters(text: &str, max: usize) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut last_break = 0;
    let mut prev_zwj = false;
    for (i, c) in text.char_indices() {
        if i > start && !is_extender(c) && !prev_zwj {
            last_break = i;
        }
        let end = i + c.len_utf8();
        if end - start > max && last_break > start {
            pieces.push(&text[start..last_break]);
            start = last_break;
        }
        prev_zwj = c == '\u{200d}';
    }
    if start < text.len() {
        pieces.push(&text[start..]);
    }
    pieces
}

/// OSC 66 sized text. The terminal limits one sequence to 4096 bytes of text: with `width == 0` longer text
/// is split into several sequences; with an explicit width it is one sequence, truncated if needed.
/// Splits never cut a character or a combining sequence.
pub fn sized_text(size: &TextSize, text: &str) -> String {
    let meta = size.metadata();
    let text = clean(text);
    let pieces = split_clusters(&text, 4096);
    let pieces = if size.width > 0 {
        &pieces[..pieces.len().min(1)]
    } else {
        &pieces[..]
    };
    let mut out = String::new();
    for piece in pieces {
        let _ = write!(out, "\x1b]66;{meta};{piece}{ST}");
    }
    out
}

/// OSC 8 hyperlink opener; pass the same `id` for split runs of one link. Close with [`HYPERLINK_END`].
pub fn hyperlink_start(url: &str, id: Option<&str>) -> String {
    let params = id
        .map(|i| format!("id={}", clean(i).replace([':', ';'], "_")))
        .unwrap_or_default();
    format!("\x1b]8;{params};{}{ST}", clean(url))
}

pub const HYPERLINK_END: &str = "\x1b]8;;\x1b\\";

/// Wraps `text` in an OSC 8 hyperlink.
pub fn hyperlink(url: &str, id: Option<&str>, text: &str) -> String {
    format!("{}{text}{HYPERLINK_END}", hyperlink_start(url, id))
}

/// OSC 52 write of `data` to the system clipboard (`c`).
pub fn clipboard_copy(data: &str) -> String {
    format!("\x1b]52;c;{}{ST}", STANDARD.encode(data))
}

/// Mouse pointer shapes (OSC 22, CSS cursor names).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerShape {
    Default,
    Text,
    Pointer,
    Help,
    Wait,
    Progress,
    Crosshair,
    Cell,
    VerticalText,
    Move,
    EResize,
    NeResize,
    NwResize,
    NResize,
    SeResize,
    SwResize,
    SResize,
    WResize,
    EwResize,
    NsResize,
    NeswResize,
    NwseResize,
    ZoomIn,
    ZoomOut,
    Alias,
    Copy,
    NotAllowed,
    NoDrop,
    Grab,
    Grabbing,
    ColResize,
    RowResize,
    ContextMenu,
    AllScroll,
}

impl PointerShape {
    pub fn name(self) -> &'static str {
        use PointerShape::*;
        match self {
            Default => "default",
            Text => "text",
            Pointer => "pointer",
            Help => "help",
            Wait => "wait",
            Progress => "progress",
            Crosshair => "crosshair",
            Cell => "cell",
            VerticalText => "vertical-text",
            Move => "move",
            EResize => "e-resize",
            NeResize => "ne-resize",
            NwResize => "nw-resize",
            NResize => "n-resize",
            SeResize => "se-resize",
            SwResize => "sw-resize",
            SResize => "s-resize",
            WResize => "w-resize",
            EwResize => "ew-resize",
            NsResize => "ns-resize",
            NeswResize => "nesw-resize",
            NwseResize => "nwse-resize",
            ZoomIn => "zoom-in",
            ZoomOut => "zoom-out",
            Alias => "alias",
            Copy => "copy",
            NotAllowed => "not-allowed",
            NoDrop => "no-drop",
            Grab => "grab",
            Grabbing => "grabbing",
            ColResize => "col-resize",
            RowResize => "row-resize",
            ContextMenu => "context-menu",
            AllScroll => "all-scroll",
        }
    }
}

/// Sets the pointer shape for the current stack entry.
pub fn pointer_shape(shape: PointerShape) -> String {
    format!("\x1b]22;{}{ST}", shape.name())
}

/// Pushes a pointer shape onto the terminal's shape stack.
pub fn pointer_push(shape: PointerShape) -> String {
    format!("\x1b]22;>{}{ST}", shape.name())
}

/// Pops the pointer shape stack.
pub const POINTER_POP: &str = "\x1b]22;<\x1b\\";

/// Queries support for shapes; the reply is `OSC 22 ; 1,0,... ST` in the same order.
pub fn pointer_query(shapes: &[PointerShape]) -> String {
    let names: Vec<&str> = shapes.iter().map(|s| s.name()).collect();
    format!("\x1b]22;?{}{ST}", names.join(","))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Urgency {
    Low,
    #[default]
    Normal,
    Critical,
}

/// An OSC 99 desktop notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification<'a> {
    /// identifier for later updates / close; restricted to `[a-zA-Z0-9_+.-]`
    pub id: &'a str,
    pub title: &'a str,
    pub body: Option<&'a str>,
    pub urgency: Urgency,
    /// only show when the window is not focused
    pub only_when_unfocused: bool,
}

fn safe_id(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
        .collect()
}

/// Encodes a notification: title chunk (`d=0`), then body (`d=1`). Payloads are base64 (`e=1`).
pub fn notify(n: &Notification<'_>) -> String {
    let id = safe_id(n.id);
    let mut common = format!("i={id}");
    match n.urgency {
        Urgency::Normal => {}
        Urgency::Low => common.push_str(":u=0"),
        Urgency::Critical => common.push_str(":u=2"),
    }
    if n.only_when_unfocused {
        common.push_str(":o=unfocused");
    }
    let title = STANDARD.encode(clean(n.title));
    match n.body {
        None => format!("\x1b]99;{common}:d=1:e=1:p=title;{title}{ST}"),
        Some(body) => {
            let body = STANDARD.encode(clean(body));
            format!("\x1b]99;{common}:d=0:e=1:p=title;{title}{ST}\x1b]99;{common}:d=1:e=1:p=body;{body}{ST}")
        }
    }
}

/// Closes a notification by id.
pub fn notify_close(id: &str) -> String {
    format!("\x1b]99;i={}:p=close;{ST}", safe_id(id))
}

/// Asks the terminal which notification features it supports (reply is OSC 99 with `p=?`).
pub fn notify_query(id: &str) -> String {
    format!("\x1b]99;i={}:p=?;{ST}", safe_id(id))
}

/// OSC 2 window title.
pub fn window_title(title: &str) -> String {
    format!("\x1b]2;{}{ST}", clean(title))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync() {
        assert_eq!(SYNC_BEGIN, "\x1b[?2026h");
        assert_eq!(SYNC_END, "\x1b[?2026l");
    }

    #[test]
    fn sized_text_metadata() {
        assert_eq!(sized_text(&TextSize::scaled(3), "42"), "\x1b]66;s=3;42\x1b\\");
        assert_eq!(sized_text(&TextSize::default(), "x"), "\x1b]66;;x\x1b\\");
        let t = TextSize {
            scale: 2,
            width: 3,
            numerator: 1,
            denominator: 2,
            valign: VAlign::Center,
            halign: HAlign::Right,
        };
        assert_eq!(sized_text(&t, "9.5"), "\x1b]66;s=2:w=3:n=1:d=2:v=2:h=1;9.5\x1b\\");
    }

    #[test]
    fn sized_text_strips_controls_and_splits() {
        assert_eq!(sized_text(&TextSize::scaled(2), "a\x1bb"), "\x1b]66;s=2;ab\x1b\\");
        let long = "x".repeat(5000);
        let out = sized_text(&TextSize::scaled(2), &long);
        assert_eq!(out.matches("\x1b]66;").count(), 2);
        assert!(out.starts_with(&format!("\x1b]66;s=2;{}\x1b\\", "x".repeat(4096))));
        assert_eq!(sized_text(&TextSize::scaled(2), ""), "");
    }

    #[test]
    fn sized_text_with_width_is_one_sequence() {
        let t = TextSize {
            width: 2,
            ..TextSize::scaled(2)
        };
        let out = sized_text(&t, &"x".repeat(5000));
        assert_eq!(out.matches("\x1b]66;").count(), 1);
        assert_eq!(sized_text(&t, "ab"), "\x1b]66;s=2:w=2;ab\x1b\\");
    }

    #[test]
    fn sized_text_splits_on_cluster_boundaries() {
        // 4095 ascii + e + combining acute: the cluster must move whole into the second piece
        let text = format!("{}e\u{301}z", "a".repeat(4095));
        let out = sized_text(&TextSize::scaled(2), &text);
        let pieces: Vec<&str> = out.split("\x1b\\").filter(|s| !s.is_empty()).collect();
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[1], "\x1b]66;s=2;e\u{301}z");
        // multibyte chars never split
        let text = "é".repeat(3000);
        for piece in sized_text(&TextSize::scaled(2), &text)
            .split("\x1b\\")
            .filter(|s| !s.is_empty())
        {
            let body = piece.split_once(";s=2;").unwrap().1;
            assert!(body.len() <= 4096 && body.chars().all(|c| c == 'é'));
        }
        // zwj emoji sequences stay together
        let fam = "\u{1f468}\u{200d}\u{1f469}";
        assert_eq!(split_clusters(&format!("ab{fam}"), 3), vec!["ab", fam]);
    }

    #[test]
    fn hyperlinks() {
        assert_eq!(
            hyperlink("https://example.com", Some("l1"), "here"),
            "\x1b]8;id=l1;https://example.com\x1b\\here\x1b]8;;\x1b\\"
        );
        assert_eq!(hyperlink_start("file:///tmp", None), "\x1b]8;;file:///tmp\x1b\\");
    }

    #[test]
    fn clipboard() {
        assert_eq!(clipboard_copy("hi"), "\x1b]52;c;aGk=\x1b\\");
    }

    #[test]
    fn pointer_shapes() {
        assert_eq!(pointer_shape(PointerShape::Pointer), "\x1b]22;pointer\x1b\\");
        assert_eq!(pointer_shape(PointerShape::EwResize), "\x1b]22;ew-resize\x1b\\");
        assert_eq!(pointer_push(PointerShape::Text), "\x1b]22;>text\x1b\\");
        assert_eq!(POINTER_POP, "\x1b]22;<\x1b\\");
        assert_eq!(
            pointer_query(&[PointerShape::Default, PointerShape::Grab]),
            "\x1b]22;?default,grab\x1b\\"
        );
    }

    #[test]
    fn notifications() {
        let n = Notification {
            id: "cpu alert",
            title: "Hi",
            body: Some("there"),
            urgency: Urgency::Critical,
            only_when_unfocused: false,
        };
        assert_eq!(
            notify(&n),
            "\x1b]99;i=cpualert:u=2:d=0:e=1:p=title;SGk=\x1b\\\x1b]99;i=cpualert:u=2:d=1:e=1:p=body;dGhlcmU=\x1b\\"
        );
        let n = Notification {
            id: "a",
            title: "Hi",
            body: None,
            urgency: Urgency::Normal,
            only_when_unfocused: true,
        };
        assert_eq!(notify(&n), "\x1b]99;i=a:o=unfocused:d=1:e=1:p=title;SGk=\x1b\\");
        assert_eq!(notify_close("a"), "\x1b]99;i=a:p=close;\x1b\\");
        assert_eq!(notify_query("q"), "\x1b]99;i=q:p=?;\x1b\\");
    }

    #[test]
    fn title() {
        assert_eq!(window_title("insider\x07"), "\x1b]2;insider\x1b\\");
    }
}
