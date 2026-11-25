//! The window blur tests' verdict: loadout over the `pattern` example's bands (a 2 px checker beside solid
//! black), captured from the screen once without blur and once with it.
//!
//!   blurcheck compare SHARP.png SHARP-FRAME.png[@DX,DY] BLURRED.png BLURRED-FRAME.png[@DX,DY] [--unblurred]
//!   blurcheck self-check
//!
//! SHARP and BLURRED are screen copies of loadout's window, each with loadout's own frame of that run
//! (LOADOUT_GUI_SHOT, straight RGBA); a copy's pixel (x, y) is its frame's (x + DX, y + DY), so a copy may hold a
//! title bar above the frame (DY < 0) or only a visible part of it (DX, DY > 0). Only blocks where loadout drew
//! nothing opaque count: there the screen is loadout's flat background over what is behind the window.
//! Fine detail (the checker: the luminance spread inside 8 px blocks) must fall to at most [`BLURRED_MAX`] of
//! the sharp copy's; coarse structure (the bands: the spread of 32 px block means) must keep at least
//! [`TRANSLUCENT_MIN`] of it, which an opaque window (a backdrop the system could not draw) loses.
//! --unblurred: where the system cannot blur, the second copy (blur asked for) must look like the first, the
//! window still translucent: both measures at least [`UNBLURRED_MIN`] of the sharp copy's.
//! self-check runs both verdicts on made-up copies, blurred, sharp and opaque: only the blurred one passes the
//! first, only the sharp one the second.

use std::path::Path;
use std::process::ExitCode;

/// Fine detail of the blurred copy, as a share of the sharp copy's: at most this.
const BLURRED_MAX: f64 = 0.35;
/// Coarse structure of the blurred copy, as a share of the sharp copy's: at least this.
const TRANSLUCENT_MIN: f64 = 0.2;
/// The sharp copy must show the pattern at all: fine detail and coarse structure of at least this (luma).
const SHOWS_MIN: f64 = 8.0;
/// `--unblurred`: both measures of the second copy, as a share of the first's: at least this.
const UNBLURRED_MIN: f64 = 0.7;
const BLOCK: usize = 8;
const SUPER: usize = 32;

struct Img {
    w: usize,
    h: usize,
    /// RGBA, alpha 255 where the file has none
    px: Vec<[u8; 4]>,
}

impl Img {
    fn luma(&self, x: usize, y: usize) -> f64 {
        let [r, g, b, _] = self.px[y * self.w + x];
        0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b)
    }
}

fn read_png(path: &Path) -> Result<Img, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut dec = png::Decoder::new(std::io::BufReader::new(file));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().map_err(|e| format!("{}: {e}", path.display()))?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("image too large")?];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    buf.truncate(info.buffer_size());
    let px = match info.color_type {
        png::ColorType::Rgb => buf.chunks(3).map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Rgba => buf.chunks(4).map(|p| [p[0], p[1], p[2], p[3]]).collect(),
        png::ColorType::Grayscale => buf.iter().map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.chunks(2).map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Indexed => return Err(format!("{}: palette not expanded", path.display())),
    };
    Ok(Img {
        w: info.width as usize,
        h: info.height as usize,
        px,
    })
}

/// Fine detail and coarse structure of `cap` over the blocks `canvas` (at `offset`) has no opaque pixel in.
#[derive(Debug)]
struct Stats {
    fine: f64,
    coarse: f64,
    blocks: usize,
}

/// Whether the copy's `size` block at (x0, y0) lies in the frame, which has no opaque pixel there.
fn translucent(canvas: &Img, offset: (i64, i64), x0: usize, y0: usize, size: usize) -> bool {
    let (cx, cy) = (x0 as i64 + offset.0, y0 as i64 + offset.1);
    if cx < 0 || cy < 0 || cx as usize + size > canvas.w || cy as usize + size > canvas.h {
        return false;
    }
    let (cx, cy) = (cx as usize, cy as usize);
    (cy..cy + size).all(|y| (cx..cx + size).all(|x| canvas.px[y * canvas.w + x][3] < 255))
}

