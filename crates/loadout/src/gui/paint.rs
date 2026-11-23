//! Headless painter: one ratatui buffer plus overlays and slot images into a pixel canvas, in the
//! order kitty composes them (base → images at `IMAGE_Z` → explicit cell backgrounds → glyphs →
//! sized text and links).

use std::hash::Hash;
use std::rc::Rc;

use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::style::{Color, Modifier, Style};

use super::font::{CellMetrics, Fonts, Mask};
use crate::frontend::Overlay;
use crate::gfx::SlotImage;

/// `0x00RRGGBB` pixels, rows top to bottom (softbuffer's format).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
    /// per-pixel opacity of a translucent frame (the GPU's, read back); empty = opaque
    pub alpha: Vec<u8>,
}

pub fn pack([r, g, b]: [u8; 3]) -> u32 {
    (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

pub fn unpack(p: u32) -> [u8; 3] {
    [(p >> 16) as u8, (p >> 8) as u8, p as u8]
}

fn mix(dst: u8, src: u8, a: u32) -> u8 {
    ((u32::from(src) * a + u32::from(dst) * (255 - a) + 127) / 255) as u8
}

impl Canvas {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize],
            alpha: Vec::new(),
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.pixels.resize(width as usize * height as usize, 0);
    }

    pub fn get(&self, x: u32, y: u32) -> Option<[u8; 3]> {
        (x < self.width && y < self.height).then(|| unpack(self.pixels[(y * self.width + x) as usize]))
    }

    /// `alpha` 0–255 of `rgb` over the pixel at (x, y); outside the canvas is ignored.
    pub fn blend(&mut self, x: i64, y: i64, rgb: [u8; 3], alpha: u8) {
        if alpha == 0 || x < 0 || y < 0 || x >= i64::from(self.width) || y >= i64::from(self.height) {
            return;
        }
        let i = (y as usize) * self.width as usize + x as usize;
        if alpha == 255 {
            self.pixels[i] = pack(rgb);
            return;
        }
        let d = unpack(self.pixels[i]);
        let a = u32::from(alpha);
        self.pixels[i] = pack([mix(d[0], rgb[0], a), mix(d[1], rgb[1], a), mix(d[2], rgb[2], a)]);
    }

    pub fn fill(&mut self, x: i64, y: i64, w: u32, h: u32, rgb: [u8; 3]) {
        let x0 = x.clamp(0, i64::from(self.width)) as u32;
        let y0 = y.clamp(0, i64::from(self.height)) as u32;
        let x1 = (x + i64::from(w)).clamp(0, i64::from(self.width)) as u32;
        let y1 = (y + i64::from(h)).clamp(0, i64::from(self.height)) as u32;
        let p = pack(rgb);
        for row in y0..y1 {
            let base = (row * self.width) as usize;
            self.pixels[base + x0 as usize..base + x1 as usize].fill(p);
        }
    }

    /// A glyph mask in `rgb` over `under` with its top-left at (x, y), composited in linear light
    /// with kitty's coverage ([`text_coverage`]).
    pub fn text(&mut self, x: i64, y: i64, m: &Mask, (rgb, under): ([u8; 3], [u8; 3]), coretext: bool) {
        let src = rgb.map(linear);
        for my in 0..m.height {
            for mx in 0..m.width {
                let (px, py) = (x + mx as i64, y + my as i64);
                let a = m.data[my * m.width + mx];
                if a == 0 || px < 0 || py < 0 || px >= i64::from(self.width) || py >= i64::from(self.height) {
                    continue;
                }
                let a = text_coverage(a, rgb, under, coretext);
                let i = (py as usize) * self.width as usize + px as usize;
                let d = unpack(self.pixels[i]);
                let c: [u8; 3] = std::array::from_fn(|k| encode(linear(d[k]) * (1.0 - a) + src[k] * a));
                self.pixels[i] = pack(c);
            }
        }
    }

    /// The canvas as an 8-bit PNG file: RGB, or straight RGBA when it is translucent.
    pub fn to_png(&self) -> std::io::Result<Vec<u8>> {
        let (rgb, color) = if self.alpha.is_empty() {
            (
                self.pixels.iter().flat_map(|&p| unpack(p)).collect(),
                png::ColorType::Rgb,
            )
        } else {
            (self.to_rgba(), png::ColorType::Rgba)
        };
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, self.width, self.height);
            enc.set_color(color);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().map_err(std::io::Error::other)?;
            w.write_image_data(&rgb).map_err(std::io::Error::other)?;
            w.finish().map_err(std::io::Error::other)?;
        }
        Ok(out)
    }

    /// Straight RGBA bytes.
    pub fn to_rgba(&self) -> Vec<u8> {
        self.pixels
            .iter()
            .enumerate()
            .flat_map(|(i, &p)| {
                let [r, g, b] = unpack(p);
                [r, g, b, self.alpha.get(i).copied().unwrap_or(255)]
            })
            .collect()
    }
}

