//! Bundled fonts, cell metrics and a glyph cache. Grid text uses DejaVu Sans Mono (regular and
//! bold); sized text overlays use Michroma.
//! Box-drawing and block characters are drawn procedurally so they join across cells.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::rc::Rc;

use fontdue::{Font, FontSettings};

const REGULAR: &[u8] = include_bytes!("../../assets/fonts/DejaVuSansMono.ttf");
const BOLD: &[u8] = include_bytes!("../../assets/fonts/DejaVuSansMono-Bold.ttf");
const DISPLAY: &[u8] = include_bytes!("../../assets/fonts/Michroma-Regular.ttf");

/// Grid font size in logical px; times the scale factor gives device px.
pub const FONT_PX: f32 = 14.0;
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
}

impl CellMetrics {
    /// Line thickness for underlines and box drawing.
    pub fn stroke(&self) -> u32 {
        (f64::from(self.height) / 16.0).round().max(1.0) as u32
    }

    pub fn cell(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    /// Whole cells that fit `px` device px.
    pub fn grid(&self, px: (u32, u32)) -> (u16, u16) {
        let cols = px.0 / u32::from(self.width.max(1));
        let rows = px.1 / u32::from(self.height.max(1));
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
    Display,
}

/// An 8-bit coverage mask; `x`/`y` place its top-left relative to the pen (cell top-left for grid
/// glyphs, baseline origin for display glyphs).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mask {
    pub x: i32,
    pub y: i32,
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
    /// advance in device px (display glyphs)
    pub advance: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    ch: char,
    face: Face,
    px: u32,
    cell: (u16, u16),
}

pub struct Fonts {
    regular: Font,
    bold: Font,
    display: Font,
    cache: RefCell<HashMap<Key, Rc<Mask>>>,
    /// sized-text masks by what they were made from, so a static title is not laid out every frame
    sized: RefCell<HashMap<u64, Rc<Mask>>>,
}

impl std::fmt::Debug for Fonts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fonts").finish_non_exhaustive()
    }
}