fn stats(cap: &Img, canvas: &Img, offset: (i64, i64)) -> Stats {
    let (mut fine, mut blocks) = (0.0, 0);
    for by in (0..cap.h / BLOCK).map(|b| b * BLOCK) {
        for bx in (0..cap.w / BLOCK).map(|b| b * BLOCK) {
            if !translucent(canvas, offset, bx, by, BLOCK) {
                continue;
            }
            let v: Vec<f64> = (by..by + BLOCK)
                .flat_map(|y| (bx..bx + BLOCK).map(move |x| (x, y)))
                .map(|(x, y)| cap.luma(x, y))
                .collect();
            fine += spread(&v);
            blocks += 1;
        }
    }
    let mut means = Vec::new();
    for by in (0..cap.h / SUPER).map(|b| b * SUPER) {
        for bx in (0..cap.w / SUPER).map(|b| b * SUPER) {
            if translucent(canvas, offset, bx, by, SUPER) {
                let sum: f64 = (by..by + SUPER)
                    .flat_map(|y| (bx..bx + SUPER).map(move |x| (x, y)))
                    .map(|(x, y)| cap.luma(x, y))
                    .sum();
                means.push(sum / (SUPER * SUPER) as f64);
            }
        }
    }
    Stats {
        fine: if blocks > 0 { fine / blocks as f64 } else { 0.0 },
        coarse: spread(&means),
        blocks,
    }
}

/// Standard deviation.
fn spread(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let m = v.iter().sum::<f64>() / v.len() as f64;
    (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
}

/// A screen copy and loadout's frame of the same run, with the frame's offset.
struct Run<'a> {
    copy: &'a Img,
    frame: &'a Img,
    offset: (i64, i64),
}

/// What the second copy must show: blurred, or as the first where the system cannot blur.
#[derive(Clone, Copy, PartialEq)]
enum Expect {
    Blurred,
    Unblurred,
}

/// The verdict on a sharp and a blurred copy; Err says what failed.
fn verdict(sharp: Run, blurred: Run, expect: Expect) -> Result<String, String> {
    let s = stats(sharp.copy, sharp.frame, sharp.offset);
    let b = stats(blurred.copy, blurred.frame, blurred.offset);
    let fine = b.fine / s.fine.max(f64::EPSILON);
    let coarse = b.coarse / s.coarse.max(f64::EPSILON);
    let report = format!(
        "{} translucent blocks; fine detail {:.2} sharp, {:.2} blurred ({:.0} %, at most {:.0} %); coarse structure \
         {:.2} sharp, {:.2} blurred ({:.0} %, at least {:.0} %)",
        s.blocks,
        s.fine,
        b.fine,
        fine * 100.0,
        BLURRED_MAX * 100.0,
        s.coarse,
        b.coarse,
        coarse * 100.0,
        TRANSLUCENT_MIN * 100.0
    );
    if s.blocks < 100 || b.blocks < 100 {
        return Err(format!("{report}: too few translucent blocks to judge"));
    }
    if s.fine < SHOWS_MIN || s.coarse < SHOWS_MIN {
        return Err(format!(
            "{report}: the sharp copy does not show the pattern through the window"
        ));
    }
    if expect == Expect::Unblurred {
        if fine < UNBLURRED_MIN || coarse < UNBLURRED_MIN {
            return Err(format!(
                "{report}: the copy changed (blurred or opaque), not as the first at {:.0} % or more",
                UNBLURRED_MIN * 100.0
            ));
        }
        return Ok(format!("{report}; unblurred, as expected"));
    }
    if fine > BLURRED_MAX {
        return Err(format!("{report}: not blurred"));
    }
    if coarse < TRANSLUCENT_MIN {
        return Err(format!("{report}: not translucent (opaque behind the content)"));
    }
    Ok(report)
}

