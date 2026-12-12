//! Colours, palette roles, tint, colour strength and bloom.

/// Straight (non-premultiplied) sRGB colour, channels 0–1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    /// From a `0xRRGGBB` literal, opaque.
    pub const fn hex(rgb: u32) -> Self {
        Self::rgb8(
            ((rgb >> 16) & 0xff) as u8,
            ((rgb >> 8) & 0xff) as u8,
            (rgb & 0xff) as u8,
        )
    }

    pub const fn rgb8(r: u8, g: u8, b: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: 1.0,
        }
    }

    pub fn with_alpha(self, a: f32) -> Self {
        Self {
            a: a.clamp(0.0, 1.0),
            ..self
        }
    }

    /// Channels as 8-bit, rounded.
    pub fn to_rgba8(self) -> [u8; 4] {
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        [q(self.r), q(self.g), q(self.b), q(self.a)]
    }

    pub fn lerp(self, other: Rgba, t: f32) -> Rgba {
        let t = t.clamp(0.0, 1.0);
        let m = |a: f32, b: f32| a + (b - a) * t;
        Rgba::new(
            m(self.r, other.r),
            m(self.g, other.g),
            m(self.b, other.b),
            m(self.a, other.a),
        )
    }

    /// HSL lightness 0–1, as `(max + min) / 2`.
    pub fn lightness(self) -> f32 {
        let max = self.r.max(self.g).max(self.b);
        let min = self.r.min(self.g).min(self.b);
        (max + min) / 2.0
    }

    /// Hue, saturation, value; hue in 0–1.
    pub fn to_hsv(self) -> (f32, f32, f32) {
        let max = self.r.max(self.g).max(self.b);
        let min = self.r.min(self.g).min(self.b);
        let delta = max - min;
        let s = if max > 0.0 { delta / max } else { 0.0 };
        let h = if delta <= 0.0 {
            0.0
        } else if max == self.r {
            ((self.g - self.b) / delta).rem_euclid(6.0) / 6.0
        } else if max == self.g {
            ((self.b - self.r) / delta + 2.0) / 6.0
        } else {
            ((self.r - self.g) / delta + 4.0) / 6.0
        };
        (h, s, max)
    }

    pub fn from_hsv(h: f32, s: f32, v: f32, a: f32) -> Rgba {
        let h6 = h.rem_euclid(1.0) * 6.0;
        let c = v * s;
        let x = c * (1.0 - (h6.rem_euclid(2.0) - 1.0).abs());
        let (r, g, b) = match h6 as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        let m = v - c;
        Rgba::new(r + m, g + m, b + m, a)
    }

    /// Multiplies saturation by `factor` (0 = grey).
    pub fn saturate(self, factor: f32) -> Rgba {
        let (h, s, v) = self.to_hsv();
        Rgba::from_hsv(h, (s * factor.max(0.0)).clamp(0.0, 1.0), v, self.a)
    }
}

/// Display tint setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DisplayTint {
    #[default]
    Color,
    Mono,
    Green,
    Amber,
    Blue,
    Red,
    Purple,
}

impl DisplayTint {
    /// Unknown tokens fall back to `color`.
    pub fn from_token(token: &str) -> Self {
        match token {
            "mono" => Self::Mono,
            "green" => Self::Green,
            "amber" => Self::Amber,
            "blue" => Self::Blue,
            "red" => Self::Red,
            "purple" => Self::Purple,
            _ => Self::Color,
        }
    }

    /// Phosphor / automatic VFD text colour.
    pub fn phosphor(self) -> Rgba {
        match self {
            Self::Color | Self::Blue => Rgba::rgb(0.0, 1.0, 1.0),
            Self::Mono => Rgba::rgb(1.0, 1.0, 1.0),
            Self::Green => Rgba::rgb(0.0, 1.0, 0.0),
            Self::Amber => Rgba::rgb(1.0, 0.65, 0.0),
            Self::Red => Rgba::rgb(1.0, 86.0 / 255.0, 76.0 / 255.0),
            Self::Purple => Rgba::rgb(209.0 / 255.0, 86.0 / 255.0, 1.0),
        }
    }