/// The reference kitty `foreground` (testing/kitty/reference/retro.conf).
pub const DEFAULT_FG: [u8; 3] = [0xe8, 0x9b, 0x64];

/// The terminal defaults the window shows, as kitty's are under the TUI: its default foreground,
/// the default background the TUI sets to the theme's base (OSC 11), and the window opacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    /// opacity of the default background and the listed colours, 0–255
    pub opacity: u8,
    /// glyphs composite as macOS kitty's do ([`text_coverage`]), else as kitty's elsewhere
    pub coretext: bool,
}

impl Look {
    /// Opaque, on the base background `bg`.
    pub fn on(bg: [u8; 3]) -> Self {
        Look {
            fg: DEFAULT_FG,
            bg,
            opacity: 255,
            coretext: cfg!(target_os = "macos"),
        }
    }
}

/// retro.conf's `transparent_background_colors`: cell backgrounds kitty draws at the window opacity
/// too, as it does the default background.
const TRANSPARENT_BGS: [[u8; 3]; 7] = [
    [0x2b, 0x21, 0x1c],
    [0x46, 0x72, 0xb0],
    [0xd4, 0xa2, 0x4a],
    [0x4f, 0x9f, 0x9a],
    [0xc9, 0xc0, 0xb8],
    [0xcc, 0x5a, 0x4e],
    [0xe8, 0x9b, 0x64],
];

/// Opacity (0–255) of a cell background `rgb`, as kitty decides it.
pub fn bg_alpha(rgb: [u8; 3], look: Look) -> u8 {
    if rgb == look.bg || TRANSPARENT_BGS.contains(&rgb) {
        look.opacity
    } else {
        255
    }
}

/// A window opacity in percent as an 8-bit alpha.
pub fn alpha_of(percent: u32) -> u8 {
    ((percent.min(100) * 255 + 50) / 100) as u8
}

/// sRGB byte → linear light.
pub fn linear(v: u8) -> f32 {
    static TABLE: std::sync::LazyLock<[f32; 256]> = std::sync::LazyLock::new(|| {
        std::array::from_fn(|i| {
            let c = i as f32 / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        })
    });
    TABLE[usize::from(v)]
}

/// Linear light → sRGB byte.
pub fn encode(l: f32) -> u8 {
    let l = l.clamp(0.0, 1.0);
    let c = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (c * 255.0).round() as u8
}

fn luminance(c: [u8; 3]) -> f32 {
    0.2126 * linear(c[0]) + 0.7152 * linear(c[1]) + 0.0722 * linear(c[2])
}

/// A glyph's coverage `a` (0–255) of `fg` over `under` as kitty composites it (0–1), with its
/// `text_composition_strategy` platform defaults: gamma 1.7 and contrast 30 % on macOS (`coretext`),
/// 1.0 and 0 elsewhere. The gamma weighs in with the luminance difference, so dark text on light
/// grounds thickens and light text on dark is all but untouched; the contrast multiplies.
pub fn text_coverage(a: u8, fg: [u8; 3], under: [u8; 3], coretext: bool) -> f32 {
    let a = f32::from(a) / 255.0;
    if !coretext {
        return a;
    }
    let weight = (1.0 - luminance(fg) + luminance(under)) * 0.5;
    let gamma = a + (a.powf(1.7) - a) * weight;
    (gamma * 1.3).clamp(0.0, 1.0)
}

/// `color0`..`color15` of retro.conf.
const ANSI: [[u8; 3]; 16] = [
    [0x2b, 0x21, 0x1c],
    [0xcc, 0x5a, 0x4e],
    [0x82, 0xa8, 0x5e],
    [0xd4, 0xa2, 0x4a],
    [0x46, 0x72, 0xb0],
    [0xa8, 0x67, 0x9f],
    [0x4f, 0x9f, 0x9a],
    [0xc9, 0xc0, 0xb8],
    [0x7d, 0x70, 0x68],
    [0xef, 0x7f, 0x72],
    [0xa8, 0xcf, 0x83],
    [0xf2, 0xc9, 0x6e],
    [0x82, 0xaa, 0xe6],
    [0xcf, 0x92, 0xc6],
    [0x7f, 0xcd, 0xc6],
    [0xec, 0xe6, 0xe0],
];

