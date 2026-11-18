//! Segmented meter geometry, lit count and VFD segment parameters.

/// Axis-aligned rectangle in px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Grown by `d` on every side (negative shrinks).
    pub fn outset(&self, d: f32) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Orientation {
    /// Segments along the width, first at the left.
    #[default]
    Horizontal,
    /// Segments along the height, filling bottom-up.
    Vertical,
}

/// Ground inset and radius.
pub const GROUND_RADIUS: f32 = 2.0;
pub const GROUND_INSET: f32 = 2.0;
/// Cell inset on each side (gap 1.25 px).
pub const CELL_INSET: f32 = 0.625;
pub const CELL_RADIUS: f32 = 1.0;

/// `n = clamp(trunc(L / 4), 6, 32)`.
pub fn segment_count(long_axis: f32) -> usize {
    let n = if long_axis.is_finite() {
        (long_axis / 4.0).trunc().max(0.0) as usize
    } else {
        0
    };
    n.clamp(6, 32)
}

/// Lit segments: `floor(f·n)` with `f = v/100` clamped to 0–1; missing → 0.
pub fn lit_count(value_pct: Option<f64>, n: usize) -> usize {
    let Some(v) = value_pct.filter(|v| v.is_finite()) else {
        return 0;
    };
    // segment i lit iff v/100 ≥ (i+1)/n, i.e. v·n − 100·(i+1) ≥ 0, evaluated exactly with one fused
    // rounding (the sign of an fma result is exact); no rounding up
    let v = v.clamp(0.0, 100.0);
    let nf = n as f64;
    let lit_at = |k: usize| v.mul_add(nf, -100.0 * k as f64) >= 0.0;
    let mut lit = ((v * nf / 100.0).floor() as usize).min(n);
    while lit > 0 && !lit_at(lit) {
        lit -= 1;
    }
    while lit < n && lit_at(lit + 1) {
        lit += 1;
    }
    lit
}

/// Segment layout of one meter.
#[derive(Debug, Clone, PartialEq)]
pub struct SegmentLayout {
    pub orientation: Orientation,
    pub count: usize,
    pub split: usize,
    pub pitch: f32,
    pub cross: f32,
    /// Cells indexed `[i * split + j]`; i = segment (0 = first), j = sub-column.
    pub cells: Vec<Rect>,
}

impl SegmentLayout {
    /// `rect` is the tile after inset and ground shrink; `split` ≥ 1.
    pub fn new(rect: Rect, orientation: Orientation, split: usize) -> Self {
        let split = split.max(1);
        let (long, cross_len) = match orientation {
            Orientation::Horizontal => (rect.w, rect.h),
            Orientation::Vertical => (rect.h, rect.w),
        };
        let count = segment_count(long);
        let pitch = long / count as f32;
        let cross = cross_len / split as f32;
        let mut cells = Vec::with_capacity(count * split);
        for i in 0..count {
            for j in 0..split {
                let (i, j) = (i as f32, j as f32);
                let cell = match orientation {
                    Orientation::Horizontal => Rect::new(
                        rect.x + i * pitch + CELL_INSET,
                        rect.y + j * cross + CELL_INSET,
                        pitch - 2.0 * CELL_INSET,
                        cross - 2.0 * CELL_INSET,
                    ),
                    Orientation::Vertical => Rect::new(
                        rect.x + j * cross + CELL_INSET,
                        rect.y + rect.h - (i + 1.0) * pitch + CELL_INSET,
                        cross - 2.0 * CELL_INSET,
                        pitch - 2.0 * CELL_INSET,
                    ),
                };
                cells.push(cell);
            }
        }
        Self {
            orientation,
            count,
            split,
            pitch,
            cross,
            cells,
        }
    }

    pub fn cell(&self, i: usize, j: usize) -> Rect {
        self.cells[i * self.split + j]
    }

    /// Layout for the VFD meter painter (in-app meters): the skin count rule,
    /// whole-pitch cells with a [`VFD_GAP`] px gap, no ground.
    pub fn vfd(rect: Rect, orientation: Orientation, split: usize) -> Self {
        let mut l = Self::new(rect, orientation, split);
        let inset = VFD_GAP / 2.0;
        for (k, cell) in l.cells.iter_mut().enumerate() {
            let (i, j) = ((k / l.split) as f32, (k % l.split) as f32);
            *cell = match orientation {
                Orientation::Horizontal => Rect::new(
                    rect.x + i * l.pitch + inset,
                    rect.y + j * l.cross + inset,
                    l.pitch - VFD_GAP,
                    l.cross - VFD_GAP,
                ),
                Orientation::Vertical => Rect::new(
                    rect.x + j * l.cross + inset,
                    rect.y + rect.h - (i + 1.0) * l.pitch + inset,
                    l.cross - VFD_GAP,
                    l.pitch - VFD_GAP,
                ),
            };
        }
        l
    }
}

/// Skin painter halo: cell grown 1 px, radius 2, alpha `min(0.45, glow × 0.22)`.
pub fn skin_halo_alpha(bloom: f32) -> f32 {
    (bloom * 0.22).min(0.45)
}
pub const SKIN_HALO_OUTSET: f32 = 1.0;
pub const SKIN_HALO_RADIUS: f32 = 2.0;

/// gap between VFD segments in px.
pub const VFD_GAP: f32 = 1.0;

