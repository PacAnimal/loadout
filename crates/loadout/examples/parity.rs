//! The pixel comparison of testing/linux/parity.sh: loadout's TUI in kitty against `loadout --gui`, both
//! on `--demo=still`, captured from the same composited desktop.
//!
//!   parity calibrate IMAGE COLS ROWS FG        grid of a kitty capture showing █ in the first and last cell
//!   parity compare  --kitty K.png --gui G.png [--shot S.png] --kitty-text K.txt --gui-text G.txt
//!                   --cols N --rows M --origin X,Y --cell W,H [--gui-grid N,M] [--images SPEC] --pad P --scale S
//!                   --backdrop RRGGBB --alpha A --bg RRGGBB --out DIR --name NAME
//!   parity self-check (the compare options without --gui/--shot/--gui-text)
//!   parity window   IMAGE OUT BACKDROP      a macOS window capture (straight RGBA, title bar on top): prints the
//!                                           title bar's height, the rows its separator covers of the content,
//!                                           and its colour; writes the content over BACKDROP
//!   compare … [--chrome-top N]               N rows of window chrome over the content's top: not padding
//!
//! compare checks (0) the two screens' text, (a) geometry, (b) every text cell, (c) transparency, (d) the
//! graph (image) cells, and (e) that the GUI's own shot is what reached the screen; prints the numbers, on
//! failure writes NAME-diff.png, NAME-heatmap.png and NAME-cells.txt to DIR, and exits 1. self-check feeds
//! the kitty capture against itself (must pass) and against a cell-shifted, a wrong-opacity and a
//! wider-cell copy of itself (each must fail), so the thresholds are known to catch regressions.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// per-channel tolerance of a cell's background colour
const TOL_BG: i32 = 6;
/// per-channel tolerance of the default background against the expected composite
const TOL_COMPOSITE: i32 = 4;
/// per-channel tolerance of a cell's text colour (antialiasing moves the core colour a little)
const TOL_FG: i32 = 28;
/// ink coverage below which a cell counts as empty
const EMPTY: f64 = 0.015;
/// glyph shape: correlation of the blurred ink maps
const MIN_CORR: f64 = 0.55;
/// glyph weight: smaller / larger ink coverage
const MIN_COVER_RATIO: f64 = 0.5;
/// text cells allowed to fail (rasteriser differences), as a fraction of all cells
const CELL_BUDGET: f64 = 0.005;
/// graph cells: correlation and mean absolute difference over all of them
const MIN_IMAGE_CORR: f64 = 0.8;
const MAX_IMAGE_MAD: f64 = 24.0;
/// GUI shot against the window capture: per-channel tolerance and the share of pixels within it
const TOL_SHOT: i32 = 6;
/// Logical px of a macOS window's rounded bottom corners the padding check leaves out.
const WINDOW_CORNER: i64 = 24;
const MIN_SHOT_MATCH: f64 = 0.995;
/// geometry search around kitty's grid, px
const SEARCH: i64 = 3;

type Rgb = [u8; 3];

#[derive(Clone)]
struct Img {
    w: usize,
    h: usize,
    px: Vec<Rgb>,
    alpha: Option<Vec<u8>>,
}

impl Img {
    fn get(&self, x: i64, y: i64) -> Option<Rgb> {
        (x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h)
            .then(|| self.px[y as usize * self.w + x as usize])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Grid {
    ox: i64,
    oy: i64,
    cw: i64,
    ch: i64,
    cols: i64,
    rows: i64,
}

impl std::fmt::Display for Grid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}x{} cells of {}x{} px at {},{}",
            self.cols, self.rows, self.cw, self.ch, self.ox, self.oy
        )
    }
}

fn read_png(path: &Path) -> Result<Img, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut dec = png::Decoder::new(std::io::BufReader::new(file));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().map_err(|e| format!("{}: {e}", path.display()))?;
    let mut buf = vec![0; reader.output_buffer_size().unwrap_or(0)];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    buf.truncate(info.buffer_size());
    let (w, h) = (info.width as usize, info.height as usize);
    let (px, alpha): (Vec<Rgb>, Option<Vec<u8>>) = match info.color_type {
        png::ColorType::Rgb => (buf.chunks(3).map(|p| [p[0], p[1], p[2]]).collect(), None),
        png::ColorType::Rgba => (
            buf.chunks(4).map(|p| [p[0], p[1], p[2]]).collect(),
            Some(buf.chunks(4).map(|p| p[3]).collect()),
        ),
        png::ColorType::Grayscale => (buf.iter().map(|&g| [g, g, g]).collect(), None),
        png::ColorType::GrayscaleAlpha => (
            buf.chunks(2).map(|p| [p[0], p[0], p[0]]).collect(),
            Some(buf.chunks(2).map(|p| p[1]).collect()),
        ),
        png::ColorType::Indexed => return Err(format!("{}: palette not expanded", path.display())),
    };
    Ok(Img { w, h, px, alpha })
}

fn write_png(path: &Path, w: usize, h: usize, rgb: &[Rgb]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    let flat: Vec<u8> = rgb.iter().flatten().copied().collect();
    wr.write_image_data(&flat).map_err(|e| e.to_string())?;
    wr.finish().map_err(|e| e.to_string())
}