    /// Tints that force the dark look.
    pub fn forces_dark(self) -> bool {
        matches!(self, Self::Amber | Self::Blue | Self::Red | Self::Purple)
    }

    /// Applies the tint to an accent: single-colour tints replace hue and saturation, keeping value;
    /// mono desaturates; `color` keeps the accent.
    pub fn apply(self, accent: Rgba) -> Rgba {
        match self {
            Self::Color => accent,
            Self::Mono => accent.saturate(0.0),
            _ => {
                let (h, s, _) = self.phosphor().to_hsv();
                let (_, _, v) = accent.to_hsv();
                Rgba::from_hsv(h, s, v, accent.a)
            }
        }
    }
}

/// VFD text colour setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VfdTextColor {
    #[default]
    Automatic,
    Amber,
    Green,
    Blue,
}

impl VfdTextColor {
    pub fn from_token(token: &str) -> Self {
        match token {
            "amber" => Self::Amber,
            "green" => Self::Green,
            "blue" => Self::Blue,
            _ => Self::Automatic,
        }
    }

    /// Resolved text colour; `high_contrast` replaces the tint with `hc_color`.
    pub fn resolve(self, tint: DisplayTint, high_contrast: Option<Rgba>) -> Rgba {
        if let Some(hc) = high_contrast {
            return hc;
        }
        match self {
            Self::Amber => Rgba::rgb(1.0, 0.65, 0.0),
            Self::Green => Rgba::rgb(0.0, 1.0, 0.0),
            Self::Blue => Rgba::rgb(0.0, 1.0, 1.0),
            Self::Automatic => tint.phosphor(),
        }
    }
}

/// Colour strength glow factor from `displaySaturation`.
pub fn saturation_factor(s: Option<f32>) -> f32 {
    let s = s.unwrap_or(1.0);
    if !s.is_finite() || s < 0.0 {
        0.0
    } else if s <= 1.0 {
        s
    } else if s <= 2.0 {
        1.0 + 0.2 * (s - 1.0)
    } else {
        1.2
    }
}

/// Bloom multiplier from `visualBloomLevel`.
pub fn bloom_multiplier(level: f32, light_appearance: bool, display_saturation: Option<f32>) -> f32 {
    let level = if level.is_finite() {
        level.round().clamp(1.0, 11.0)
    } else {
        7.0
    };
    let mut base = (level - 1.0) / 10.0;
    if light_appearance {
        base *= 5.0 / 7.0;
    }
    base * saturation_factor(display_saturation)
}

/// Derived VFD colours for one tint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VfdColors {
    pub lit: Rgba,
    pub glow: Rgba,
    pub edge: Rgba,
    pub ghost: Rgba,
}

/// Brightness cap by hue band.
pub fn cap_brightness(c: Rgba) -> Rgba {
    let (h, s, v) = c.to_hsv();
    if s <= 0.05 || v <= 0.0 {
        return c;
    }
    let cap = if (0.11..0.21).contains(&h) { 0.85 } else { 0.75 };
    let k = v.min(cap) / v;
    Rgba::new(c.r * k, c.g * k, c.b * k, c.a)
}

/// Unlit ghost: 19 % of the lit colour (dark), grey 150/255 (light).
pub fn ghost_color(c: Rgba, light_appearance: bool) -> Rgba {
    if light_appearance {
        let g = 150.0 / 255.0;
        return Rgba::rgb(g, g, g);
    }
    let f = |v: f32| (255.0 * v.clamp(0.0, 1.0)).round() * 0.19 / 255.0;
    Rgba::rgb(f(c.r), f(c.g), f(c.b))
}

impl VfdColors {
    /// The tint itself stands in for `vivid`.
    pub fn from_tint(c: Rgba, light_appearance: bool) -> Self {
        let vivid = c;
        let lit = cap_brightness(c);
        let mix = |a: f32, k: f32, v: f32| a + k * v;
        let glow = Rgba::rgb(mix(0.28, 0.72, lit.r), mix(0.28, 0.72, lit.g), mix(0.28, 0.72, lit.b));
        let edge = Rgba::rgb(
            mix(0.35, 0.65, vivid.r),
            mix(0.35, 0.65, vivid.g),
            mix(0.35, 0.65, vivid.b),
        );
        Self {
            lit,
            glow,
            edge,
            ghost: ghost_color(lit, light_appearance),
        }
    }
}