fn parse(bytes: &'static [u8]) -> io::Result<Font> {
    Font::from_bytes(bytes, FontSettings::default()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

impl Fonts {
    pub fn load() -> io::Result<Self> {
        Ok(Self {
            regular: parse(REGULAR)?,
            bold: parse(BOLD)?,
            display: parse(DISPLAY)?,
            cache: RefCell::new(HashMap::new()),
            sized: RefCell::new(HashMap::new()),
        })
    }

    /// The sized-text mask under `key`, made by `make` the first time.
    pub fn sized_mask(&self, key: u64, make: impl FnOnce() -> Mask) -> Rc<Mask> {
        if let Some(m) = self.sized.borrow().get(&key) {
            return m.clone();
        }
        let mask = Rc::new(make());
        let mut cache = self.sized.borrow_mut();
        if cache.len() >= CACHE_MAX {
            cache.clear();
        }
        cache.insert(key, mask.clone());
        mask
    }

    fn font(&self, face: Face) -> &Font {
        match face {
            Face::Regular => &self.regular,
            Face::Bold => &self.bold,
            Face::Display => &self.display,
        }
    }

    /// Cell metrics of the grid font at `FONT_PX × scale`. The cell is measured once in logical px
    /// and scaled, so a window shows the same grid at every scale factor (a 2× cell is exactly two
    /// 1× cells); glyphs are rasterised at the device size.
    pub fn metrics(&self, scale: f64) -> CellMetrics {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let line = |px: f32| {
            self.regular
                .horizontal_line_metrics(px)
                .map_or((px * 0.8, -px * 0.2), |l| (l.ascent, l.descent))
        };
        let (la, ld) = line(FONT_PX);
        let logical_w = f64::from(self.regular.metrics('M', FONT_PX).advance_width.round().max(1.0));
        let logical_h = f64::from((la - ld).ceil().max(1.0));
        let width = (logical_w * scale).round().max(1.0) as u16;
        let height = (logical_h * scale).round().max(1.0) as u16;
        let px = (f64::from(FONT_PX) * scale) as f32;
        let (ascent, descent) = line(px);
        // centre the font's line box in the cell
        let pad = (f32::from(height) - (ascent - descent)) / 2.0;
        let baseline = (pad + ascent).round().clamp(0.0, f32::from(height)) as u16;
        CellMetrics {
            width,
            height,
            baseline,
            px,
            scale,
        }
    }

    pub fn has_glyph(&self, face: Face, ch: char) -> bool {
        self.font(face).lookup_glyph_index(ch) != 0
    }

    /// Mask of a grid character placed relative to the cell top-left. Space and other blank
    /// characters give `None`; characters missing from the font give a hollow box.
    pub fn cell_glyph(&self, ch: char, bold: bool, m: &CellMetrics) -> Option<Rc<Mask>> {
        if ch.is_whitespace() || ch.is_control() || ch == '\u{2800}' {
            return None;
        }
        let face = if bold && self.has_glyph(Face::Bold, ch) {
            Face::Bold
        } else {
            Face::Regular
        };
        let key = Key {
            ch,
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
            let (gm, data) = self.font(face).rasterize(ch, m.px);
            Mask {
                x: gm.xmin,
                y: i32::from(m.baseline) - gm.ymin - gm.height as i32,
                width: gm.width,
                height: gm.height,
                data,
                advance: gm.advance_width,
            }
        }))
    }

    /// Mask of a display (sized text) character relative to its baseline origin, at `px`.
    /// Falls back to the grid font, then to a hollow box.
    pub fn display_glyph(&self, ch: char, px: f32) -> Rc<Mask> {
        let face = if self.has_glyph(Face::Display, ch) || ch == ' ' {
            Face::Display
        } else {
            Face::Regular
        };
        let key = Key {
            ch,
            face,
            px: px.to_bits(),
            cell: (0, 0),
        };
        self.cached(key, || {
            let font = self.font(face);
            if ch.is_whitespace() || ch.is_control() {
                return Mask {
                    advance: font.metrics(' ', px).advance_width,
                    ..Mask::default()
                };
            }
            if !self.has_glyph(face, ch) {
                let w = (px * 0.6).round().max(2.0) as usize;
                let h = (px * 0.7).round().max(2.0) as usize;
                let mut mask = outline(w, h, (px / 14.0).round().max(1.0) as usize);
                mask.y = -(h as i32);
                mask.advance = w as f32 + px * 0.1;
                return mask;
            }
            let (gm, data) = font.rasterize(ch, px);
            Mask {
                x: gm.xmin,
                y: -gm.ymin - gm.height as i32,
                width: gm.width,
                height: gm.height,
                data,
                advance: gm.advance_width,
            }
        })
    }

    /// Ascent and descent (negative) of the display face at `px`.
    pub fn display_line(&self, px: f32) -> (f32, f32) {
        self.display
            .horizontal_line_metrics(px)
            .map_or((px * 0.8, -px * 0.2), |l| (l.ascent, l.descent))
    }

    /// Advance of `text` in the display face at `px`.
    pub fn display_width(&self, text: &str, px: f32) -> f32 {
        text.chars().map(|c| self.display_glyph(c, px).advance).sum()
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
        let t = (m.stroke() * if heavy { 2 } else { 1 }) as usize;
        let t = t.min(w).min(h).max(1);
        // stroke spans [c0, c0 + t) on each axis, centred in the cell
        let cx = (w - t) / 2;
        let cy = (h - t) / 2;
        let mut fill = |xr: std::ops::Range<usize>, yr: std::ops::Range<usize>| {
            for y in yr {
                for x in xr.clone() {
                    data[y * w + x] = 255;
                }
            }
        };
        if round {
            // a quarter circle joining the two arms, radius to the nearer cell edge
            let r = (w.min(h) as f32 / 2.0).max(1.0);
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
    fn fonts_load_and_metrics_scale() {
        let f = Fonts::load().unwrap();
        let m1 = f.metrics(1.0);
        let m2 = f.metrics(2.0);
        let line = f.regular.horizontal_line_metrics(FONT_PX).unwrap();
        let advance = f.regular.metrics('M', FONT_PX).advance_width;
        assert_eq!(m1.width, advance.round() as u16, "{m1:?}");
        assert_eq!(m1.height, (line.ascent - line.descent).ceil() as u16, "{m1:?}");
        assert!(m1.baseline > m1.height / 2 && m1.baseline < m1.height, "{m1:?}");
        // a 2x cell is exactly two 1x cells, whatever the device-size advance rounds to
        assert_eq!((m2.width, m2.height), (2 * m1.width, 2 * m1.height), "{m1:?} {m2:?}");
        let m125 = f.metrics(1.25);
        assert_eq!(m125.width, (f64::from(m1.width) * 1.25).round() as u16);
        assert_eq!(m2.px, 2.0 * FONT_PX);
        assert_eq!(f.metrics(f64::NAN), m1);
        assert_eq!(m1.grid((m1.width as u32 * 10 + 3, m1.height as u32 * 4)), (10, 4));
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
        let d = f.display_glyph(missing, 40.0);
        assert!(d.width > 0 && d.advance > 0.0);
        let n = f.cached_len();
        f.cell_glyph('A', false, &m);
        assert_eq!(f.cached_len(), n, "cached");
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