fn hex(s: &str) -> Result<Rgb, String> {
    let s = s.trim_start_matches('#');
    let v = u32::from_str_radix(s, 16).map_err(|_| format!("not a colour: {s}"))?;
    if s.len() != 6 {
        return Err(format!("not a colour: {s}"));
    }
    Ok([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

fn hexs(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn diff(a: Rgb, b: Rgb) -> i32 {
    (0..3)
        .map(|i| (i32::from(a[i]) - i32::from(b[i])).abs())
        .max()
        .unwrap_or(0)
}

/// `bg` at opacity `alpha` over `backdrop`
fn composite(bg: Rgb, alpha: f64, backdrop: Rgb) -> Rgb {
    let mix = |i: usize| (alpha * f64::from(bg[i]) + (1.0 - alpha) * f64::from(backdrop[i])).round() as u8;
    [mix(0), mix(1), mix(2)]
}

fn mode(px: impl Iterator<Item = Rgb>) -> Rgb {
    let mut counts: HashMap<Rgb, u32> = HashMap::new();
    for p in px {
        *counts.entry(p).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by_key(|&(c, n)| (n, c))
        .map_or([0; 3], |(c, _)| c)
}

// --- calibrate -----------------------------------------------------------------------------------------

/// Bounding box of the pixels near `fg` inside the rectangle.
fn bbox(img: &Img, fg: Rgb, x0: usize, y0: usize, x1: usize, y1: usize) -> Option<(i64, i64, i64, i64)> {
    let mut b: Option<(i64, i64, i64, i64)> = None;
    for y in y0..y1.min(img.h) {
        for x in x0..x1.min(img.w) {
            if diff(img.px[y * img.w + x], fg) <= 8 {
                let (x, y) = (x as i64, y as i64);
                b = Some(b.map_or((x, y, x, y), |(a, c, d, e)| (a.min(x), c.min(y), d.max(x), e.max(y))));
            }
        }
    }
    b
}

fn calibrate(img: &Img, cols: i64, rows: i64, fg: Rgb) -> Result<Grid, String> {
    let (hw, hh) = (img.w / 2, img.h / 2);
    let first = bbox(img, fg, 0, 0, hw, hh).ok_or("no █ in the top-left quarter of the calibration capture")?;
    let last =
        bbox(img, fg, hw, hh, img.w, img.h).ok_or("no █ in the bottom-right quarter of the calibration capture")?;
    let (cw, ch) = (first.2 - first.0 + 1, first.3 - first.1 + 1);
    let g = Grid {
        ox: first.0,
        oy: first.1,
        cw,
        ch,
        cols,
        rows,
    };
    let (lw, lh) = (last.2 - last.0 + 1, last.3 - last.1 + 1);
    let want = (g.ox + (cols - 1) * cw, g.oy + (rows - 1) * ch);
    if (lw, lh) != (cw, ch) || (last.0, last.1) != want {
        return Err(format!(
            "the last cell's █ is {lw}x{lh} at {},{}; a grid of {cols}x{rows} cells of {cw}x{ch} px from {},{} puts it at {},{}",
            last.0, last.1, g.ox, g.oy, want.0, want.1
        ));
    }
    Ok(g)
}

// --- geometry ------------------------------------------------------------------------------------------

/// Ink profile along x (or y): per column (row), the summed distance from the image's main colour.
fn profile(img: &Img, along_x: bool) -> Vec<f64> {
    let bg = mode(img.px.iter().copied());
    let n = if along_x { img.w } else { img.h };
    let mut p = vec![0.0; n];
    for y in 0..img.h {
        for x in 0..img.w {
            let d = f64::from(diff(img.px[y * img.w + x], bg));
            p[if along_x { x } else { y }] += d;
        }
    }
    p
}

/// The (origin, cell size) along one axis of `g` that lines the GUI's profile up with kitty's best.
fn fit_axis(pk: &[f64], pg: &[f64], o: i64, c: i64, n: i64) -> (i64, i64, f64) {
    let at = |p: &[f64], i: i64| {
        if i >= 0 && (i as usize) < p.len() {
            p[i as usize]
        } else {
            0.0
        }
    };
    let mut best = (o, c, f64::INFINITY);
    for gc in (c - 2).max(1)..=c + 2 {
        for go in (o - SEARCH).max(0)..=o + SEARCH {
            let (mut num, mut den) = (0.0, 0.0);
            for cell in 0..n {
                for u in 0..c.min(gc) {
                    let (a, b) = (at(pk, o + cell * c + u), at(pg, go + cell * gc + u));
                    num += (a - b).abs();
                    den += a + b;
                }
            }
            let score = if den > 0.0 { num / den } else { 0.0 };
            // ties go to kitty's own value, so an empty profile does not invent an offset
            let closer = (go - o).abs() + (gc - c).abs() < (best.0 - o).abs() + (best.1 - c).abs();
            if score < best.2 - 1e-9 || ((score - best.2).abs() <= 1e-9 && closer) {
                best = (go, gc, score);
            }
        }
    }
    best
}

fn fit(k: &Img, kg: Grid, g: &Img) -> (Grid, f64, f64) {
    let (x, y) = (
        fit_axis(&profile(k, true), &profile(g, true), kg.ox, kg.cw, kg.cols),
        fit_axis(&profile(k, false), &profile(g, false), kg.oy, kg.ch, kg.rows),
    );
    (
        Grid {
            ox: x.0,
            cw: x.1,
            oy: y.0,
            ch: y.1,
            ..kg
        },
        x.2,
        y.2,
    )
}

// --- cells ---------------------------------------------------------------------------------------------

struct Cell {
    bg: Rgb,
    /// ink per pixel, 0..1, row-major cw×ch
    ink: Vec<f64>,
    cover: f64,
    fg: Option<Rgb>,
}

fn cell(img: &Img, g: Grid, c: i64, r: i64) -> Cell {
    let (x0, y0) = (g.ox + c * g.cw, g.oy + r * g.ch);
    let pix: Vec<Rgb> = (0..g.ch)
        .flat_map(|v| (0..g.cw).map(move |u| (u, v)))
        .map(|(u, v)| img.get(x0 + u, y0 + v).unwrap_or([0; 3]))
        .collect();
    let bg = mode(pix.iter().copied());
    let ink: Vec<f64> = pix.iter().map(|&p| f64::from(diff(p, bg)) / 255.0).collect();
    let cover = ink.iter().sum::<f64>() / ink.len().max(1) as f64;
    let peak = ink.iter().copied().fold(0.0, f64::max);
    let core: Vec<Rgb> = pix
        .iter()
        .zip(&ink)
        .filter(|&(_, &i)| peak > 0.1 && i >= 0.75 * peak)
        .map(|(&p, _)| p)
        .collect();
    let fg = (core.len() >= 2).then(|| {
        let s = core.iter().fold([0u64; 3], |a, p| {
            [a[0] + u64::from(p[0]), a[1] + u64::from(p[1]), a[2] + u64::from(p[2])]
        });
        let n = core.len() as u64;
        [(s[0] / n) as u8, (s[1] / n) as u8, (s[2] / n) as u8]
    });
    Cell { bg, ink, cover, fg }
}

/// `C,R WxH C,R WxH …` (or `-`) as (col, row, width, height) rectangles.
fn image_cells(spec: &str) -> Result<Vec<(i64, i64, i64, i64)>, String> {
    if spec.trim() == "-" {
        return Ok(Vec::new());
    }
    let bad = || format!("--images: expected C,R WxH pairs, got {spec:?}");
    let parts: Vec<&str> = spec.split_whitespace().collect();
    parts
        .chunks(2)
        .map(|p| {
            let [at, size] = p else { return Err(bad()) };
            let (c, r) = at.split_once(',').ok_or_else(bad)?;
            let (w, h) = size.split_once('x').ok_or_else(bad)?;
            let n = |v: &str| v.parse::<i64>().map_err(|_| bad());
            Ok((n(c)?, n(r)?, n(w)?, n(h)?))
        })
        .collect()
}

fn blur(v: &[f64], w: usize, h: usize, r: usize) -> Vec<f64> {
    let mut out = vec![0.0; v.len()];
    for y in 0..h {
        for x in 0..w {
            let (mut s, mut n) = (0.0, 0.0);
            for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                    s += v[yy * w + xx];
                    n += 1.0;
                }
            }
            out[y * w + x] = s / n;
        }
    }
    out
}

fn pearson(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len()) as f64;
    if n == 0.0 {
        return 1.0;
    }
    let (ma, mb) = (a.iter().sum::<f64>() / n, b.iter().sum::<f64>() / n);
    let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        sab += (x - ma) * (y - mb);
        saa += (x - ma) * (x - ma);
        sbb += (y - mb) * (y - mb);
    }
    if saa == 0.0 || sbb == 0.0 {
        return if saa == sbb { 1.0 } else { 0.0 };
    }
    sab / (saa * sbb).sqrt()
}

/// Same-size view of a GUI cell on kitty's cell size (nearest pixel).
fn resample(c: &Cell, from: Grid, to: Grid) -> Vec<f64> {
    (0..to.ch)
        .flat_map(|v| (0..to.cw).map(move |u| (u, v)))
        .map(|(u, v)| {
            let (x, y) = (
                (u * from.cw / to.cw).min(from.cw - 1),
                (v * from.ch / to.ch).min(from.ch - 1),
            );
            c.ink[(y * from.cw + x) as usize]
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Verdict {
    Ok,
    Blank,
    Bg,
    Shape,
    Fg,
    Image,
}

// --- text ----------------------------------------------------------------------------------------------

fn text_rows(path: &Path) -> Result<Vec<Vec<char>>, String> {
    let s = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut rows: Vec<Vec<char>> = s.lines().map(|l| l.trim_end().chars().collect()).collect();
    while rows.last().is_some_and(Vec::is_empty) {
        rows.pop();
    }
    Ok(rows)
}

fn char_at(rows: &[Vec<char>], c: i64, r: i64) -> char {
    rows.get(r as usize)
        .and_then(|row| row.get(c as usize))
        .copied()
        .unwrap_or(' ')
}

// --- compare -------------------------------------------------------------------------------------------

#[derive(Clone)]
struct Params {
    grid: Grid,
    gui_grid: Option<(i64, i64)>,
    /// the cells the graph images cover, from the GUI dump's `images:` line (`C,R WxH …` or `-`);
    /// without it a blank cell with ink counts as image
    images: Option<Vec<(i64, i64, i64, i64)>>,
    /// rows of window chrome (macOS's title bar separator) over the content's top
    chrome_top: i64,
    pad: i64,
    scale: i64,
    backdrop: Rgb,
    alpha: f64,
    bg: Rgb,
}

#[derive(Default)]
struct Report {
    text: Option<bool>,
    geometry: bool,
    cells: bool,
    transparency: bool,
    images: bool,
    shot: Option<bool>,
    log: String,
    verdicts: Vec<Verdict>,
    failed_cells: Vec<String>,
}

impl Report {
    fn ok(&self) -> bool {
        self.text != Some(false)
            && self.geometry
            && self.cells
            && self.transparency
            && self.images
            && self.shot != Some(false)
    }
}

macro_rules! say {
    ($r:expr, $($t:tt)*) => {{
        let _ = writeln!($r.log, $($t)*);
    }};
}

fn mark(b: bool) -> &'static str {
    if b { "ok  " } else { "FAIL" }
}

/// The colour that, at `alpha` over `backdrop`, shows as `seen`; and the opacity that shows `bg` as `seen`
/// (on the channel where bg and backdrop differ most).
fn solve(seen: Rgb, p: &Params) -> (String, f64) {
    let c = |i: usize| {
        ((f64::from(seen[i]) - (1.0 - p.alpha) * f64::from(p.backdrop[i])) / p.alpha)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    let i = (0..3)
        .max_by_key(|&i| (i32::from(p.bg[i]) - i32::from(p.backdrop[i])).abs())
        .unwrap_or(1);
    let span = f64::from(p.bg[i]) - f64::from(p.backdrop[i]);
    let a = if span == 0.0 {
        f64::NAN
    } else {
        (f64::from(seen[i]) - f64::from(p.backdrop[i])) / span
    };
    (hexs([c(0), c(1), c(2)]), a)
}

/// Mean colour and worst distance from `want` of the padding pixels (outside the grid's origin band).
/// The padding pixels, but for a `corner` px square at each bottom corner: macOS rounds a window's
/// corners there, cutting them out of its capture. (mode, worst distance from `want`, pixels)
fn padding(img: &Img, g: Grid, want: Rgb, (corner, chrome): (i64, i64)) -> Option<(Rgb, i32, usize)> {
    let (w, h) = (img.w as i64, img.h as i64);
    let mut v = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let rounded = y >= h - corner && (x < corner || x >= w - corner);
            if (x < g.ox || y < g.oy) && !rounded && y >= chrome {
                v.push(img.px[(y * w + x) as usize]);
            }
        }
    }
    if v.is_empty() {
        return None;
    }
    let worst = v.iter().map(|&p| diff(p, want)).max().unwrap_or(0);
    Some((mode(v.iter().copied()), worst, v.len()))
}

#[allow(clippy::too_many_arguments)]
fn compare(
    k: &Img,
    g: &Img,
    shot: Option<&Img>,
    kt: Option<&[Vec<char>]>,
    gt: Option<&[Vec<char>]>,
    p: &Params,
) -> Report {
    let mut r = Report::default();
    let kg = p.grid;
    let expect = composite(p.bg, p.alpha, p.backdrop);

    // (0) the same text on both screens, runs of spaces as one: kitty's get-text leaves out the
    // cells under sized text (OSC 66), so a row with the wordmark is shorter there; (b) checks places
    if let (Some(kt), Some(gt)) = (kt, gt) {
        let n = kt.len().max(gt.len());
        let words = |t: &[Vec<char>], i: usize| {
            t.get(i).map_or(String::new(), |v| {
                v.iter()
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        };
        let differ: Vec<usize> = (0..n).filter(|&i| words(kt, i) != words(gt, i)).collect();
        r.text = Some(differ.is_empty());
        say!(
            r,
            "{} (0) text: {} of {n} rows differ",
            mark(differ.is_empty()),
            differ.len()
        );
        for &i in differ.iter().take(4) {
            let show = |t: &[Vec<char>]| t.get(i).map_or(String::new(), |v| v.iter().collect());
            say!(r, "       row {i:>3} kitty: {:?}", show(kt));
            say!(r, "       row {i:>3} gui:   {:?}", show(gt));
        }
    }

    // (a) geometry: kitty's measured grid against the GUI grid that lines its pixels up best
    let (gg, sx, sy) = fit(k, kg, g);
    let want_pad = p.pad * p.scale;
    let sizes = (k.w, k.h) == (g.w, g.h);
    let grid_same = gg == kg;
    // kitty centres the grid (placement_strategy center): the padding plus under a cell left over
    let centred = |o: i64, cell: i64| o >= want_pad && o < want_pad + cell;
    let pad_ok = centred(kg.ox, kg.cw) && centred(kg.oy, kg.ch);
    let text_grid = p.gui_grid.is_none_or(|(c, rw)| (c, rw) == (kg.cols, kg.rows));
    r.geometry = sizes && grid_same && pad_ok && text_grid;
    say!(r, "{} (a) geometry", mark(r.geometry));
    say!(r, "       kitty window {}x{} px, grid {kg}", k.w, k.h);
    say!(
        r,
        "       gui   window {}x{} px, grid {gg} (fit residual x {sx:.3} y {sy:.3})",
        g.w,
        g.h
    );
    if let Some((c, rw)) = p.gui_grid {
        say!(
            r,
            "       gui reports {c}x{rw} cells{}",
            if text_grid { "" } else { " (kitty has a different grid)" }
        );
    }
    if !pad_ok {
        say!(
            r,
            "       kitty's grid origin {},{} is not the padding {want_pad} px ({} × scale {}) plus centring",
            kg.ox,
            kg.oy,
            p.pad,
            p.scale
        );
    }
    if !sizes {
        say!(r, "       window sizes differ");
    }

    // (b) cells, (d) graph cells
    let blur_r = p.scale.max(1) as usize;
    let (mut fails, mut by) = (0usize, [0usize; 6]);
    let (mut img_k, mut img_g, mut img_mad, mut img_n) = (Vec::new(), Vec::new(), 0.0, 0usize);
    let mut bg_worst = 0;
    for row in 0..kg.rows {
        for col in 0..kg.cols {
            let (a, b) = (cell(k, kg, col, row), cell(g, gg, col, row));
            let ch = kt.map_or('?', |t| char_at(t, col, row));
            let bink = resample(&b, gg, kg);
            let (ka, kb) = (
                blur(&a.ink, kg.cw as usize, kg.ch as usize, blur_r),
                blur(&bink, kg.cw as usize, kg.ch as usize, blur_r),
            );
            let bgd = diff(a.bg, b.bg);
            bg_worst = bg_worst.max(bgd);
            // kitty's text has spaces under sized text too, so the GUI's slot list decides when given
            let image = match &p.images {
                // and blank in kitty's text too, so a GUI claiming text cells as image cannot hide them
                Some(rects) => {
                    ch == ' '
                        && rects
                            .iter()
                            .any(|&(c, r, w, h)| (c..c + w).contains(&col) && (r..r + h).contains(&row))
                }
                None => ch == ' ' && (a.cover > EMPTY || b.cover > EMPTY),
            };
            let v = if image {
                img_k.extend_from_slice(&ka);
                img_g.extend_from_slice(&kb);
                img_mad += f64::from(bgd);
                img_n += 1;
                Verdict::Image
            } else if bgd > TOL_BG {
                Verdict::Bg
            } else if a.cover <= EMPTY && b.cover <= EMPTY {
                Verdict::Blank
            } else {
                let corr = pearson(&ka, &kb);
                let ratio = a.cover.min(b.cover) / a.cover.max(b.cover);
                if corr < MIN_CORR || ratio < MIN_COVER_RATIO {
                    Verdict::Shape
                } else if let (Some(fa), Some(fb)) = (a.fg, b.fg)
                    && diff(fa, fb) > TOL_FG
                {
                    Verdict::Fg
                } else {
                    Verdict::Ok
                }
            };
            if matches!(v, Verdict::Bg | Verdict::Shape | Verdict::Fg) {
                fails += 1;
                by[v as usize] += 1;
                let corr = pearson(&ka, &kb);
                r.failed_cells.push(format!(
                    "cell {col:>3},{row:>2} {ch:?} {:5} bg {}/{} ink {:.3}/{:.3} corr {corr:.2} fg {}/{}",
                    match v {
                        Verdict::Bg => "bg",
                        Verdict::Shape => "shape",
                        _ => "fg",
                    },
                    hexs(a.bg),
                    hexs(b.bg),
                    a.cover,
                    b.cover,
                    a.fg.map_or("-".into(), hexs),
                    b.fg.map_or("-".into(), hexs),
                ));
            }
            r.verdicts.push(v);
        }
    }
    let total = (kg.cols * kg.rows) as usize;
    let budget = ((total as f64 * CELL_BUDGET).floor() as usize).max(2);
    r.cells = fails <= budget;
    say!(
        r,
        "{} (b) cells: {fails} of {total} fail (budget {budget}): {} background, {} glyph shape, {} text colour; worst background Δ {bg_worst}",
        mark(r.cells),
        by[Verdict::Bg as usize],
        by[Verdict::Shape as usize],
        by[Verdict::Fg as usize]
    );

    // (c) transparency: the default background is bg at alpha over the backdrop, in both
    let chrome = (WINDOW_CORNER * p.scale, p.chrome_top);
    let kp = padding(k, kg, expect, chrome);
    let gp = padding(g, gg, expect, chrome);
    let pad_line = |name: &str, pp: Option<(Rgb, i32, usize)>, r: &mut Report| -> bool {
        match pp {
            Some((c, worst, n)) => {
                let (solved, a) = solve(c, p);
                say!(
                    r,
                    "       {name} padding {} ({n} px, worst Δ {worst} from {}): as {} at {:.2}, or {solved} at {:.2}",
                    hexs(c),
                    hexs(expect),
                    hexs(p.bg),
                    a,
                    p.alpha
                );
                worst <= TOL_COMPOSITE
            }
            None => {
                say!(r, "       {name}: no padding pixels");
                false
            }
        }
    };
    let mut lines = Report::default();
    let kok = pad_line("kitty", kp, &mut lines);
    let gok = pad_line("gui  ", gp, &mut lines);
    r.transparency = kok && gok;
    say!(
        r,
        "{} (c) transparency: default background should be {} = {} at {:.2} over {}",
        mark(r.transparency),
        hexs(expect),
        hexs(p.bg),
        p.alpha,
        hexs(p.backdrop)
    );
    r.log.push_str(&lines.log);

    // (d) graph (image) cells as one region
    if img_n == 0 {
        r.images = true;
        say!(r, "{} (d) graph cells: none on this page", mark(true));
    } else {
        let corr = pearson(&img_k, &img_g);
        let mad = img_mad / img_n as f64;
        r.images = corr >= MIN_IMAGE_CORR && mad <= MAX_IMAGE_MAD;
        say!(
            r,
            "{} (d) graph cells: {img_n}, ink correlation {corr:.3} (≥ {MIN_IMAGE_CORR}), mean background Δ {mad:.1} (≤ {MAX_IMAGE_MAD})",
            mark(r.images)
        );
    }

    // (e) the GUI's own shot, over the backdrop, is what the desktop shows
    if let Some(s) = shot {
        let mut ok = true;
        let mut why = Vec::new();
        if (s.w, s.h) != (g.w, g.h) {
            ok = false;
            why.push(format!("shot is {}x{}, the window capture {}x{}", s.w, s.h, g.w, g.h));
        }
        match &s.alpha {
            None => {
                ok = false;
                why.push("shot has no alpha channel (RGB): cannot show the window's transparency".into());
            }
            Some(al) => {
                let want = (p.alpha * 255.0).round() as i32;
                let pad_a: Vec<i32> = (0..s.h as i64)
                    .flat_map(|y| (0..s.w as i64).map(move |x| (x, y)))
                    .filter(|&(x, y)| x < gg.ox || y < gg.oy)
                    .map(|(x, y)| i32::from(al[(y * s.w as i64 + x) as usize]))
                    .collect();
                let worst = pad_a.iter().map(|a| (a - want).abs()).max().unwrap_or(0);
                if pad_a.is_empty() || worst > 3 {
                    ok = false;
                }
                why.push(format!("shot padding alpha worst Δ {worst} from {want}"));
                if (s.w, s.h) == (g.w, g.h) {
                    let within =
                        s.px.iter()
                            .zip(al)
                            .zip(&g.px)
                            .filter(|&((&c, &a), &seen)| {
                                diff(composite(c, f64::from(a) / 255.0, p.backdrop), seen) <= TOL_SHOT
                            })
                            .count();
                    let share = within as f64 / s.px.len().max(1) as f64;
                    ok &= share >= MIN_SHOT_MATCH;
                    why.push(format!(
                        "{:.2}% of pixels match the capture (≥ {:.1}%)",
                        share * 100.0,
                        MIN_SHOT_MATCH * 100.0
                    ));
                }
            }
        }
        r.shot = Some(ok);
        say!(r, "{} (e) LOADOUT_GUI_SHOT: {}", mark(ok), why.join("; "));
    }
    r
}

fn artifacts(k: &Img, g: &Img, r: &Report, p: &Params, out: &Path, name: &str) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let kg = p.grid;
    // diff: amplified per-pixel difference over a dim copy of the kitty capture
    let diffpx: Vec<Rgb> = (0..k.h as i64)
        .flat_map(|y| (0..k.w as i64).map(move |x| (x, y)))
        .map(|(x, y)| {
            let a = k.get(x, y).unwrap_or([0; 3]);
            match g.get(x, y) {
                Some(b) => {
                    let d = (diff(a, b) * 4).min(255) as u8;
                    [d.max(a[0] / 4), a[1] / 4, a[2] / 4]
                }
                None => [255, 0, 255],
            }
        })
        .collect();
    write_png(&out.join(format!("{name}-diff.png")), k.w, k.h, &diffpx)?;
    // heatmap: every cell's verdict tinted over the kitty capture
    let mut heat = k.px.clone();
    for (i, v) in r.verdicts.iter().enumerate() {
        let (c, rw) = (i as i64 % kg.cols, i as i64 / kg.cols);
        let tint: Option<Rgb> = match v {
            Verdict::Ok | Verdict::Blank => None,
            Verdict::Bg => Some([255, 0, 255]),
            Verdict::Shape => Some([255, 0, 0]),
            Verdict::Fg => Some([255, 255, 0]),
            Verdict::Image => Some(if r.images { [0, 80, 255] } else { [255, 128, 0] }),
        };
        let Some(t) = tint else { continue };
        for v in 0..kg.ch {
            for u in 0..kg.cw {
                let (x, y) = (kg.ox + c * kg.cw + u, kg.oy + rw * kg.ch + v);
                if x < k.w as i64 && y < k.h as i64 {
                    let q = &mut heat[(y * k.w as i64 + x) as usize];
                    *q = [0, 1, 2].map(|j| ((u16::from(q[j]) + 2 * u16::from(t[j])) / 3) as u8);
                }
            }
        }
    }
    write_png(&out.join(format!("{name}-heatmap.png")), k.w, k.h, &heat)?;
    let mut cells = r.log.clone();
    cells.push_str("\nfailing cells (kitty/gui):\n");
    for l in &r.failed_cells {
        cells.push_str(l);
        cells.push('\n');
    }
    std::fs::write(out.join(format!("{name}-cells.txt")), cells).map_err(|e| e.to_string())
}

// --- self-check ----------------------------------------------------------------------------------------

/// The grid content moved one cell right; the first column takes each row's background.
fn shifted(k: &Img, g: Grid) -> Img {
    let mut out = k.clone();
    for y in g.oy..(g.oy + g.rows * g.ch).min(k.h as i64) {
        let row_bg = k.get(g.ox, y).unwrap_or([0; 3]);
        for x in (g.ox..(g.ox + g.cols * g.cw).min(k.w as i64)).rev() {
            let src = if x - g.cw >= g.ox {
                k.get(x - g.cw, y).unwrap_or(row_bg)
            } else {
                row_bg
            };
            out.px[(y * k.w as i64 + x) as usize] = src;
        }
    }
    out
}

/// The default background shown opaque (opacity 1) instead of at `alpha`.
fn opaque(k: &Img, p: &Params) -> Img {
    let expect = composite(p.bg, p.alpha, p.backdrop);
    let mut out = k.clone();
    for q in &mut out.px {
        if diff(*q, expect) <= TOL_COMPOSITE {
            *q = p.bg;
        }
    }
    out
}

/// Every cell one pixel wider (its last column repeated); the window grows to match.
fn wider(k: &Img, g: Grid) -> Img {
    let w = k.w + g.cols as usize;
    let mut px = Vec::with_capacity(w * k.h);
    for y in 0..k.h as i64 {
        for x in 0..w as i64 {
            let src = if x < g.ox {
                x
            } else {
                let (c, u) = ((x - g.ox) / (g.cw + 1), (x - g.ox) % (g.cw + 1));
                if c < g.cols {
                    g.ox + c * g.cw + u.min(g.cw - 1)
                } else {
                    x - g.cols
                }
            };
            px.push(k.get(src, y).unwrap_or([0; 3]));
        }
    }
    Img {
        w,
        h: k.h,
        px,
        alpha: None,
    }
}

fn self_check(k: &Img, kt: Option<&[Vec<char>]>, p: &Params) -> bool {
    // the thresholds are checked, not the theme: the default background is what kitty shows
    let mut own = p.clone();
    if let Some((seen, ..)) = padding(
        k,
        p.grid,
        composite(p.bg, p.alpha, p.backdrop),
        (WINDOW_CORNER * p.scale, p.chrome_top),
    ) {
        own.bg = hex(&solve(seen, p).0).unwrap_or(p.bg);
        println!(
            "self-check: kitty's default background {} (from its padding {})",
            hexs(own.bg),
            hexs(seen)
        );
    }
    let p = &own;
    let mut all = true;
    let mut case = |name: &str, g: Img, want_pass: bool, which: &dyn Fn(&Report) -> bool| {
        let r = compare(k, &g, None, kt, kt, p);
        let pass = which(&r);
        let good = pass == want_pass;
        all &= good;
        println!(
            "self-check {}: {name}: {} (expected to {})",
            if good { "ok  " } else { "FAIL" },
            if pass { "passes" } else { "fails" },
            if want_pass { "pass" } else { "fail" }
        );
        if !good {
            print!("{}", r.log);
        }
    };
    case("kitty against itself", k.clone(), true, &|r| r.ok());
    case("shifted by one cell → (b) cells", shifted(k, p.grid), false, &|r| {
        r.cells
    });
    case("opaque background → (c) transparency", opaque(k, p), false, &|r| {
        r.transparency
    });
    case("cells 1 px wider → (a) geometry", wider(k, p.grid), false, &|r| {
        r.geometry
    });
    all
}

// --- command line --------------------------------------------------------------------------------------

struct Opts(HashMap<String, String>);

impl Opts {
    fn parse(args: &[String]) -> Result<Opts, String> {
        let mut m = HashMap::new();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let k = a.strip_prefix("--").ok_or(format!("unexpected argument {a}"))?;
            let v = it.next().ok_or(format!("--{k} needs a value"))?;
            m.insert(k.to_string(), v.clone());
        }
        Ok(Opts(m))
    }
    fn get(&self, k: &str) -> Result<&str, String> {
        self.0.get(k).map(String::as_str).ok_or(format!("missing --{k}"))
    }
    fn opt(&self, k: &str) -> Option<&str> {
        self.0.get(k).map(String::as_str)
    }
    fn num(&self, k: &str) -> Result<i64, String> {
        self.get(k)?.parse().map_err(|_| format!("--{k}: not a number"))
    }
    fn pair(&self, k: &str) -> Result<(i64, i64), String> {
        let v = self.get(k)?;
        let (a, b) = v.split_once(',').ok_or(format!("--{k}: expected A,B"))?;
        Ok((
            a.parse().map_err(|_| format!("--{k}: not a number"))?,
            b.parse().map_err(|_| format!("--{k}: not a number"))?,
        ))
    }
    fn params(&self) -> Result<Params, String> {
        let (ox, oy) = self.pair("origin")?;
        let (cw, ch) = self.pair("cell")?;
        Ok(Params {
            grid: Grid {
                ox,
                oy,
                cw,
                ch,
                cols: self.num("cols")?,
                rows: self.num("rows")?,
            },
            gui_grid: self.opt("gui-grid").map(|_| self.pair("gui-grid")).transpose()?,
            images: self.opt("images").map(image_cells).transpose()?,
            chrome_top: self.opt("chrome-top").map_or(Ok(0), |_| self.num("chrome-top"))?,
            pad: self.num("pad")?,
            scale: self.num("scale")?,
            backdrop: hex(self.get("backdrop")?)?,
            alpha: self.get("alpha")?.parse().map_err(|_| "--alpha: not a number")?,
            bg: hex(self.get("bg")?)?,
        })
    }
}

/// A macOS window capture's title bar: the rows above the content, which starts where the middle
/// column takes the opacity of the content's padding (the left column halfway down); the title bar is
/// opaque, its separator line, drawn over the content's first row, neither. Returns (opaque rows,
/// separator rows, mode colour of the opaque middle half).
fn title_bar(img: &Img) -> Result<(usize, usize, Rgb), String> {
    let alpha = img
        .alpha
        .as_ref()
        .ok_or("the window capture has no alpha: is the window translucent?")?;
    let at = |x: usize, y: usize| alpha[y * img.w + x];
    let content = at(2, img.h / 2);
    if content == 255 {
        return Err("the content is opaque: the window shows no windowOpacity".into());
    }
    let x = img.w / 2;
    let h = (0..img.h)
        .find(|&y| at(x, y) == content)
        .ok_or("no row with the content's opacity")?;
    let opaque = (0..h).take_while(|&y| at(x, y) == 255).count();
    let (x0, x1) = (img.w / 4, img.w * 3 / 4);
    let colour = mode(
        (0..opaque)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .map(|(x, y)| img.px[y * img.w + x]),
    );
    Ok((opaque, h - opaque, colour))
}

/// The content below a title bar `top` rows tall, composited over `backdrop` as the desktop would.
fn flatten(img: &Img, top: usize, backdrop: Rgb) -> Vec<Rgb> {
    let alpha = img.alpha.as_deref();
    (top * img.w..img.w * img.h)
        .map(|i| composite(img.px[i], alpha.map_or(1.0, |a| f64::from(a[i]) / 255.0), backdrop))
        .collect()
}

fn run(args: &[String]) -> Result<bool, String> {
    match args.first().map(String::as_str) {
        Some("window") => {
            let [_, img, out, backdrop] = args else {
                return Err("usage: parity window IMAGE OUT BACKDROP".into());
            };
            let img = read_png(Path::new(img))?;
            let (top, chrome, colour) = title_bar(&img)?;
            write_png(Path::new(out), img.w, img.h - top, &flatten(&img, top, hex(backdrop)?))?;
            println!("{top} {chrome} {}", hexs(colour).trim_start_matches('#'));
            Ok(true)
        }
        Some("calibrate") => {
            let [_, img, cols, rows, fg] = args else {
                return Err("usage: parity calibrate IMAGE COLS ROWS FG".into());
            };
            let n = |s: &String| s.parse::<i64>().map_err(|_| format!("not a number: {s}"));
            let g = calibrate(&read_png(Path::new(img))?, n(cols)?, n(rows)?, hex(fg)?)?;
            println!("{} {} {} {}", g.ox, g.oy, g.cw, g.ch);
            Ok(true)
        }
        Some("compare") => {
            let o = Opts::parse(&args[1..])?;
            let p = o.params()?;
            let k = read_png(Path::new(o.get("kitty")?))?;
            let g = read_png(Path::new(o.get("gui")?))?;
            let shot = o.opt("shot").map(|s| read_png(Path::new(s))).transpose()?;
            let kt = o.opt("kitty-text").map(|t| text_rows(Path::new(t))).transpose()?;
            let gt = o.opt("gui-text").map(|t| text_rows(Path::new(t))).transpose()?;
            let r = compare(&k, &g, shot.as_ref(), kt.as_deref(), gt.as_deref(), &p);
            let name = o.get("name")?;
            print!("{}", r.log);
            if !r.ok() {
                let out = PathBuf::from(o.get("out")?);
                artifacts(&k, &g, &r, &p, &out, name)?;
                println!(
                    "parity {name}: FAILED; see {0}/{name}-diff.png, {0}/{name}-heatmap.png (red: glyph shape, magenta: background, \
                     yellow: text colour, orange: graph) and {0}/{name}-cells.txt",
                    out.display()
                );
            } else {
                println!("parity {name}: passed");
            }
            Ok(r.ok())
        }
        Some("self-check") => {
            let o = Opts::parse(&args[1..])?;
            let p = o.params()?;
            let k = read_png(Path::new(o.get("kitty")?))?;
            let kt = o.opt("kitty-text").map(|t| text_rows(Path::new(t))).transpose()?;
            Ok(self_check(&k, kt.as_deref(), &p))
        }
        _ => Err("usage: parity calibrate|compare|self-check …".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("parity: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_of_the_kitty_background() {
        assert_eq!(composite([0x12, 0x07, 0x01], 0.85, [0, 255, 0]), [15, 44, 1]);
    }

    #[test]
    fn calibration_finds_the_grid() {
        let (w, h) = (40, 30);
        let mut px = vec![[0u8; 3]; w * h];
        let fg = [0xe8, 0x9b, 0x64];
        let mut fill = |x0: usize, y0: usize| {
            for y in y0..y0 + 5 {
                for x in x0..x0 + 3 {
                    px[y * w + x] = fg;
                }
            }
        };
        fill(2, 2);
        fill(2 + 9 * 3, 2 + 4 * 5);
        let g = calibrate(&Img { w, h, px, alpha: None }, 10, 5, fg).unwrap();
        assert_eq!((g.ox, g.oy, g.cw, g.ch), (2, 2, 3, 5));
    }
}
