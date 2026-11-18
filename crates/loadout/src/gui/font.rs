//! Bundled fonts, cell metrics and a glyph cache. Text uses JetBrains Mono (regular and bold), the
//! reference kitty config's font; sized text is the same face in a scaled cell, as kitty draws OSC 66.
//! Box-drawing and block characters are drawn procedurally so they join across cells.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::rc::Rc;

use fontdue::{Font, FontSettings};

const REGULAR: &[u8] = include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../../assets/fonts/JetBrainsMono-Bold.ttf");

/// Grid font size in logical px; times the scale factor gives device px. kitty's `font_size 14`
/// at macOS's 72 dpi.
pub const FONT_PX: f32 = 14.0;
/// kitty's `modify_font cell_height -2px`: a px adjustment is added to the device-px cell height.
const CELL_HEIGHT_ADJUST: i32 = -2;
/// kitty's `window_padding_width 2` (pt, = logical px at 72 dpi).
const PADDING: f64 = 2.0;
/// Cached masks before the cache is dropped and refilled.
const CACHE_MAX: usize = 4096;

/// Cell geometry in device px for one scale factor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellMetrics {
    pub width: u16,
    pub height: u16,
    /// baseline offset from the cell top
    pub baseline: u16,
    /// grid font size in device px
    pub px: f32,
    pub scale: f64,
    /// window padding around the grid, device px
    pub pad: u32,
    /// top left of the grid in the window, device px: the padding, plus half of what is left over
    /// past the last whole cell ([`CellMetrics::placed`])
    pub inset: (u32, u32),
}

impl CellMetrics {
    /// Line thickness for underlines and box drawing.
    pub fn stroke(&self) -> u32 {
        (f64::from(self.height) / 16.0).round().max(1.0) as u32
    }

    pub fn cell(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    /// Box-drawing line thickness in device px, as kitty draws the reference config's `box_drawing_scale`
    /// (0.75 pt light, 1.5 pt heavy; a pt is a logical px on macOS): rounded up, so 1 px light lines
    /// at 1× and 2 px on Retina.
    pub fn box_stroke(&self, heavy: bool) -> u32 {
        let pt = if heavy { 1.5 } else { 0.75 };
        (pt * self.scale).ceil().max(1.0) as u32
    }

    /// Device px of the top left of cell (col, row) in the window.
    pub fn origin(&self, col: u16, row: u16) -> (i64, i64) {
        (
            i64::from(self.inset.0) + i64::from(col) * i64::from(self.width),
            i64::from(self.inset.1) + i64::from(row) * i64::from(self.height),
        )
    }

    /// These metrics with the grid centred in a window of `px` device px, as kitty's default
    /// `placement_strategy center` places it.
    pub fn placed(self, px: (u32, u32)) -> Self {
        let (cols, rows) = self.grid(px);
        let inset = |v: u32, n: u16, cell: u16| {
            let left = v.saturating_sub(2 * self.pad + u32::from(n) * u32::from(cell));
            self.pad + left / 2
        };
        Self {
            inset: (inset(px.0, cols, self.width), inset(px.1, rows, self.height)),
            ..self
        }
    }

    /// Whole cells that fit `px` device px inside the padding.
    pub fn grid(&self, px: (u32, u32)) -> (u16, u16) {
        let inner = |v: u32| v.saturating_sub(2 * self.pad);
        let cols = inner(px.0) / u32::from(self.width.max(1));
        let rows = inner(px.1) / u32::from(self.height.max(1));
        (
            u16::try_from(cols).unwrap_or(u16::MAX),
            u16::try_from(rows).unwrap_or(u16::MAX),
        )
    }
}

/// Which face a glyph comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Face {
    Regular,
    Bold,
}

/// An 8-bit coverage mask; `x`/`y` place its top-left relative to the cell's top-left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mask {
    pub x: i32,
    pub y: i32,
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    ch: char,
    /// the shaped glyph, 0 for `ch`'s own
    glyph: u16,
    face: Face,
    px: u32,
    cell: (u16, u16),
}