/// 16-step positional palette for VFD meters.
pub fn vfd_positional(k: usize, n: usize) -> Rgba {
    let n = n.max(1);
    let p = (k as f32 + 0.5) / n as f32;
    let i = (16.0 * p).floor().clamp(0.0, 15.0);
    let t = i / 15.0;
    let a = [48.0, 209.0, 88.0];
    let b = [255.0, 214.0, 10.0];
    let c = [255.0, 69.0, 58.0];
    let lerp = |x: [f32; 3], y: [f32; 3], u: f32| [0, 1, 2].map(|j| x[j] + (y[j] - x[j]) * u);
    let v = if t < 0.6 {
        lerp(a, b, t / 0.6)
    } else if t < 0.85 {
        lerp(b, c, (t - 0.6) * 4.0)
    } else {
        c
    };
    let [r, g, bl] = v.map(|x| x.round().clamp(0.0, 255.0) as u8);
    Rgba::rgb8(r, g, bl)
}

/// Continuous positional ramp of the skin meter painter.
pub fn skin_positional(i: usize, n: usize) -> Rgba {
    let q = (i as f32 + 1.0) / n.max(1) as f32;
    if q <= 0.6 {
        Rgba::rgb(q / 0.6, 1.0, 0.15)
    } else if q <= 1.0 {
        Rgba::rgb(1.0, 1.0 - (q - 0.6) / 0.4, 0.08)
    } else {
        Rgba::rgb(1.0, 0.0, 0.08)
    }
}

/// alpha of the graph / meter image ground, so it reads as a lifted inset over a translucent
/// terminal background instead of an opaque box.
pub const GROUND_ALPHA: f32 = 0.5;

/// A theme's colours by role, as a theme file gives them. The first group is required (a theme
/// file inherits what it leaves out from another theme); each drawing role in the second group is
/// picked from the first when `None` ([`Palette::from_roles`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeRoles {
    pub base: Rgba,
    pub shadow: Rgba,
    pub deep: Rgba,
    pub ramp: [Rgba; 6],
    pub sun_top: Rgba,
    pub sun_bottom: Rgba,
    pub title_top: Rgba,
    pub title_light: Rgba,
    pub title_bottom: Rgba,
    pub glow: Rgba,
    pub ridge: Rgba,
    pub caption: Rgba,
    pub bracket: Rgba,
    pub text: Rgba,

    pub graph_bg: Option<Rgba>,
    pub grid: Option<Rgba>,
    pub frame: Option<Rgba>,
    pub series: Option<[Rgba; 3]>,
    pub series_glow: Option<[Rgba; 3]>,
    pub marker_fill: Option<Rgba>,
    pub marker_outline: Option<Rgba>,
    pub meter_lit_start: Option<Rgba>,
    pub meter_lit_end: Option<Rgba>,
    /// Unlit meter segments; when `None` they follow the lit colour (19 % rule).
    pub meter_ghost: Option<Rgba>,
    pub meter_bg: Option<Rgba>,
}

impl ThemeRoles {
    /// The amber phosphor theme's roles.
    pub fn phosphor() -> Self {
        Self {
            base: Rgba::hex(0x280d05),
            shadow: Rgba::hex(0x1c0803),
            deep: Rgba::hex(0x2a0a03),
            ramp: [
                Rgba::hex(0x5a1e0a),
                Rgba::hex(0x7a2c10),
                Rgba::hex(0x9a3c16),
                Rgba::hex(0xba501c),
                Rgba::hex(0xd26a2a),
                Rgba::hex(0xe8823f),
            ],
            sun_top: Rgba::hex(0xf8cc98),
            sun_bottom: Rgba::hex(0xa8401a),
            title_top: Rgba::hex(0xffe0b8),
            title_light: Rgba::hex(0xf5b888),
            title_bottom: Rgba::hex(0xc8501c),
            glow: Rgba::hex(0xf0a167),
            ridge: Rgba::hex(0xe0905c),
            caption: Rgba::hex(0xa0603a),
            bracket: Rgba::hex(0x7a4020),
            text: Rgba::hex(0xe89b64),
            graph_bg: None,
            grid: None,
            frame: None,
            series: None,
            series_glow: None,
            marker_fill: None,
            marker_outline: None,
            meter_lit_start: None,
            meter_lit_end: None,
            meter_ghost: None,
            meter_bg: None,
        }
    }
}

