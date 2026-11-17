//! Headless painter: one ratatui buffer plus overlays and slot images into a pixel canvas, in the
//! order kitty composes them (base → images at `IMAGE_Z` → explicit cell backgrounds → glyphs →
//! sized text and links).

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::style::{Color, Modifier, Style};

use super::font::{CellMetrics, Fonts, Mask};
use crate::frontend::Overlay;
use crate::gfx::SlotImage;
use crate::theme::Theme;

/// `0x00RRGGBB` pixels, rows top to bottom (softbuffer's format).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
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

    /// A coverage mask in `rgb` with its top-left at (x, y).
    pub fn mask(&mut self, x: i64, y: i64, m: &Mask, rgb: [u8; 3]) {
        for my in 0..m.height {
            for mx in 0..m.width {
                let a = m.data[my * m.width + mx];
                self.blend(x + mx as i64, y + my as i64, rgb, a);
            }
        }
    }

    /// The canvas as an 8-bit RGB PNG file.
    pub fn to_png(&self) -> std::io::Result<Vec<u8>> {
        let rgb: Vec<u8> = self.pixels.iter().flat_map(|&p| unpack(p)).collect();
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, self.width, self.height);
            enc.set_color(png::ColorType::Rgb);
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
            .flat_map(|&p| {
                let [r, g, b] = unpack(p);
                [r, g, b, 255]
            })
            .collect()
    }
}

/// xterm's 16 ANSI colours.
const ANSI: [[u8; 3]; 16] = [
    [0, 0, 0],
    [205, 0, 0],
    [0, 205, 0],
    [205, 205, 0],
    [0, 0, 238],
    [205, 0, 205],
    [0, 205, 205],
    [229, 229, 229],
    [127, 127, 127],
    [255, 0, 0],
    [0, 255, 0],
    [255, 255, 0],
    [92, 92, 255],
    [255, 0, 255],
    [0, 255, 255],
    [255, 255, 255],
];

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

/// Default text colour: the panel foreground, as the theme draws it.
pub fn default_fg(theme: &Theme) -> [u8; 3] {
    let [r, g, b, _] = theme.palette.title_light.with_alpha(1.0).to_rgba8();
    [r, g, b]
}

/// RGB of a ratatui colour; `Reset` is `default`.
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
fn cell_colors(fg: Color, bg: Color, modifier: Modifier, theme: &Theme) -> ([u8; 3], [u8; 3], bool) {
    let base = theme.bg_rgb();
    let mut f = rgb(fg, default_fg(theme));
    let mut b = rgb(bg, base);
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
    let (cw, ch) = (i64::from(m.width), i64::from(m.height));
    let stride = canvas.width as usize;
    let rows_left = |y0: i64| (i64::from(canvas.height) - y0).max(0) as u32;
    for si in images {
        let origin = (i64::from(si.area.x) * cw, i64::from(si.area.y) * ch);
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
    /// an opaque rectangle (replaces what is there)
    Fill {
        x: i64,
        y: i64,
        w: u32,
        h: u32,
        rgb: [u8; 3],
    },
    /// a coverage mask in `rgb`, its top left at (x, y)
    Mask {
        x: i64,
        y: i64,
        mask: Rc<Mask>,
        rgb: [u8; 3],
        key: MaskKey,
    },
}

/// Identity of a mask's contents, for a renderer that caches them (the GPU glyph atlas).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MaskKey {
    /// a font-cache glyph: the allocation's address, valid while a clone of the `Rc` is held
    Shared(usize),
    /// sized text: a hash of what it was made from
    Sized(u64),
}

fn glyph_op(x: i64, y: i64, g: Rc<Mask>, rgb: [u8; 3]) -> Op {
    let key = MaskKey::Shared(Rc::as_ptr(&g) as usize);
    Op::Mask {
        x: x + i64::from(g.x),
        y: y + i64::from(g.y),
        mask: g,
        rgb,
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
    });
}

/// What text drawing needs besides the canvas.
#[derive(Clone, Copy)]
struct Pen<'a> {
    fonts: &'a Fonts,
    m: &'a CellMetrics,
    theme: &'a Theme,
}