pub struct Fonts {
    regular: Font,
    bold: Font,
    /// the same faces for shaping (regular, bold)
    shapers: [rustybuzz::Face<'static>; 2],
    cache: RefCell<HashMap<Key, Rc<Mask>>>,
    /// cells measured as macOS kitty does (CoreText), else as kitty elsewhere (FreeType): this OS's
    /// by default; the goldens pin one so they hold on every OS
    pub coretext: bool,
}

impl std::fmt::Debug for Fonts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fonts").finish_non_exhaustive()
    }
}

fn shaper(bytes: &'static [u8]) -> io::Result<rustybuzz::Face<'static>> {
    rustybuzz::Face::from_slice(bytes, 0).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "font"))
}

fn parse(bytes: &'static [u8]) -> io::Result<Font> {
    Font::from_bytes(bytes, FontSettings::default()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

impl Fonts {
    pub fn load() -> io::Result<Self> {
        Ok(Self {
            regular: parse(REGULAR)?,
            bold: parse(BOLD)?,
            shapers: [shaper(REGULAR)?, shaper(BOLD)?],
            cache: RefCell::new(HashMap::new()),
            coretext: cfg!(target_os = "macos"),
        })
    }

    fn font(&self, face: Face) -> &Font {
        match face {
            Face::Regular => &self.regular,
            Face::Bold => &self.bold,
        }
    }

    /// Cell metrics of the grid font at `FONT_PX × scale` device px, as kitty computes them on this
    /// OS ([`kitty_cell`]). Cells don't scale linearly: a 2× cell is not two 1× cells.
    pub fn metrics(&self, scale: f64) -> CellMetrics {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let px = (f64::from(FONT_PX) * scale) as f32;
        let (width, height, baseline) = self.cell_at(px);
        CellMetrics {
            width,
            height,
            baseline,
            px,
            scale,
            pad: (PADDING * scale).round() as u32,
            inset: ((PADDING * scale).round() as u32, (PADDING * scale).round() as u32),
        }
    }

    /// kitty's cell (width, height, baseline) for the grid font at `px` device px ([`kitty_cell`]).
    pub fn cell_at(&self, px: f32) -> (u16, u16, u16) {
        let line = self
            .regular
            .horizontal_line_metrics(px)
            .map_or((px * 0.8, -px * 0.2, 0.0), |l| (l.ascent, l.descent, l.line_gap));
        let advance = (' '..='~')
            .filter(|&c| self.has_glyph(Face::Regular, c))
            .map(|c| self.regular.metrics(c, px).advance_width)
            .fold(0.0f32, f32::max);
        kitty_cell(self.coretext, line, advance)
    }

    pub fn has_glyph(&self, face: Face, ch: char) -> bool {
        self.font(face).lookup_glyph_index(ch) != 0
    }

    /// Mask of a grid character placed relative to the cell top-left. Space and other blank
    /// characters give `None`; characters missing from the font give a hollow box.
    pub fn cell_glyph(&self, ch: char, bold: bool, m: &CellMetrics) -> Option<Rc<Mask>> {
        self.shaped_glyph(ch, 0, bold, m)
    }

    /// The glyphs `text` shapes to in the regular or `bold` face, one per char, as kitty shapes a run
    /// of cells (HarfBuzz, the font's default features: JetBrains Mono's contextual alternates and
    /// ligatures); `None` when the run does not map one glyph to one char.
    pub fn shape(&self, text: &str, bold: bool) -> Option<Vec<u16>> {
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(text);
        let out = rustybuzz::shape(&self.shapers[usize::from(bold)], &[], buf);
        let glyphs: Vec<u16> = out.glyph_infos().iter().map(|g| g.glyph_id as u16).collect();
        (glyphs.len() == text.chars().count()).then_some(glyphs)
    }

    /// [`Fonts::cell_glyph`] drawn as the shaped glyph `glyph` of its face (0: `ch`'s own). Box drawing
    /// stays procedural, as kitty draws it.
    pub fn shaped_glyph(&self, ch: char, glyph: u16, bold: bool, m: &CellMetrics) -> Option<Rc<Mask>> {
        if ch.is_whitespace() || ch.is_control() || ch == '\u{2800}' {
            return None;
        }
        let face = if bold && self.has_glyph(Face::Bold, ch) {
            Face::Bold
        } else {
            Face::Regular
        };
        // a glyph shaped in the bold face means nothing in the regular one
        let glyph = if bold == (face == Face::Bold) { glyph } else { 0 };
        let key = Key {
            ch,
            glyph,
            face,
            px: m.px.to_bits(),
            cell: m.cell(),
        };
        Some(self.cached(key, || {
            if let Some(mask) = box_glyph(ch, m) {
                return mask;
            }
            if !self.has_glyph(face, ch) {
                return hollow_box(m);
            }
            let (gm, data) = if glyph == 0 {
                self.font(face).rasterize(ch, m.px)
            } else {
                self.font(face).rasterize_indexed(glyph, m.px)
            };
            Mask {
                x: gm.xmin,
                y: i32::from(m.baseline) - gm.ymin - gm.height as i32,
                width: gm.width,
                height: gm.height,
                data,
            }
        }))
    }

    fn cached(&self, key: Key, make: impl FnOnce() -> Mask) -> Rc<Mask> {
        if let Some(m) = self.cache.borrow().get(&key) {
            return m.clone();
        }
        let mask = Rc::new(make());
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= CACHE_MAX {
            cache.clear();
        }
        cache.insert(key, mask.clone());
        mask
    }

    /// Cached masks, for tests.
    pub fn cached_len(&self) -> usize {
        self.cache.borrow().len()
    }
}

/// A rectangle outline `w`×`h` with stroke `t`.
fn outline(w: usize, h: usize, t: usize) -> Mask {
    let mut data = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            if x < t || y < t || x + t >= w || y + t >= h {
                data[y * w + x] = 255;
            }
        }
    }
    Mask {
        width: w,
        height: h,
        data,
        ..Mask::default()
    }
}