/// Palette entry `i`: retro.conf for 0..15, xterm's colour cube and grey ramp above.
fn indexed(i: u8) -> [u8; 3] {
    match i {
        0..=15 => ANSI[usize::from(i)],
        16..=231 => {
            let i = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            [level(i / 36), level((i / 6) % 6), level(i % 6)]
        }
        _ => {
            let v = 8 + (i - 232) * 10;
            [v, v, v]
        }
    }
}

/// RGB of a ratatui colour as kitty with the reference config shows it: `Reset` is `default` (the
/// default foreground or background); named and indexed colours come from the palette.
pub fn rgb(c: Color, default: [u8; 3]) -> [u8; 3] {
    match c {
        Color::Reset => default,
        Color::Rgb(r, g, b) => [r, g, b],
        Color::Indexed(i) => indexed(i),
        Color::Black => ANSI[0],
        Color::Red => ANSI[1],
        Color::Green => ANSI[2],
        Color::Yellow => ANSI[3],
        Color::Blue => ANSI[4],
        Color::Magenta => ANSI[5],
        Color::Cyan => ANSI[6],
        Color::Gray => ANSI[7],
        Color::DarkGray => ANSI[8],
        Color::LightRed => ANSI[9],
        Color::LightGreen => ANSI[10],
        Color::LightYellow => ANSI[11],
        Color::LightBlue => ANSI[12],
        Color::LightMagenta => ANSI[13],
        Color::LightCyan => ANSI[14],
        Color::White => ANSI[15],
    }
}

/// Cell colours after modifiers: (fg, bg, bg is explicit).
fn cell_colors(fg: Color, bg: Color, modifier: Modifier, look: Look) -> ([u8; 3], [u8; 3], bool) {
    let mut f = rgb(fg, look.fg);
    let mut b = rgb(bg, look.bg);
    let mut explicit = bg != Color::Reset;
    if modifier.contains(Modifier::REVERSED) {
        std::mem::swap(&mut f, &mut b);
        explicit = true;
    }
    if modifier.contains(Modifier::DIM) {
        f = [mix(b[0], f[0], 128), mix(b[1], f[1], 128), mix(b[2], f[2], 128)];
    }
    (f, b, explicit)
}

/// Draws slot images at the slot's pixel origin, each column sampled from its source x, alpha over
/// what is there.
fn blit_images(canvas: &mut Canvas, images: &[SlotImage<'_>], m: &CellMetrics) {
    let stride = canvas.width as usize;
    let rows_left = |y0: i64| (i64::from(canvas.height) - y0).max(0) as u32;
    for si in images {
        let origin = m.origin(si.area.x, si.area.y);
        let rows = (u32::from(si.area.height) * u32::from(m.height)).min(rows_left(origin.1));
        let cols = u32::from(si.area.width) * u32::from(m.width);
        si.draw_over(&mut canvas.pixels, stride, origin, (cols, rows));
    }
}

/// Underline row from the cell top.
pub fn underline_y(m: &CellMetrics) -> u32 {
    (u32::from(m.baseline) + m.stroke()).min(u32::from(m.height).saturating_sub(m.stroke()))
}

/// One drawing step after the images, in paint order: what both renderers execute.
#[derive(Clone, Debug)]
pub enum Op {
    /// a rectangle that replaces what is there, `alpha` its opacity in a translucent window
    Fill {
        x: i64,
        y: i64,
        w: u32,
        h: u32,
        rgb: [u8; 3],
        alpha: u8,
    },
    /// a coverage mask in `rgb` over the background `under`, its top left at (x, y); composited in
    /// linear light, as kitty composites glyphs
    Mask {
        x: i64,
        y: i64,
        mask: Rc<Mask>,
        rgb: [u8; 3],
        under: [u8; 3],
        key: MaskKey,
    },
}

/// Identity of a mask's contents, for a renderer that caches them (the GPU glyph atlas).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MaskKey {
    /// a font-cache glyph: the allocation's address, valid while a clone of the `Rc` is held
    Shared(usize),
}

fn glyph_op(x: i64, y: i64, g: Rc<Mask>, rgb: [u8; 3], under: [u8; 3]) -> Op {
    let key = MaskKey::Shared(Rc::as_ptr(&g) as usize);
    Op::Mask {
        x: x + i64::from(g.x),
        y: y + i64::from(g.y),
        mask: g,
        rgb,
        under,
        key,
    }
}