/// Theme supplied by the caller; every drawing function takes its colours from here.
///
/// The raw theme colours (`base` … `bracket`) are the app theme's roles: the TUI draws panels,
/// titles, captions and borders with them; the drawing roles below default to picks from them.
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    /// Window / page background.
    pub base: Rgba,
    /// Panel boxes.
    pub shadow: Rgba,
    /// Deepest background, e.g. inset wells.
    pub deep: Rgba,
    /// Accent ramp, dark → bright.
    pub ramp: [Rgba; 6],
    /// Highlight gradient top / bottom (e.g. selection bars).
    pub sun_top: Rgba,
    pub sun_bottom: Rgba,
    /// Title text gradient: top, light middle, bottom.
    pub title_top: Rgba,
    pub title_light: Rgba,
    pub title_bottom: Rgba,
    /// Glow colour for text and lines.
    pub glow: Rgba,
    /// Ridge / bevel highlight.
    pub ridge: Rgba,
    /// Labels, grid and axis text.
    pub caption: Rgba,
    /// Borders and brackets.
    pub bracket: Rgba,
    /// Default text: the terminal's default foreground under the TUI, and the window's.
    pub text: Rgba,

    /// Graph background; images paint it at [`GROUND_ALPHA`].
    pub graph_bg: Rgba,
    /// Grid line colour; its alpha is the grid alpha a₀.
    pub grid: Rgba,
    /// Plot frame.
    pub frame: Rgba,
    /// Series line colours (primary, secondary, tertiary).
    pub series: [Rgba; 3],
    /// Glow underlay colours per series.
    pub series_glow: [Rgba; 3],
    /// End-of-line marker fill and outline.
    pub marker_fill: Rgba,
    pub marker_outline: Rgba,
    /// Meter lit ramp, first to last segment.
    pub meter_lit_start: Rgba,
    pub meter_lit_end: Rgba,
    /// Explicit unlit colour, used only when `meter_ghost_override` is set (like a skin's `unlit`);
    /// otherwise the ghost follows the 19 % rule.
    pub meter_ghost: Rgba,
    /// Meter background; images paint it at [`GROUND_ALPHA`].
    pub meter_bg: Rgba,
    /// High-contrast palette: thicker lines, glow off.
    pub high_contrast: bool,
    /// Use `meter_ghost` instead of the derived ghost.
    pub meter_ghost_override: bool,
    /// Display tint this palette was built for (set by [`Palette::tinted`]).
    pub tint: DisplayTint,
}

impl Palette {
    /// The "amber phosphor" theme, the default.
    pub fn phosphor() -> Self {
        Self::from_roles(&ThemeRoles::phosphor())
    }

    /// The palette of a theme: its roles as given, and each drawing role it leaves out picked from
    /// them as the phosphor theme picks it.
    pub fn from_roles(t: &ThemeRoles) -> Self {
        let ramp = t.ramp;
        Self {
            base: t.base,
            shadow: t.shadow,
            deep: t.deep,
            ramp,
            sun_top: t.sun_top,
            sun_bottom: t.sun_bottom,
            title_top: t.title_top,
            title_light: t.title_light,
            title_bottom: t.title_bottom,
            glow: t.glow,
            ridge: t.ridge,
            caption: t.caption,
            bracket: t.bracket,
            text: t.text,
            graph_bg: t.graph_bg.unwrap_or(t.base),
            grid: t.grid.unwrap_or(t.caption.with_alpha(0.22)),
            frame: t.frame.unwrap_or(t.bracket),
            series: t.series.unwrap_or([ramp[4], t.ridge, t.sun_bottom]),
            series_glow: t.series_glow.unwrap_or([t.glow, ramp[2], t.sun_bottom]),
            marker_fill: t.marker_fill.unwrap_or(t.title_top),
            marker_outline: t.marker_outline.unwrap_or(t.shadow),
            meter_lit_start: t.meter_lit_start.unwrap_or(ramp[2]),
            meter_lit_end: t.meter_lit_end.unwrap_or(t.sun_top),
            meter_ghost: t.meter_ghost.unwrap_or(ramp[0].with_alpha(0.35)),
            meter_bg: t.meter_bg.unwrap_or(t.base),
            high_contrast: false,
            meter_ghost_override: t.meter_ghost.is_some(),
            tint: DisplayTint::Color,
        }
    }