/// The visible fallback for a missing glyph: a hollow box inside the cell.
fn hollow_box(m: &CellMetrics) -> Mask {
    let (cw, ch) = (usize::from(m.width), usize::from(m.height));
    let pad_x = (cw / 6).max(1).min(cw / 2);
    let pad_y = (ch / 5).max(1).min(ch / 2);
    let w = cw.saturating_sub(2 * pad_x).max(1);
    let h = ch.saturating_sub(2 * pad_y).max(1);
    let mut mask = outline(w, h, m.stroke() as usize);
    mask.x = pad_x as i32;
    mask.y = pad_y as i32;
    mask
}

/// Which arms a light box-drawing character has: (up, down, left, right), and whether its corner
/// is rounded.
fn box_arms(ch: char) -> Option<([bool; 4], bool)> {
    let a = |u, d, l, r| Some(([u, d, l, r], false));
    match ch {
        '─' | '━' => a(false, false, true, true),
        '│' | '┃' => a(true, true, false, false),
        '┌' => a(false, true, false, true),
        '┐' => a(false, true, true, false),
        '└' => a(true, false, false, true),
        '┘' => a(true, false, true, false),
        '├' => a(true, true, false, true),
        '┤' => a(true, true, true, false),
        '┬' => a(false, true, true, true),
        '┴' => a(true, false, true, true),
        '┼' => a(true, true, true, true),
        '╴' => a(false, false, true, false),
        '╵' => a(true, false, false, false),
        '╶' => a(false, false, false, true),
        '╷' => a(false, true, false, false),
        '╭' => Some(([false, true, false, true], true)),
        '╮' => Some(([false, true, true, false], true)),
        '╯' => Some(([true, false, true, false], true)),
        '╰' => Some(([true, false, false, true], true)),
        _ => None,
    }
}