/// Grid text of `style` at cell (col, row), one char per cell; for link overlays.
fn grid_text(ops: &mut Vec<Op>, (col, row): (u16, u16), text: &str, style: &Style, pen: Pen<'_>) {
    let Pen { fonts, m, theme } = pen;
    let (cw, ch) = (i64::from(m.width), i64::from(m.height));
    let modifier = style.add_modifier;
    let (fg, bg, explicit) = cell_colors(
        style.fg.unwrap_or(Color::Reset),
        style.bg.unwrap_or(Color::Reset),
        modifier,
        theme,
    );
    for (i, c) in text.chars().enumerate() {
        let x = (i64::from(col) + i as i64) * cw;
        let y = i64::from(row) * ch;
        if explicit {
            ops.push(Op::Fill {
                x,
                y,
                w: u32::from(m.width),
                h: u32::from(m.height),
                rgb: bg,
            });
        }
        if let Some(g) = fonts.cell_glyph(c, modifier.contains(Modifier::BOLD), m) {
            ops.push(glyph_op(x, y, g, fg));
        }
        underline(ops, x, y, u32::from(m.width), m, fg);
    }
}

/// Sized text: `text` fills `scale` rows and `scale` columns per char from (col, row), like OSC 66
/// `s=`. The display face is sized so its line box is the block height, shrunk to fit the width.
fn sized_text(ops: &mut Vec<Op>, (col, row, scale): (u16, u16, u8), text: &str, style: &Style, pen: Pen<'_>) {
    let Pen { fonts, m, theme } = pen;
    let scale = u32::from(scale.max(1));
    let n = text.chars().count() as u32;
    let block_w = n * scale * u32::from(m.width);
    let block_h = scale * u32::from(m.height);
    let x0 = i64::from(col) * i64::from(m.width);
    let y0 = i64::from(row) * i64::from(m.height);
    let fg = rgb(style.fg.unwrap_or(Color::Reset), default_fg(theme));
    if let Some(bg) = style.bg {
        ops.push(Op::Fill {
            x: x0,
            y: y0,
            w: block_w,
            h: block_h,
            rgb: rgb(bg, theme.bg_rgb()),
        });
    }
    let probe = 100.0;
    let (a, d) = fonts.display_line(probe);
    let px = sized_px(block_h, a, d, probe);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (text, px.to_bits(), block_w, block_h).hash(&mut h);
    let key = h.finish();
    let mask = fonts.sized_mask(key, || {
        let line = fonts.display_line(px);
        squeeze(&text_mask(fonts, text, px, block_h, line), block_w)
    });
    ops.push(Op::Mask {
        x: x0,
        y: y0,
        mask,
        rgb: fg,
        key: MaskKey::Sized(key),
    });
}

/// Display font size whose line box (ascent − descent) is `block_h`, from metrics measured at `probe`.
pub fn sized_px(block_h: u32, ascent: f32, descent: f32, probe: f32) -> f32 {
    block_h as f32 * probe / (ascent - descent).max(1.0)
}

/// Baseline of a line box of `(ascent, descent)` centred in `block_h`, from the block top.
pub fn sized_baseline(block_h: u32, (ascent, descent): (f32, f32)) -> i64 {
    ((block_h as f32 - (ascent - descent)) / 2.0 + ascent).round() as i64
}

/// `text` in the display face at `px` on one line `block_h` tall, at its natural width.
fn text_mask(fonts: &Fonts, text: &str, px: f32, block_h: u32, line: (f32, f32)) -> Mask {
    let baseline = sized_baseline(block_h, line);
    let width = fonts.display_width(text, px).ceil().max(1.0) as usize;
    let height = block_h as usize;
    let mut data = vec![0u8; width * height];
    let mut pen = 0.0f32;
    for c in text.chars() {
        let g = fonts.display_glyph(c, px);
        let gx = pen.round() as i64 + i64::from(g.x);
        let gy = baseline + i64::from(g.y);
        for my in 0..g.height {
            for mx in 0..g.width {
                let (x, y) = (gx + mx as i64, gy + my as i64);
                if x >= 0 && y >= 0 && (x as usize) < width && (y as usize) < height {
                    let i = y as usize * width + x as usize;
                    data[i] = data[i].max(g.data[my * g.width + mx]);
                }
            }
        }
        pen += g.advance;
    }
    Mask {
        width,
        height,
        data,
        ..Mask::default()
    }
}