    /// Light appearance: background lightness > 127/255, high contrast off and a tint that does
    /// not force the dark look.
    pub fn light_appearance(&self) -> bool {
        self.base.lightness() * 255.0 > 127.0 && !self.high_contrast && !self.tint.forces_dark()
    }

    /// Unlit colour for a segment whose lit colour is `lit`.
    pub fn ghost_for(&self, lit: Rgba) -> Rgba {
        if self.meter_ghost_override {
            self.meter_ghost
        } else {
            ghost_color(lit, self.light_appearance())
        }
    }

    /// Derived VFD colours for a lit colour under this palette's appearance.
    pub fn vfd_colors(&self, lit: Rgba) -> VfdColors {
        let mut v = VfdColors::from_tint(lit, self.light_appearance());
        if self.meter_ghost_override {
            v.ghost = self.meter_ghost;
        }
        v
    }

    /// Applies a display tint and colour strength to every accent role; backgrounds stay.
    pub fn tinted(&self, tint: DisplayTint, display_saturation: Option<f32>) -> Self {
        let strength = display_saturation.unwrap_or(1.0).max(0.0);
        let f = |c: Rgba| tint.apply(c).saturate(strength);
        let mut p = self.clone();
        p.tint = tint;
        for c in p
            .ramp
            .iter_mut()
            .chain(p.series.iter_mut())
            .chain(p.series_glow.iter_mut())
        {
            *c = f(*c);
        }
        for c in [
            &mut p.sun_top,
            &mut p.sun_bottom,
            &mut p.title_top,
            &mut p.title_light,
            &mut p.title_bottom,
            &mut p.glow,
            &mut p.ridge,
            &mut p.caption,
            &mut p.bracket,
            &mut p.text,
            &mut p.grid,
            &mut p.frame,
            &mut p.marker_fill,
            &mut p.meter_lit_start,
            &mut p.meter_lit_end,
            &mut p.meter_ghost,
        ] {
            *c = f(*c);
        }
        p
    }