/// Block elements as fractions of the cell: (x0, y0, x1, y1, coverage).
fn block_rect(ch: char) -> Option<(f32, f32, f32, f32, u8)> {
    let full = |x0, y0, x1, y1| Some((x0, y0, x1, y1, 255));
    match ch {
        '█' => full(0.0, 0.0, 1.0, 1.0),
        '▀' => full(0.0, 0.0, 1.0, 0.5),
        '▔' => full(0.0, 0.0, 1.0, 0.125),
        '▕' => full(0.875, 0.0, 1.0, 1.0),
        '▐' => full(0.5, 0.0, 1.0, 1.0),
        '░' => Some((0.0, 0.0, 1.0, 1.0, 64)),
        '▒' => Some((0.0, 0.0, 1.0, 1.0, 128)),
        '▓' => Some((0.0, 0.0, 1.0, 1.0, 192)),
        // lower eighths ▁..▇
        '\u{2581}'..='\u{2587}' => {
            let n = (ch as u32 - 0x2580) as f32;
            full(0.0, 1.0 - n / 8.0, 1.0, 1.0)
        }
        // left blocks ▉..▏ (seven eighths down to one eighth)
        '\u{2589}'..='\u{258f}' => {
            let n = (0x2590 - ch as u32) as f32;
            full(0.0, 0.0, n / 8.0, 1.0)
        }
        _ => None,
    }
}

/// kitty's cell (width, height, baseline) in device px from the font's (ascent, descent, line gap) and
/// largest ASCII advance at the device size, then `cell_height -2px`; the baseline stays put
/// (kitty recentres it only when the cell grows). macOS kitty measures with CoreText: width = the
/// advance rounded up, height = round(ascent) + round(descent) + gap, baseline = round(ascent).
/// Elsewhere FreeType: width = the hinted (rounded) advance, height = ceil(ascent − descent + gap),
/// baseline = ceil(ascent). JetBrains Mono at 14 px: 9×16 on macOS, 8×17 on Linux.
fn kitty_cell(coretext: bool, (ascent, descent, gap): (f32, f32, f32), advance: f32) -> (u16, u16, u16) {
    let (width, line, baseline) = if coretext {
        (
            advance.ceil(),
            ascent.round() + (-descent).round() + gap.round(),
            ascent.round(),
        )
    } else {
        (advance.round(), (ascent - descent + gap).ceil(), ascent.ceil())
    };
    let height = (line as i32 + CELL_HEIGHT_ADJUST).max(4) as u16;
    (
        width.max(1.0) as u16,
        height,
        baseline.clamp(0.0, f32::from(height - 1)) as u16,
    )
}