fn underline(ops: &mut Vec<Op>, x: i64, y: i64, w: u32, m: &CellMetrics, rgb: [u8; 3]) {
    ops.push(Op::Fill {
        x,
        y: y + i64::from(underline_y(m)),
        w,
        h: m.stroke(),
        rgb,
        alpha: 255,
    });
}

/// What text drawing needs besides the canvas.
#[derive(Clone, Copy)]
struct Pen<'a> {
    fonts: &'a Fonts,
    m: &'a CellMetrics,
    look: Look,
}

/// Grid text of `style` at cell (col, row), one char per cell; for link overlays, which kitty draws as
/// plain text (no underline).
fn grid_text(ops: &mut Vec<Op>, (col, row): (u16, u16), text: &str, style: &Style, pen: Pen<'_>) {
    let Pen { fonts, m, look } = pen;
    let modifier = style.add_modifier;
    let (fg, bg, explicit) = cell_colors(
        style.fg.unwrap_or(Color::Reset),
        style.bg.unwrap_or(Color::Reset),
        modifier,
        look,
    );
    for (i, c) in text.chars().enumerate() {
        let (x, y) = m.origin(col + i as u16, row);
        if explicit {
            ops.push(Op::Fill {
                x,
                y,
                w: u32::from(m.width),
                h: u32::from(m.height),
                rgb: bg,
                alpha: bg_alpha(bg, look),
            });
        }
        if let Some(g) = fonts.cell_glyph(c, modifier.contains(Modifier::BOLD), m) {
            ops.push(glyph_op(x, y, g, fg, bg));
        }
    }
}

/// Sized text: `text` fills `scale` rows and `scale` columns per char from (col, row), as kitty draws
/// OSC 66 `s=`: the grid face at `scale` × its size, in that size's own cell, shrunk to fit when
/// that cell is taller than `scale` grid rows.
fn sized_text(ops: &mut Vec<Op>, (col, row, scale): (u16, u16, u8), text: &str, style: &Style, pen: Pen<'_>) {
    let Pen { fonts, m, look } = pen;
    let s = u16::from(scale.max(1));
    let px = m.px * f32::from(s);
    let (_, cell_h, baseline) = fonts.cell_at(px);
    let fit = (f32::from(s * m.height) / f32::from(cell_h)).min(1.0);
    let big = CellMetrics {
        width: m.width * s,
        height: m.height * s,
        baseline: (f32::from(baseline) * fit).round() as u16,
        px: px * fit,
        ..*m
    };
    let n = text.chars().count() as u32;
    let (x0, y0) = m.origin(col, row);
    let fg = rgb(style.fg.unwrap_or(Color::Reset), look.fg);
    let under = style.bg.map_or(look.bg, |bg| rgb(bg, look.bg));
    if let Some(bg) = style.bg {
        let bg = rgb(bg, look.bg);
        ops.push(Op::Fill {
            x: x0,
            y: y0,
            w: n * u32::from(big.width),
            h: u32::from(big.height),
            rgb: bg,
            alpha: bg_alpha(bg, look),
        });
    }
    // the regular face even under SGR bold: kitty 0.49 draws OSC 66 text so (measured on macOS)
    for (i, c) in text.chars().enumerate() {
        if let Some(g) = fonts.cell_glyph(c, false, &big) {
            ops.push(glyph_op(x0 + i as i64 * i64::from(big.width), y0, g, fg, under));
        }
    }
}

/// The shaped glyph of each cell of row `y` (0: the char's own), shaping runs of cells in one face as
/// kitty does; skipped and hidden cells end a run.
fn row_glyphs(buf: &Buffer, y: u16, fonts: &Fonts) -> Vec<u16> {
    let area = buf.area;
    let mut out = vec![0; usize::from(area.width)];
    let mut run = String::new();
    let mut start = 0;
    let mut bold = false;
    let flush = |run: &mut String, start: usize, bold: bool, out: &mut Vec<u16>| {
        if let Some(g) = fonts.shape(run, bold) {
            out[start..start + g.len()].copy_from_slice(&g);
        }
        run.clear();
    };
    for x in area.left()..area.right() {
        let c = &buf[(x, y)];
        let i = usize::from(x - area.left());
        if c.diff_option == CellDiffOption::Skip || c.modifier.contains(Modifier::HIDDEN) {
            flush(&mut run, start, bold, &mut out);
            start = i + 1;
            continue;
        }
        let b = c.modifier.contains(Modifier::BOLD);
        if b != bold {
            flush(&mut run, start, bold, &mut out);
            start = i;
            bold = b;
        }
        run.push(c.symbol().chars().next().unwrap_or(' '));
    }
    flush(&mut run, start, bold, &mut out);
    out
}