/// Made-up copies: loadout's background at half opacity over the pattern, sharp, box-blurred, or over a solid
/// colour (an opaque window), and a canvas with an opaque text block.
fn self_check() -> Result<(), String> {
    let (w, h) = (640, 384);
    let pattern = |x: usize, y: usize| -> f64 {
        if (x / 128).is_multiple_of(2) && (x / 2 + y / 2).is_multiple_of(2) {
            255.0
        } else {
            0.0
        }
    };
    let blurred_pattern = |x: usize, y: usize| -> f64 {
        let r = 12usize;
        let (x0, x1, y0, y1) = (
            x.saturating_sub(r),
            (x + r).min(w - 1),
            y.saturating_sub(r),
            (y + r).min(h - 1),
        );
        let n = ((x1 - x0 + 1) * (y1 - y0 + 1)) as f64;
        (y0..=y1)
            .flat_map(|yy| (x0..=x1).map(move |xx| (xx, yy)))
            .map(|(xx, yy)| pattern(xx, yy))
            .sum::<f64>()
            / n
    };
    let bg = 30.0;
    let img = |f: &dyn Fn(usize, usize) -> f64| Img {
        w,
        h,
        px: (0..w * h)
            .map(|i| {
                let v = (0.5 * bg + 0.5 * f(i % w, i / w)).round() as u8;
                [v, v, v, 255]
            })
            .collect(),
    };
    let canvas = Img {
        w,
        h,
        px: (0..w * h)
            .map(|i| {
                if (i % w) < 64 && (i / w) < 64 {
                    [255, 255, 255, 255]
                } else {
                    [30, 30, 30, 128]
                }
            })
            .collect(),
    };
    let sharp = img(&pattern);
    let cases = [
        ("blurred", img(&blurred_pattern), Expect::Blurred, true),
        ("sharp", img(&pattern), Expect::Blurred, false),
        ("opaque", img(&|_, _| 90.0), Expect::Blurred, false),
        ("unblurred blurred", img(&blurred_pattern), Expect::Unblurred, false),
        ("unblurred sharp", img(&pattern), Expect::Unblurred, true),
        ("unblurred opaque", img(&|_, _| 90.0), Expect::Unblurred, false),
    ];
    for (name, copy, expect, pass) in cases {
        let run = |copy| Run {
            copy,
            frame: &canvas,
            offset: (0, 0),
        };
        let v = verdict(run(&sharp), run(&copy), expect);
        println!("self-check {name}: {}", v.as_ref().unwrap_or_else(|e| e));
        if v.is_ok() != pass {
            return Err(format!(
                "self-check: the {name} copy should {}",
                if pass { "pass" } else { "fail" }
            ));
        }
    }
    Ok(())
}

/// A frame argument: PATH or PATH@DX,DY.
fn frame(a: &str) -> Result<(Img, (i64, i64)), String> {
    let (path, offset) = match a.rsplit_once('@') {
        Some((p, o)) => {
            let bad = || format!("{a}: expected PATH@DX,DY");
            let (x, y) = o.split_once(',').ok_or_else(bad)?;
            (p, (x.parse().map_err(|_| bad())?, y.parse().map_err(|_| bad())?))
        }
        None => (a, (0, 0)),
    };
    Ok((read_png(Path::new(path))?, offset))
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("self-check") => self_check(),
        Some("compare") if args.len() == 5 || (args.len() == 6 && args[5] == "--unblurred") => {
            let expect = if args.len() == 6 {
                Expect::Unblurred
            } else {
                Expect::Blurred
            };
            let (sharp, blurred) = (read_png(Path::new(&args[1]))?, read_png(Path::new(&args[3]))?);
            let ((sf, so), (bf, bo)) = (frame(&args[2])?, frame(&args[4])?);
            let report = verdict(
                Run {
                    copy: &sharp,
                    frame: &sf,
                    offset: so,
                },
                Run {
                    copy: &blurred,
                    frame: &bf,
                    offset: bo,
                },
                expect,
            )?;
            println!("{report}");
            Ok(())
        }
        _ => Err(
            "usage: blurcheck compare SHARP.png SHARP-FRAME.png[@DX,DY] BLURRED.png BLURRED-FRAME.png[@DX,DY] [--unblurred] | blurcheck self-check".into(),
        ),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("blurcheck: {e}");
            ExitCode::FAILURE
        }
    }
}