/// Narrows `m` to at most `max_w` columns (box filter); narrower masks are returned unchanged.
fn squeeze(m: &Mask, max_w: u32) -> Mask {
    let max_w = max_w as usize;
    if m.width <= max_w || max_w == 0 {
        return m.clone();
    }
    let f = m.width as f32 / max_w as f32;
    let mut data = vec![0u8; max_w * m.height];
    for x in 0..max_w {
        let (s0, s1) = (x as f32 * f, (x + 1) as f32 * f);
        for y in 0..m.height {
            let row = &m.data[y * m.width..(y + 1) * m.width];
            let mut sum = 0.0;
            let mut sx = s0.floor() as usize;
            while (sx as f32) < s1 && sx < m.width {
                let lo = s0.max(sx as f32);
                let hi = s1.min(sx as f32 + 1.0);
                sum += f32::from(row[sx]) * (hi - lo);
                sx += 1;
            }
            data[y * max_w + x] = (sum / f).round().min(255.0) as u8;
        }
    }
    Mask {
        width: max_w,
        height: m.height,
        data,
        ..Mask::default()
    }
}

/// The drawing steps of one frame after the base fill and the images, in order: explicit cell
/// backgrounds, then glyphs with their underline and strike, then sized text and links.
pub fn frame_ops(buf: &Buffer, overlays: &[Overlay], fonts: &Fonts, m: &CellMetrics, theme: &Theme) -> Vec<Op> {
    let mut ops = Vec::new();
    let (cw, ch) = (i64::from(m.width), i64::from(m.height));
    let area = buf.area;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let c = &buf[(x, y)];
            let (_, bg, explicit) = cell_colors(c.fg, c.bg, c.modifier, theme);
            if explicit {
                ops.push(Op::Fill {
                    x: i64::from(x) * cw,
                    y: i64::from(y) * ch,
                    w: u32::from(m.width),
                    h: u32::from(m.height),
                    rgb: bg,
                });
            }
        }
    }
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let c = &buf[(x, y)];
            // skipped cells are the overlays' to draw
            if c.diff_option == CellDiffOption::Skip || c.modifier.contains(Modifier::HIDDEN) {
                continue;
            }
            let (fg, _, _) = cell_colors(c.fg, c.bg, c.modifier, theme);
            let (px, py) = (i64::from(x) * cw, i64::from(y) * ch);
            let mut chars = c.symbol().chars();
            if let Some(first) = chars.next()
                && let Some(g) = fonts.cell_glyph(first, c.modifier.contains(Modifier::BOLD), m)
            {
                ops.push(glyph_op(px, py, g, fg));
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
                });
            }
        }
    }
    let pen = Pen { fonts, m, theme };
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
    let (cw, ch) = (i64::from(m.width), i64::from(m.height));
    images
        .iter()
        .map(|si| {
            let origin = (i64::from(si.area.x) * cw, i64::from(si.area.y) * ch);
            let rows_left = (i64::from(canvas.1) - origin.1).max(0) as u32;
            let rows = (u32::from(si.area.height) * u32::from(m.height))
                .min(rows_left)
                .min(si.height());
            let cols = (u32::from(si.area.width) * u32::from(m.width)).min(si.map.width());
            (origin.0, origin.1, cols, rows)
        })
        .collect()
}