/// The drawing steps of one frame after the base fill and the images, in order: explicit cell
/// backgrounds, then glyphs with their underline and strike, then sized text and links.
pub fn frame_ops(buf: &Buffer, overlays: &[Overlay], fonts: &Fonts, m: &CellMetrics, look: Look) -> Vec<Op> {
    let mut ops = Vec::new();
    let area = buf.area;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let c = &buf[(x, y)];
            let (_, bg, explicit) = cell_colors(c.fg, c.bg, c.modifier, look);
            if explicit {
                let (px, py) = m.origin(x, y);
                ops.push(Op::Fill {
                    x: px,
                    y: py,
                    w: u32::from(m.width),
                    h: u32::from(m.height),
                    rgb: bg,
                    alpha: bg_alpha(bg, look),
                });
            }
        }
    }
    for y in area.top()..area.bottom() {
        let glyphs = row_glyphs(buf, y, fonts);
        for x in area.left()..area.right() {
            let c = &buf[(x, y)];
            // skipped cells are the overlays' to draw
            if c.diff_option == CellDiffOption::Skip || c.modifier.contains(Modifier::HIDDEN) {
                continue;
            }
            let (fg, bg, _) = cell_colors(c.fg, c.bg, c.modifier, look);
            let (px, py) = m.origin(x, y);
            let mut chars = c.symbol().chars();
            let glyph = glyphs[usize::from(x - area.left())];
            if let Some(first) = chars.next()
                && let Some(g) = fonts.shaped_glyph(first, glyph, c.modifier.contains(Modifier::BOLD), m)
            {
                ops.push(glyph_op(px, py, g, fg, bg));
            }
            if c.modifier.contains(Modifier::UNDERLINED) {
                underline(&mut ops, px, py, u32::from(m.width), m, fg);
            }
            if c.modifier.contains(Modifier::CROSSED_OUT) {
                ops.push(Op::Fill {
                    x: px,
                    y: py + i64::from(m.height / 2),
                    w: u32::from(m.width),
                    h: m.stroke(),
                    rgb: fg,
                    alpha: 255,
                });
            }
        }
    }
    let pen = Pen { fonts, m, look };
    for o in overlays {
        match o {
            Overlay::Text {
                col,
                row,
                scale,
                text,
                style,
            } => sized_text(&mut ops, (*col, *row, *scale), text, style, pen),
            Overlay::Link {
                col, row, text, style, ..
            } => grid_text(&mut ops, (*col, *row), text, style, pen),
        }
    }
    ops
}

/// Pixel rectangles the slot images cover: (image, origin, size in device px), clipped as
/// [`SlotImage::draw_over`] clips them.
pub fn image_rects<'a>(images: &'a [SlotImage<'a>], m: &CellMetrics, canvas: (u32, u32)) -> Vec<(i64, i64, u32, u32)> {
    images
        .iter()
        .map(|si| {
            let origin = m.origin(si.area.x, si.area.y);
            let rows_left = (i64::from(canvas.1) - origin.1).max(0) as u32;
            let rows = (u32::from(si.area.height) * u32::from(m.height))
                .min(rows_left)
                .min(si.height());
            let cols = (u32::from(si.area.width) * u32::from(m.width)).min(si.map.width());
            (origin.0, origin.1, cols, rows)
        })
        .collect()
}