/// Procedural mask for box-drawing and block characters covering the whole cell.
fn box_glyph(ch: char, m: &CellMetrics) -> Option<Mask> {
    let (w, h) = (usize::from(m.width), usize::from(m.height));
    let mut data = vec![0u8; w * h];
    if let Some((x0, y0, x1, y1, cov)) = block_rect(ch) {
        let px = |f: f32, n: usize| (f * n as f32).round() as usize;
        for y in px(y0, h)..px(y1, h).min(h) {
            for x in px(x0, w)..px(x1, w).min(w) {
                data[y * w + x] = cov;
            }
        }
    } else {
        let ([up, down, left, right], round) = box_arms(ch)?;
        let heavy = matches!(ch, '━' | '┃');
        let t = m.box_stroke(heavy) as usize;
        let t = t.min(w).min(h).max(1);
        // stroke spans [c0, c0 + t) on each axis, from the cell's middle as kitty places it
        let cx = (w / 2).saturating_sub(t / 2);
        let cy = (h / 2).saturating_sub(t / 2);
        let mut fill = |xr: std::ops::Range<usize>, yr: std::ops::Range<usize>| {
            for y in yr {
                for x in xr.clone() {
                    data[y * w + x] = 255;
                }
            }
        };
        if round {
            // a quarter circle joining the two arms, ending a pixel short of the nearer cell edge so
            // the straight arm fills the edge pixel and the join with the next cell is solid
            let r = (w.min(h) as f32 / 2.0 - 1.0).max(1.0);
            let (scx, scy) = (cx as f32 + t as f32 / 2.0, cy as f32 + t as f32 / 2.0);
            let ox = if right { scx + r } else { scx - r };
            let oy = if down { scy + r } else { scy - r };
            if up {
                fill(cx..cx + t, 0..(oy.max(0.0) as usize).min(h));
            }
            if down {
                fill(cx..cx + t, (oy.max(0.0) as usize).min(h)..h);
            }
            if left {
                fill(0..(ox.max(0.0) as usize).min(w), cy..cy + t);
            }
            if right {
                fill((ox.max(0.0) as usize).min(w)..w, cy..cy + t);
            }
            for y in 0..h {
                for x in 0..w {
                    let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                    let in_quadrant =
                        (if right { fx <= ox } else { fx >= ox }) && (if down { fy <= oy } else { fy >= oy });
                    if !in_quadrant {
                        continue;
                    }
                    let d = ((fx - ox).powi(2) + (fy - oy).powi(2)).sqrt();
                    let cov = (t as f32 / 2.0 + 0.5 - (d - r).abs()).clamp(0.0, 1.0);
                    let v = (cov * 255.0).round() as u8;
                    let i = y * w + x;
                    data[i] = data[i].max(v);
                }
            }
        } else {
            if up {
                fill(cx..cx + t, 0..cy + t);
            }
            if down {
                fill(cx..cx + t, cy..h);
            }
            if left {
                fill(0..cx + t, cy..cy + t);
            }
            if right {
                fill(cx..w, cy..cy + t);
            }
        }
    }
    Some(Mask {
        width: w,
        height: h,
        data,
        ..Mask::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_match_kitty() {
        let f = Fonts::load().unwrap();
        // measured: kitty with testing/kitty/reference reports 9×16 cells on macOS (CSI 16 t) and
        // draws 8×17 on Linux (testing/linux/parity.sh)
        let at = |px: f32, coretext: bool| {
            let l = f.regular.horizontal_line_metrics(px).unwrap();
            let adv = f.regular.metrics('M', px).advance_width;
            kitty_cell(coretext, (l.ascent, l.descent, l.line_gap), adv)
        };
        assert_eq!(at(14.0, true), (9, 16, 14));
        assert_eq!(at(28.0, true), (17, 35, 29));
        assert_eq!(at(14.0, false), (8, 17, 15));
        assert_eq!(at(28.0, false), (17, 35, 29));
        let m1 = f.metrics(1.0);
        let m2 = f.metrics(2.0);
        let mac = cfg!(target_os = "macos");
        assert_eq!((m1.width, m1.height, m1.baseline), at(14.0, mac), "{m1:?}");
        assert_eq!((m2.width, m2.height, m2.baseline), at(28.0, mac), "{m2:?}");
        assert_eq!((m1.pad, m2.pad), (2, 4));
        // kitty's light and heavy lines (0.75 and 1.5 pt, rounded up): measured 1 px and 2 px on Linux
        assert_eq!((m1.box_stroke(false), m2.box_stroke(false)), (1, 2));
        assert_eq!((m1.box_stroke(true), m2.box_stroke(true)), (2, 3));
        assert_eq!(m2.px, 2.0 * FONT_PX);
        assert_eq!(f.metrics(f64::NAN), m1);
        // the padding comes off both sides before cells are counted
        let (w, h) = (u32::from(m1.width), u32::from(m1.height));
        assert_eq!(m1.grid((w * 10 + 4 + w - 1, h * 4 + 4)), (10, 4));
        assert_eq!(m1.grid((w * 10 + 3, h * 4 + 4)), (9, 4));
        assert_eq!(m1.origin(2, 1), (2 + 2 * i64::from(m1.width), 2 + i64::from(m1.height)));
        // kitty centres the grid: the padding plus half the px past the last whole cell
        let p = m1.placed((w * 10 + 4 + 5, h * 4 + 4 + 3));
        assert_eq!(p.inset, (2 + 2, 2 + 1));
        assert_eq!(p.origin(1, 1), (4 + i64::from(m1.width), 3 + i64::from(m1.height)));
        assert_eq!(
            m1.placed((w * 10 + 4, h * 4 + 4)).inset,
            (2, 2),
            "an exact fit is the padding alone"
        );
    }

    #[test]
    fn glyphs_space_and_fallback() {
        let f = Fonts::load().unwrap();
        let m = f.metrics(1.0);
        assert!(f.cell_glyph(' ', false, &m).is_none());
        let a = f.cell_glyph('A', false, &m).unwrap();
        assert!(a.data.iter().any(|&v| v > 128));
        assert!(a.y >= 0 && a.y + a.height as i32 <= i32::from(m.height));
        let b = f.cell_glyph('A', true, &m).unwrap();
        assert_ne!(a.data, b.data, "bold differs");
        // missing from the font: a hollow box, never a panic
        let missing = '\u{10FFFD}';
        assert!(!f.has_glyph(Face::Regular, missing));
        let boxed = f.cell_glyph(missing, false, &m).unwrap();
        assert!(boxed.data[0] == 255 && boxed.data[boxed.width * (boxed.height / 2) + boxed.width / 2] == 0);
        let n = f.cached_len();
        f.cell_glyph('A', false, &m);
        assert_eq!(f.cached_len(), n, "cached");
    }

    #[test]
    fn shaping_takes_the_fonts_contextual_glyphs() {
        let f = Fonts::load().unwrap();
        let colon = f.regular.lookup_glyph_index(':');
        // as kitty shows a time: JetBrains Mono raises the colon between digits
        let time = f.shape("0:00:06", false).unwrap();
        assert_eq!(time.len(), 7);
        assert_ne!(time[1], colon, "{time:?}");
        assert_eq!(
            f.shape("a: b", false).unwrap()[1],
            colon,
            "a colon after a letter stays"
        );
        let m = f.metrics(1.0);
        let raised = f.shaped_glyph(':', time[1], false, &m).unwrap();
        let plain = f.cell_glyph(':', false, &m).unwrap();
        assert!(raised.y < plain.y, "{} vs {}", raised.y, plain.y);
    }

    #[test]
    fn box_drawing_joins_cells() {
        let f = Fonts::load().unwrap();
        let m = f.metrics(1.0);
        let h = f.cell_glyph('─', false, &m).unwrap();
        let (w, ht) = (h.width, h.height);
        assert_eq!((w, ht), (usize::from(m.width), usize::from(m.height)));
        let row = (0..ht).find(|&y| h.data[y * w] == 255).unwrap();
        assert_eq!(h.data[row * w + w - 1], 255, "reaches both edges");
        let v = f.cell_glyph('│', false, &m).unwrap();
        let col = (0..w).find(|&x| v.data[x] == 255).unwrap();
        assert_eq!(v.data[(ht - 1) * w + col], 255);
        let corner = f.cell_glyph('╭', false, &m).unwrap();
        assert_eq!(corner.data[(ht - 1) * w + col], 255, "down arm reaches the bottom");
        assert_eq!(corner.data[row * w + w - 1], 255, "right arm reaches the edge");
        assert_eq!(corner.data[0], 0);
        // the T junctions meet `─` and `│` at the same rows and columns, at every edge they reach
        let down = f.cell_glyph('┬', false, &m).unwrap();
        assert_eq!(down.data[row * w], 255, "┬ left");
        assert_eq!(down.data[row * w + w - 1], 255, "┬ right");
        assert_eq!(down.data[(ht - 1) * w + col], 255, "┬ down");
        assert_eq!(down.data[col], 0, "┬ has no up arm");
        let up = f.cell_glyph('┴', false, &m).unwrap();
        assert_eq!(up.data[row * w], 255, "┴ left");
        assert_eq!(up.data[row * w + w - 1], 255, "┴ right");
        assert_eq!(up.data[col], 255, "┴ up");
        assert_eq!(up.data[(ht - 1) * w + col], 0, "┴ has no down arm");
        let full = f.cell_glyph('█', false, &m).unwrap();
        assert!(full.data.iter().all(|&v| v == 255));
    }
}