/// Paints one frame. `canvas` keeps its size; pixels outside the grid get the base background.
pub fn paint(
    canvas: &mut Canvas,
    buf: &Buffer,
    overlays: &[Overlay],
    images: &[SlotImage<'_>],
    fonts: &Fonts,
    m: &CellMetrics,
    theme: &Theme,
) {
    let base = theme.bg_rgb();
    canvas.pixels.fill(pack(base));
    blit_images(canvas, images, m);
    for op in frame_ops(buf, overlays, fonts, m, theme) {
        match op {
            Op::Fill { x, y, w, h, rgb } => canvas.fill(x, y, w, h, rgb),
            Op::Mask { x, y, mask, rgb, .. } => canvas.mask(x, y, &mask, rgb),
        }
    }
}

#[cfg(test)]
mod tests {
    use insider_render::RgbaImage;
    use ratatui::layout::Rect;

    use super::*;
    use crate::gfx::OwnedSlotImage;

    fn setup(cols: u16, rows: u16) -> (Fonts, CellMetrics, Canvas, Buffer) {
        let fonts = Fonts::load().unwrap();
        let m = fonts.metrics(1.0);
        let canvas = Canvas::new(u32::from(cols * m.width), u32::from(rows * m.height));
        (fonts, m, canvas, Buffer::empty(Rect::new(0, 0, cols, rows)))
    }

    fn cell_px(canvas: &Canvas, m: &CellMetrics, col: u16, row: u16) -> Vec<[u8; 3]> {
        let mut v = Vec::new();
        for y in 0..u32::from(m.height) {
            for x in 0..u32::from(m.width) {
                v.push(
                    canvas
                        .get(u32::from(col * m.width) + x, u32::from(row * m.height) + y)
                        .unwrap(),
                );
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
    fn colors_map_consistently() {
        let t = Theme::default();
        assert_eq!(rgb(Color::Reset, [1, 2, 3]), [1, 2, 3]);
        assert_eq!(rgb(Color::Rgb(9, 8, 7), [0; 3]), [9, 8, 7]);
        assert_eq!(rgb(Color::Indexed(9), [0; 3]), rgb(Color::LightRed, [0; 3]));
        assert_eq!(rgb(Color::Indexed(16), [0; 3]), [0, 0, 0]);
        assert_eq!(rgb(Color::Indexed(231), [0; 3]), [255, 255, 255]);
        assert_eq!(rgb(Color::Indexed(232), [0; 3]), [8, 8, 8]);
        let (f, b, explicit) = cell_colors(Color::Reset, Color::Reset, Modifier::REVERSED, &t);
        assert_eq!((f, b, explicit), (t.bg_rgb(), default_fg(&t), true));
    }

    #[test]
    fn cell_bg_and_fg_land_in_their_cell() {
        let (fonts, m, mut canvas, mut buf) = setup(4, 2);
        let t = Theme::default();
        buf[(1, 0)].set_symbol("█").set_fg(Color::Rgb(250, 0, 0));
        buf[(2, 1)].set_symbol(" ").set_bg(Color::Rgb(0, 0, 250));
        buf[(3, 1)].set_symbol("A").set_fg(Color::Rgb(0, 250, 0));
        paint(&mut canvas, &buf, &[], &[], &fonts, &m, &t);
        assert!(cell_px(&canvas, &m, 1, 0).iter().all(|&p| p == [250, 0, 0]));
        assert!(cell_px(&canvas, &m, 2, 1).iter().all(|&p| p == [0, 0, 250]));
        assert!(cell_px(&canvas, &m, 0, 0).iter().all(|&p| p == t.bg_rgb()));
        let a = cell_px(&canvas, &m, 3, 1);
        assert!(a.contains(&[0, 250, 0]) && a.contains(&t.bg_rgb()));
        // nothing bleeds into the neighbours
        assert!(cell_px(&canvas, &m, 0, 1).iter().all(|&p| p == t.bg_rgb()));
    }

    #[test]
    fn modifiers() {
        let (fonts, m, mut canvas, mut buf) = setup(3, 1);
        let t = Theme::default();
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
        paint(&mut canvas, &buf, &[], &[], &fonts, &m, &t);
        assert!(
            cell_px(&canvas, &m, 0, 0).iter().all(|&p| p == [200, 200, 200]),
            "reversed fills fg"
        );
        assert!(cell_px(&canvas, &m, 1, 0).iter().all(|&p| p == t.bg_rgb()), "hidden");
        assert!(
            cell_px(&canvas, &m, 2, 0).iter().all(|&p| p == [100, 0, 0]),
            "dim halves"
        );
        let mut buf = Buffer::empty(Rect::new(0, 0, 3, 1));
        buf[(0, 0)]
            .set_symbol(" ")
            .set_fg(Color::Rgb(0, 200, 0))
            .set_style(Style::new().add_modifier(Modifier::UNDERLINED));
        paint(&mut canvas, &buf, &[], &[], &fonts, &m, &t);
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
        let t = Theme::default();
        let area = Rect::new(0, 0, 4, 2);
        let img = red_image(u32::from(4 * m.width), u32::from(2 * m.height));
        let src: Vec<f32> = (0..img.width).map(|x| x as f32).collect();
        let owned = OwnedSlotImage::new(area, &img, &src);
        let images = [owned.as_slot()];
        buf[(3, 1)].set_bg(Color::Rgb(0, 0, 90));
        paint(&mut canvas, &buf, &[], &images, &fonts, &m, &t);
        assert!(cell_px(&canvas, &m, 0, 0).iter().all(|&p| p == [255, 0, 0]));
        assert!(
            cell_px(&canvas, &m, 3, 1).iter().all(|&p| p == [0, 0, 90]),
            "popup hides the graph"
        );
    }

    #[test]
    fn image_source_runs_follow_the_scroll_offset() {
        let (fonts, m, mut canvas, buf) = setup(2, 1);
        let t = Theme::default();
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
        paint(&mut canvas, &buf, &[], &images, &fonts, &m, &t);
        assert_eq!(canvas.get(0, 3), Some([0, 255, 0]));
        assert_eq!(
            canvas.get(1, 3),
            Some([128, 128, 0]),
            "linear between the two neighbours"
        );
        assert_eq!(canvas.get(2, 3), Some([255, 0, 0]));
    }

    #[test]
    fn sized_overlay_draws_at_scale() {
        let (fonts, m, mut canvas, mut buf) = setup(16, 6);
        let t = Theme::default();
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
        paint(&mut canvas, &buf, &o, &[], &fonts, &m, &t);
        let lit: Vec<(u32, u32)> = (0..canvas.height)
            .flat_map(|y| (0..canvas.width).map(move |x| (x, y)))
            .filter(|&(x, y)| canvas.get(x, y) != Some(t.bg_rgb()))
            .collect();
        let (ys, xs): (Vec<u32>, Vec<u32>) = lit.iter().map(|&(x, y)| (y, x)).unzip();
        let (top, bottom) = (*ys.iter().min().unwrap(), *ys.iter().max().unwrap());
        let (left, right) = (*xs.iter().min().unwrap(), *xs.iter().max().unwrap());
        let (cw, ch) = (u32::from(m.width), u32::from(m.height));
        // the display face sized so its line box is exactly 4 rows, like OSC 66 s=4
        let block_h = 4 * ch;
        let (a, d) = fonts.display_line(100.0);
        let px = sized_px(block_h, a, d, 100.0);
        let line = fonts.display_line(px);
        assert!(
            ((line.0 - line.1) - block_h as f32).abs() < 0.01,
            "{line:?} vs {block_h}"
        );
        let g = fonts.display_glyph('8', px);
        let ink: Vec<usize> = (0..g.height)
            .filter(|&y| g.data[y * g.width..(y + 1) * g.width].iter().any(|&v| v > 0))
            .collect();
        let glyph_top = sized_baseline(block_h, line) + i64::from(g.y);
        let want_top = i64::from(ch) + glyph_top + *ink.first().unwrap() as i64;
        let want_bottom = i64::from(ch) + glyph_top + *ink.last().unwrap() as i64;
        assert_eq!((i64::from(top), i64::from(bottom)), (want_top, want_bottom));
        assert!(top >= ch && bottom < 5 * ch, "inside its rows: {top}..{bottom}");
        assert!(left >= cw && right < 9 * cw, "inside its columns: {left}..{right}");
    }

    #[test]
    fn squeeze_keeps_height_and_coverage() {
        let m = Mask {
            width: 4,
            height: 2,
            data: vec![255, 255, 0, 0, 255, 0, 255, 0],
            ..Mask::default()
        };
        let s = squeeze(&m, 2);
        assert_eq!((s.width, s.height, s.data.clone()), (2, 2, vec![255, 0, 128, 128]));
        assert_eq!(squeeze(&m, 8), m);
    }

    #[test]
    fn link_overlay_is_underlined_text() {
        let (fonts, m, mut canvas, mut buf) = setup(6, 1);
        let t = Theme::default();
        for x in 0..4 {
            buf[(x, 0)].set_symbol("x").set_diff_option(CellDiffOption::Skip);
        }
        paint(&mut canvas, &buf, &[], &[], &fonts, &m, &t);
        assert!(
            cell_px(&canvas, &m, 0, 0).iter().all(|&p| p == t.bg_rgb()),
            "skipped cells are left"
        );
        let o = [Overlay::Link {
            col: 0,
            row: 0,
            text: "/bin".into(),
            url: "file:///bin".into(),
            style: Style::new().fg(Color::Rgb(0, 200, 0)),
        }];
        paint(&mut canvas, &buf, &o, &[], &fonts, &m, &t);
        let y = underline_y(&m);
        assert!((0..u32::from(4 * m.width)).all(|x| canvas.get(x, y) == Some([0, 200, 0])));
    }
}