/// Paints one frame. `canvas` keeps its size; the padding and pixels outside the grid get the
/// default background, as kitty's window padding does.
pub fn paint(
    canvas: &mut Canvas,
    buf: &Buffer,
    overlays: &[Overlay],
    images: &[SlotImage<'_>],
    fonts: &Fonts,
    m: &CellMetrics,
    look: Look,
) {
    canvas.pixels.fill(pack(look.bg));
    blit_images(canvas, images, m);
    for op in frame_ops(buf, overlays, fonts, m, look) {
        match op {
            // the CPU painter is opaque: softbuffer has no translucent windows everywhere
            Op::Fill { x, y, w, h, rgb, .. } => canvas.fill(x, y, w, h, rgb),
            Op::Mask {
                x, y, mask, rgb, under, ..
            } => canvas.text(x, y, &mask, (rgb, under), look.coretext),
        }
    }
}

#[cfg(test)]
mod tests {
    use loadout_render::RgbaImage;
    use ratatui::layout::Rect;

    use super::*;

    /// the base background the tests paint on
    const BG: [u8; 3] = [0x12, 0x07, 0x01];
    use crate::gfx::OwnedSlotImage;

    fn setup(cols: u16, rows: u16) -> (Fonts, CellMetrics, Canvas, Buffer) {
        let fonts = Fonts::load().unwrap();
        let m = fonts.metrics(1.0);
        let canvas = Canvas::new(
            u32::from(cols * m.width) + 2 * m.pad,
            u32::from(rows * m.height) + 2 * m.pad,
        );
        (fonts, m, canvas, Buffer::empty(Rect::new(0, 0, cols, rows)))
    }

    fn cell_px(canvas: &Canvas, m: &CellMetrics, col: u16, row: u16) -> Vec<[u8; 3]> {
        let (x0, y0) = m.origin(col, row);
        let mut v = Vec::new();
        for y in 0..u32::from(m.height) {
            for x in 0..u32::from(m.width) {
                v.push(canvas.get(x0 as u32 + x, y0 as u32 + y).unwrap());
            }
        }
        v
    }

    #[test]
    fn png_round_trip() {
        let mut c = Canvas::new(5, 3);
        c.fill(0, 0, 5, 3, [1, 2, 3]);
        c.blend(4, 2, [200, 100, 50], 255);
        let bytes = c.to_png().unwrap();
        let dec = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height, info.color_type), (5, 3, png::ColorType::Rgb));
        let px = |x: usize, y: usize| &buf[(y * 5 + x) * 3..(y * 5 + x) * 3 + 3];
        assert_eq!(px(4, 2), [200, 100, 50]);
        assert_eq!(px(0, 0), [1, 2, 3]);
    }

    #[test]
    fn colors_map_like_the_reference_kitty() {
        assert_eq!(rgb(Color::Reset, DEFAULT_FG), [0xe8, 0x9b, 0x64]);
        assert_eq!(rgb(Color::Reset, BG), [0x12, 0x07, 0x01]);
        assert_eq!(rgb(Color::Rgb(9, 8, 7), DEFAULT_FG), [9, 8, 7]);
        // retro.conf color0, color1, color9, color15
        assert_eq!(rgb(Color::Indexed(0), DEFAULT_FG), [0x2b, 0x21, 0x1c]);
        assert_eq!(rgb(Color::Black, BG), [0x2b, 0x21, 0x1c]);
        assert_eq!(rgb(Color::Red, DEFAULT_FG), [0xcc, 0x5a, 0x4e]);
        assert_eq!(rgb(Color::Indexed(9), DEFAULT_FG), rgb(Color::LightRed, DEFAULT_FG));
        assert_eq!(rgb(Color::Indexed(9), DEFAULT_FG), [0xef, 0x7f, 0x72]);
        assert_eq!(rgb(Color::White, DEFAULT_FG), [0xec, 0xe6, 0xe0]);
        // xterm's cube and grey ramp
        assert_eq!(rgb(Color::Indexed(16), DEFAULT_FG), [0, 0, 0]);
        assert_eq!(rgb(Color::Indexed(17), DEFAULT_FG), [0, 0, 95]);
        assert_eq!(rgb(Color::Indexed(231), DEFAULT_FG), [255, 255, 255]);
        assert_eq!(rgb(Color::Indexed(232), DEFAULT_FG), [8, 8, 8]);
        assert_eq!(rgb(Color::Indexed(255), DEFAULT_FG), [238, 238, 238]);
        let (f, b, explicit) = cell_colors(Color::Reset, Color::Reset, Modifier::REVERSED, Look::on(BG));
        assert_eq!((f, b, explicit), (BG, DEFAULT_FG, true));
        // kitty's translucent backgrounds: the default one and retro.conf's list, at the opacity
        let look = Look {
            opacity: 217,
            ..Look::on(BG)
        };
        assert_eq!(bg_alpha(BG, look), 217);
        assert_eq!(bg_alpha([0x2b, 0x21, 0x1c], look), 217);
        assert_eq!(bg_alpha(DEFAULT_FG, look), 217, "reverse video's background");
        assert_eq!(bg_alpha([0x7a, 0x2c, 0x10], look), 255);
        assert_eq!((alpha_of(85), alpha_of(100), alpha_of(30)), (217, 255, 77));
    }

    #[test]
    fn cell_bg_and_fg_land_in_their_cell() {
        let (fonts, m, mut canvas, mut buf) = setup(4, 2);
        buf[(1, 0)].set_symbol("█").set_fg(Color::Rgb(250, 0, 0));
        buf[(2, 1)].set_symbol(" ").set_bg(Color::Rgb(0, 0, 250));
        buf[(3, 1)].set_symbol("A").set_fg(Color::Rgb(0, 250, 0));
        paint(&mut canvas, &buf, &[], &[], &fonts, &m, Look::on(BG));
        assert!(cell_px(&canvas, &m, 1, 0).iter().all(|&p| p == [250, 0, 0]));
        assert!(cell_px(&canvas, &m, 2, 1).iter().all(|&p| p == [0, 0, 250]));
        assert!(cell_px(&canvas, &m, 0, 0).iter().all(|&p| p == BG));
        let a = cell_px(&canvas, &m, 3, 1);
        assert!(a.contains(&[0, 250, 0]) && a.contains(&BG));
        // nothing bleeds into the neighbours or the padding
        assert!(cell_px(&canvas, &m, 0, 1).iter().all(|&p| p == BG));
        assert_eq!(m.pad, 2);
        assert_eq!(canvas.get(m.pad + u32::from(m.width), 0), Some(BG), "padding");
        assert_eq!(canvas.get(m.pad + u32::from(m.width), m.pad), Some([250, 0, 0]));
    }

    #[test]
    fn modifiers() {
        let (fonts, m, mut canvas, mut buf) = setup(3, 1);
        buf[(0, 0)]
            .set_symbol(" ")
            .set_fg(Color::Rgb(200, 200, 200))
            .set_style(Style::new().add_modifier(Modifier::REVERSED));
        buf[(1, 0)]
            .set_symbol("_")
            .set_fg(Color::Rgb(0, 200, 0))
            .set_style(Style::new().add_modifier(Modifier::UNDERLINED | Modifier::HIDDEN));
        buf[(2, 0)]
            .set_symbol("█")
            .set_fg(Color::Rgb(200, 0, 0))
            .set_bg(Color::Rgb(0, 0, 0))
            .set_style(Style::new().add_modifier(Modifier::DIM));
        paint(&mut canvas, &buf, &[], &[], &fonts, &m, Look::on(BG));
        assert!(
            cell_px(&canvas, &m, 0, 0).iter().all(|&p| p == [200, 200, 200]),
            "reversed fills fg"
        );
        assert!(cell_px(&canvas, &m, 1, 0).iter().all(|&p| p == BG), "hidden");
        assert!(
            cell_px(&canvas, &m, 2, 0).iter().all(|&p| p == [100, 0, 0]),
            "dim halves"
        );
        let mut buf = Buffer::empty(Rect::new(0, 0, 3, 1));
        buf[(0, 0)]
            .set_symbol(" ")
            .set_fg(Color::Rgb(0, 200, 0))
            .set_style(Style::new().add_modifier(Modifier::UNDERLINED));
        paint(&mut canvas, &buf, &[], &[], &fonts, &m, Look::on(BG));
        assert!(cell_px(&canvas, &m, 0, 0).contains(&[0, 200, 0]), "underline");
    }

    fn red_image(w: u32, h: u32) -> RgbaImage {
        RgbaImage {
            width: w,
            height: h,
            data: [255, 0, 0, 255].repeat((w * h) as usize),
        }
    }

    #[test]
    fn image_shows_under_default_bg_and_hides_under_explicit_bg() {
        let (fonts, m, mut canvas, mut buf) = setup(4, 2);
        let area = Rect::new(0, 0, 4, 2);
        let img = red_image(u32::from(4 * m.width), u32::from(2 * m.height));
        let src: Vec<f32> = (0..img.width).map(|x| x as f32).collect();
        let owned = OwnedSlotImage::new(area, &img, &src);
        let images = [owned.as_slot()];
        buf[(3, 1)].set_bg(Color::Rgb(0, 0, 90));
        paint(&mut canvas, &buf, &[], &images, &fonts, &m, Look::on(BG));
        assert!(cell_px(&canvas, &m, 0, 0).iter().all(|&p| p == [255, 0, 0]));
        assert!(
            cell_px(&canvas, &m, 3, 1).iter().all(|&p| p == [0, 0, 90]),
            "popup hides the graph"
        );
    }

    #[test]
    fn image_source_runs_follow_the_scroll_offset() {
        let (fonts, m, mut canvas, buf) = setup(2, 1);
        let w = u32::from(2 * m.width);
        let mut img = red_image(w + 4, u32::from(m.height));
        // a green column at source x 4 lands at canvas x 0 when the run starts there
        for y in 0..img.height {
            let i = ((y * img.width + 4) * 4) as usize;
            img.data[i..i + 4].copy_from_slice(&[0, 255, 0, 255]);
        }
        // whole and fractional source positions: column 0 reads x 4, column 1 halfway 4..5
        let src: Vec<f32> = std::iter::once(4.0).chain((1..w).map(|x| x as f32 + 3.5)).collect();
        let owned = OwnedSlotImage::new(Rect::new(0, 0, 2, 1), &img, &src);
        let images = [owned.as_slot()];
        paint(&mut canvas, &buf, &[], &images, &fonts, &m, Look::on(BG));
        let p = m.pad;
        assert_eq!(canvas.get(p, p + 3), Some([0, 255, 0]));
        assert_eq!(
            canvas.get(p + 1, p + 3),
            Some([188, 188, 0]),
            "halfway between the two neighbours in linear light"
        );
        assert_eq!(canvas.get(p + 2, p + 3), Some([255, 0, 0]));
    }

    #[test]
    fn sized_overlay_draws_at_scale() {
        let (fonts, m, mut canvas, mut buf) = setup(16, 6);
        let style = Style::new().fg(Color::Rgb(255, 255, 255));
        for x in 1..9 {
            for y in 1..5 {
                buf[(x, y)].set_symbol(" ").set_diff_option(CellDiffOption::Skip);
            }
        }
        let o = [Overlay::Text {
            col: 1,
            row: 1,
            scale: 4,
            text: "88".into(),
            style,
        }];
        paint(&mut canvas, &buf, &o, &[], &fonts, &m, Look::on(BG));
        let lit: Vec<(u32, u32)> = (0..canvas.height)
            .flat_map(|y| (0..canvas.width).map(move |x| (x, y)))
            .filter(|&(x, y)| canvas.get(x, y) != Some(BG))
            .collect();
        let (ys, xs): (Vec<u32>, Vec<u32>) = lit.iter().map(|&(x, y)| (y, x)).unzip();
        let (top, bottom) = (*ys.iter().min().unwrap(), *ys.iter().max().unwrap());
        let (left, right) = (*xs.iter().min().unwrap(), *xs.iter().max().unwrap());
        let (cw, ch) = (u32::from(m.width), u32::from(m.height));
        let (top, bottom, left, right) = (top - m.pad, bottom - m.pad, left - m.pad, right - m.pad);
        // as kitty's OSC 66 s=4: the grid face at 4× its size in that size's cell, shrunk to fit 4 rows
        let (_, cell_h, baseline) = fonts.cell_at(4.0 * m.px);
        let fit = (f32::from(4 * m.height) / f32::from(cell_h)).min(1.0);
        assert!(
            fit < 1.0,
            "JetBrains Mono's 4× cell is taller than 4 rows (the −2 px is not scaled)"
        );
        let big = CellMetrics {
            width: 4 * m.width,
            height: 4 * m.height,
            baseline: (f32::from(baseline) * fit).round() as u16,
            px: 4.0 * m.px * fit,
            ..m
        };
        let g = fonts.cell_glyph('8', false, &big).unwrap();
        let rows: Vec<usize> = (0..g.height)
            .filter(|&y| g.data[y * g.width..(y + 1) * g.width].iter().any(|&v| v > 0))
            .collect();
        let glyph_top = i64::from(ch) + i64::from(g.y);
        assert_eq!(
            (i64::from(top), i64::from(bottom)),
            (
                glyph_top + *rows.first().unwrap() as i64,
                glyph_top + *rows.last().unwrap() as i64
            )
        );
        assert!(top >= ch && bottom < 5 * ch, "inside its rows: {top}..{bottom}");
        assert!(left >= cw && right < 9 * cw, "inside its columns: {left}..{right}");
    }

    #[test]
    fn link_overlay_is_plain_text() {
        let (fonts, m, mut canvas, mut buf) = setup(6, 1);
        for x in 0..4 {
            buf[(x, 0)].set_symbol("x").set_diff_option(CellDiffOption::Skip);
        }
        paint(&mut canvas, &buf, &[], &[], &fonts, &m, Look::on(BG));
        assert!(
            cell_px(&canvas, &m, 0, 0).iter().all(|&p| p == BG),
            "skipped cells are left"
        );
        let o = [Overlay::Link {
            col: 0,
            row: 0,
            text: "/bin".into(),
            url: "file:///bin".into(),
            style: Style::new().fg(Color::Rgb(0, 200, 0)),
        }];
        paint(&mut canvas, &buf, &o, &[], &fonts, &m, Look::on(BG));
        let y = m.pad + underline_y(&m);
        let line = (0..u32::from(4 * m.width)).filter(|&x| canvas.get(m.pad + x, y) == Some([0, 200, 0]));
        assert!(line.count() < usize::from(m.width), "no underline");
        assert!(cell_px(&canvas, &m, 1, 0).contains(&[0, 200, 0]), "the text");
    }
}