/// VFD segment corner radius.
pub const VFD_RADIUS: f32 = 1.5;
/// VFD halo passes, outer first: (outset px, alpha scale).
pub const VFD_HALO_PASSES: [(f32, f32); 3] = [(15.75, 0.32), (9.0, 0.60), (4.5, 1.10)];
/// Gloss gradient stops: (position, alpha factor of a·w).
pub const VFD_GLOSS_STOPS: [(f32, f32); 4] = [(0.0, 0.52), (0.25, 0.12), (0.5, 0.03), (1.0, 0.0)];
pub const VFD_EDGE_WIDTH: f32 = 1.1;
pub const VFD_EDGE_INSET: f32 = 0.6;

/// Halo pass alpha `min(1, a × bloom × scale × colourAlpha)`.
pub fn vfd_halo_alpha(intensity: f32, bloom: f32, scale: f32, color_alpha: f32) -> f32 {
    (intensity * bloom * scale * color_alpha).clamp(0.0, 1.0)
}

/// Phosphor response (rise) and persistence (fall) in s.
pub const PHOSPHOR_RISE_S: f32 = 0.1;
pub const PHOSPHOR_FALL_S: f32 = 0.22;

/// Exponential approach of segment intensity toward `target` over `dt` s; `smooth` false snaps.
pub fn phosphor_step(current: f32, target: f32, dt: f32, smooth: bool) -> f32 {
    if !smooth {
        return target;
    }
    if dt <= 0.0 {
        return current;
    }
    let tau = if target > current {
        PHOSPHOR_RISE_S
    } else {
        PHOSPHOR_FALL_S
    };
    let k = 1.0 - (-dt / tau).exp();
    let next = current + (target - current) * k;
    if (next - target).abs() < 1e-3 { target } else { next }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vfd_cells_use_vfd_gap() {
        let l = SegmentLayout::vfd(Rect::new(0.0, 0.0, 32.0, 8.0), Orientation::Horizontal, 1);
        assert_eq!(l.count, 8);
        assert_eq!(l.cell(0, 0), Rect::new(0.5, 0.5, 3.0, 7.0));
        assert_eq!(l.cell(7, 0).x, 28.5);
        let v = SegmentLayout::vfd(Rect::new(0.0, 0.0, 10.0, 40.0), Orientation::Vertical, 2);
        assert_eq!(v.cell(0, 1), Rect::new(5.5, 36.5, 4.0, 3.0));
    }

    #[test]
    fn segment_count_clamps() {
        assert_eq!(segment_count(10.0), 6);
        assert_eq!(segment_count(0.0), 6);
        assert_eq!(segment_count(32.0), 8);
        assert_eq!(segment_count(35.9), 8);
        assert_eq!(segment_count(500.0), 32);
    }

    #[test]
    fn lit_examples() {
        assert_eq!(lit_count(Some(99.0), 8), 7);
        assert_eq!(lit_count(Some(100.0), 8), 8);
        assert_eq!(lit_count(Some(150.0), 8), 8);
        assert_eq!(lit_count(Some(-5.0), 8), 0);
        assert_eq!(lit_count(None, 8), 0);
        assert_eq!(lit_count(Some(12.5), 8), 1);
        assert_eq!(lit_count(Some(12.4), 8), 0);
        assert_eq!(lit_count(Some(f64::NAN), 8), 0);
        // exact boundaries: decimals whose naive f64 product lands off the integer
        assert_eq!(lit_count(Some(30.0), 10), 3);
        assert_eq!(lit_count(Some(29.0), 100), 29);
        assert_eq!(lit_count(Some(70.0), 10), 7);
        assert_eq!(lit_count(Some(37.5), 8), 3);
        assert_eq!(lit_count(Some(87.5), 8), 7);
        assert_eq!(lit_count(Some(99.999), 8), 7);
        for n in 6..=32usize {
            assert_eq!(lit_count(Some(100.0), n), n);
            assert_eq!(lit_count(Some(0.0), n), 0);
        }
    }

    #[test]
    fn horizontal_cells() {
        let l = SegmentLayout::new(Rect::new(10.0, 20.0, 32.0, 8.0), Orientation::Horizontal, 1);
        assert_eq!(l.count, 8);
        assert_eq!(l.pitch, 4.0);
        assert_eq!(l.cell(0, 0), Rect::new(10.625, 20.625, 2.75, 6.75));
        assert_eq!(l.cell(7, 0).x, 10.0 + 28.0 + 0.625);
    }

    #[test]
    fn vertical_cells_fill_bottom_up_with_split() {
        let l = SegmentLayout::new(Rect::new(0.0, 0.0, 10.0, 40.0), Orientation::Vertical, 2);
        assert_eq!(l.count, 10);
        assert_eq!(l.cross, 5.0);
        assert_eq!(l.cells.len(), 20);
        assert_eq!(l.cell(0, 0), Rect::new(0.625, 36.625, 3.75, 2.75));
        assert_eq!(l.cell(0, 1).x, 5.625);
        assert_eq!(l.cell(9, 0).y, 0.625);
    }

    #[test]
    fn halo_alphas() {
        assert!((skin_halo_alpha(1.0) - 0.22).abs() < 1e-6);
        assert_eq!(skin_halo_alpha(5.0), 0.45);
        assert_eq!(vfd_halo_alpha(1.0, 1.0, 1.1, 1.0), 1.0);
        assert!((vfd_halo_alpha(1.0, 0.6, 0.32, 1.0) - 0.192).abs() < 1e-6);
    }

    #[test]
    fn phosphor_rises_faster_than_it_falls() {
        let up = phosphor_step(0.0, 1.0, 0.05, true);
        let down = 1.0 - phosphor_step(1.0, 0.0, 0.05, true);
        assert!(up > down && up < 1.0);
        assert_eq!(phosphor_step(0.0, 1.0, 0.05, false), 1.0);
        assert_eq!(phosphor_step(0.3, 1.0, 10.0, true), 1.0);
    }
}