    /// Meter lit colour for segment i of n along the palette ramp.
    pub fn meter_lit(&self, i: usize, n: usize) -> Rgba {
        let t = if n <= 1 { 1.0 } else { i as f32 / (n - 1) as f32 };
        self.meter_lit_start.lerp(self.meter_lit_end, t)
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::phosphor()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn bloom_levels() {
        assert_eq!(bloom_multiplier(1.0, false, None), 0.0);
        assert!(close(bloom_multiplier(7.0, false, None), 0.6));
        assert!(close(bloom_multiplier(11.0, false, None), 1.0));
        assert!(close(bloom_multiplier(20.0, false, None), 1.0));
        assert!(close(bloom_multiplier(11.0, true, None), 5.0 / 7.0));
        assert!(close(bloom_multiplier(11.0, false, Some(2.0)), 1.2));
        assert!(close(bloom_multiplier(11.0, false, Some(0.5)), 0.5));
    }

    #[test]
    fn saturation_curve() {
        assert_eq!(saturation_factor(Some(-1.0)), 0.0);
        assert!(close(saturation_factor(Some(1.5)), 1.1));
        assert_eq!(saturation_factor(Some(5.0)), 1.2);
        assert_eq!(saturation_factor(None), 1.0);
    }

    #[test]
    fn hex_and_bytes() {
        assert_eq!(Rgba::hex(0x280d05).to_rgba8(), [0x28, 0x0d, 0x05, 255]);
    }

    #[test]
    fn hsv_round_trip() {
        let c = Rgba::hex(0xd26a2a);
        let (h, s, v) = c.to_hsv();
        let d = Rgba::from_hsv(h, s, v, 1.0);
        assert!(close(c.r, d.r) && close(c.g, d.g) && close(c.b, d.b));
    }

    #[test]
    fn ghost_is_19_percent() {
        let g = ghost_color(Rgba::rgb(1.0, 0.0, 0.5), false);
        assert!(close(g.r, 255.0 * 0.19 / 255.0));
        assert!(close(g.b, 128.0 * 0.19 / 255.0));
        assert!(close(ghost_color(Rgba::rgb(1.0, 0.0, 0.0), true).g, 150.0 / 255.0));
    }

    #[test]
    fn brightness_cap() {
        // amber (1, 0.65, 0): hue ≈ 0.108 -> not yellow band -> cap 0.75
        let c = cap_brightness(Rgba::rgb(1.0, 0.65, 0.0));
        assert!(close(c.r, 0.75));
        // yellow hue 1/6 -> cap 0.85
        assert!(close(cap_brightness(Rgba::rgb(1.0, 1.0, 0.0)).r, 0.85));
        // white is not capped (saturation 0)
        assert_eq!(cap_brightness(Rgba::rgb(1.0, 1.0, 1.0)).r, 1.0);
    }

    #[test]
    fn vfd_derived() {
        let v = VfdColors::from_tint(Rgba::rgb(0.0, 1.0, 0.0), false);
        assert!(close(v.lit.g, 0.75));
        assert!(close(v.glow.g, 0.28 + 0.72 * 0.75));
        assert!(close(v.glow.r, 0.28));
        assert!(close(v.edge.r, 0.35));
    }

    #[test]
    fn positional_palette_stops() {
        assert_eq!(vfd_positional(0, 16).to_rgba8(), [48, 209, 88, 255]);
        assert_eq!(vfd_positional(15, 16).to_rgba8(), [255, 69, 58, 255]);
        // i = 9 -> t = 0.6 -> B
        assert_eq!(vfd_positional(9, 16).to_rgba8(), [255, 214, 10, 255]);
        let s = skin_positional(0, 10);
        assert!(close(s.r, 0.1 / 0.6) && s.g == 1.0);
        assert!(close(skin_positional(9, 10).g, 0.0));
    }

    #[test]
    fn light_appearance_resolver() {
        let mut p = Palette::phosphor();
        assert!(!p.light_appearance());
        p.base = Rgba::rgb(0.95, 0.95, 0.95);
        assert!(p.light_appearance());
        p.tint = DisplayTint::Amber;
        assert!(!p.light_appearance());
        p.tint = DisplayTint::Green;
        p.high_contrast = true;
        assert!(!p.light_appearance());
        p.high_contrast = false;
        let lit = Rgba::rgb(1.0, 0.0, 0.0);
        assert!(close(p.ghost_for(lit).g, 150.0 / 255.0));
        assert_eq!(p.vfd_colors(lit).ghost, p.ghost_for(lit));
        p.meter_ghost_override = true;
        assert_eq!(p.ghost_for(lit), p.meter_ghost);
        assert_eq!(p.vfd_colors(lit).ghost, p.meter_ghost);
        // dark default: 19 % rule
        let d = Palette::phosphor();
        assert_eq!(d.ghost_for(lit), ghost_color(lit, false));
        assert!(close(Rgba::rgb(1.0, 0.0, 0.0).lightness(), 0.5));
    }

    #[test]
    fn mono_tint_is_grey() {
        let p = Palette::phosphor().tinted(DisplayTint::Mono, None);
        let c = p.series[0];
        assert!(close(c.r, c.g) && close(c.g, c.b));
        assert_eq!(p.base, Palette::phosphor().base);
    }

    #[test]
    fn text_colour_resolution() {
        assert_eq!(
            VfdTextColor::Automatic.resolve(DisplayTint::Green, None),
            Rgba::rgb(0.0, 1.0, 0.0)
        );
        assert_eq!(
            VfdTextColor::Amber.resolve(DisplayTint::Green, None),
            Rgba::rgb(1.0, 0.65, 0.0)
        );
        let hc = Rgba::rgb(1.0, 1.0, 1.0);
        assert_eq!(VfdTextColor::Amber.resolve(DisplayTint::Green, Some(hc)), hc);
        assert_eq!(DisplayTint::from_token("weird"), DisplayTint::Color);
    }
}
