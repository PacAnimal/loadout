//! Ratatui styles derived from the render palette.

use loadout_render::{DisplayTint, Palette, Rgba};
use ratatui::style::{Color, Modifier, Style};

#[derive(Clone, Debug)]
pub struct Theme {
    pub palette: Palette,
    pub tint: DisplayTint,
    /// paint the base background as [`Theme::bg_rgb`] instead of the terminal default
    pub explicit_bg: bool,
}

pub fn color(c: Rgba) -> Color {
    // straight alpha over the base is not needed for text colours; drop alpha
    let [r, g, b, _] = c.with_alpha(1.0).to_rgba8();
    Color::Rgb(r, g, b)
}

impl Default for Theme {
    fn default() -> Self {
        Self::new(DisplayTint::Color)
    }
}

impl Theme {
    /// The default theme under `tint`.
    pub fn new(tint: DisplayTint) -> Self {
        Self::themed(crate::themes::DEFAULT, tint)
    }

    /// Theme `id` (the default when there is none by that id) under `tint`.
    pub fn themed(id: &str, tint: DisplayTint) -> Self {
        Self {
            palette: Palette::from_roles(&crate::themes::registry().get(id).roles).tinted(tint, None),
            tint,
            explicit_bg: false,
        }
    }

    /// The theme and tint `settings` choose.
    pub fn for_settings(settings: &crate::settings::Settings) -> Self {
        Self::themed(&settings.theme, settings.tint())
    }

    /// the default text colour: the terminal's default foreground under the TUI (OSC 10)
    pub fn text_rgb(&self) -> [u8; 3] {
        let [r, g, b, _] = self.palette.text.to_rgba8();
        [r, g, b]
    }

    /// `explicit`: the terminal's default background can't be set (no OSC 11 reply)
    pub fn with_explicit_bg(mut self, explicit: bool) -> Self {
        self.explicit_bg = explicit;
        self
    }

    /// the base background: the terminal default, so kitty's `background_opacity` applies to it
    /// like to the window padding (setup sets the default to [`Theme::bg_rgb`] via OSC 11); the
    /// opaque colour itself where OSC 11 isn't available
    pub fn bg(&self) -> Color {
        self.bg_explicit().map_or(Color::Reset, |[r, g, b]| Color::Rgb(r, g, b))
    }

    /// the base background when it is painted explicitly, `None` when it is the terminal default
    pub fn bg_explicit(&self) -> Option<[u8; 3]> {
        self.explicit_bg.then(|| self.bg_rgb())
    }

    /// bold `fg` text on the base background, for overlays drawn outside ratatui; no bg when the
    /// base is the terminal default
    pub fn bold_on_base(&self, fg: Rgba) -> Style {
        let [r, g, b, _] = fg.to_rgba8();
        let s = Style::new().fg(Color::Rgb(r, g, b)).add_modifier(Modifier::BOLD);
        match self.bg_explicit() {
            Some([r, g, b]) => s.bg(Color::Rgb(r, g, b)),
            None => s,
        }
    }

    /// the panel colour the terminal default background is set to
    pub fn bg_rgb(&self) -> [u8; 3] {
        let [r, g, b, _] = self.palette.shadow.to_rgba8();
        [r, g, b]
    }

    /// whole-screen and panel background
    pub fn panel(&self) -> Style {
        Style::new().bg(self.bg()).fg(color(self.palette.title_light))
    }

    pub fn border(&self) -> Style {
        Style::new().fg(color(self.palette.bracket))
    }

    pub fn title(&self) -> Style {
        Style::new()
            .fg(color(self.palette.title_light))
            .add_modifier(Modifier::BOLD)
    }

    pub fn label(&self) -> Style {
        Style::new().fg(color(self.palette.caption))
    }

    pub fn value(&self) -> Style {
        Style::new().fg(color(self.palette.title_light))
    }

    pub fn highlight(&self) -> Style {
        Style::new()
            .fg(color(self.palette.title_top))
            .add_modifier(Modifier::BOLD)
    }

    pub fn selection(&self) -> Style {
        Style::new()
            .bg(color(self.palette.ramp[1]))
            .fg(color(self.palette.title_top))
    }

    /// A hover tooltip: a quarter of the selection's colour over the base, so it reads as a popup over a
    /// graph and its text stays above 4.5:1 in every tint (the selection itself is mid grey in mono).
    pub fn tooltip(&self) -> Style {
        let [r, g, b, _] = self.palette.ramp[1].with_alpha(1.0).to_rgba8();
        let [br, bg, bb] = self.bg_rgb();
        let mix = |a: u8, b: u8| ((u16::from(a) + 3 * u16::from(b)) / 4) as u8;
        Style::new()
            .bg(Color::Rgb(mix(r, br), mix(g, bg), mix(b, bb)))
            .fg(color(self.palette.title_top))
    }

    pub fn accent(&self) -> Style {
        Style::new().fg(color(self.palette.ramp[4]))
    }

    pub fn warning(&self) -> Style {
        Style::new()
            .fg(color(self.palette.sun_top))
            .add_modifier(Modifier::BOLD)
    }

    pub fn ghost(&self) -> Style {
        Style::new().fg(color(self.palette.ramp[0]))
    }

    /// meter segment i of n along the palette ramp
    pub fn ramp(&self, i: usize, n: usize) -> Color {
        color(self.palette.meter_lit(i, n))
    }

    pub fn series(&self, i: usize) -> Color {
        color(self.palette.series[i % self.palette.series.len()])
    }

    /// a panel block with rounded borders and a retro `[ TITLE ]` title
    pub fn block<'a>(&self, title: &str) -> ratatui::widgets::Block<'a> {
        self.block_with(title, ratatui::widgets::Borders::ALL)
    }

    /// A page's box: no right border, its top and bottom borders run out of the screen's right edge and the page
    /// takes the last column (chrome::split).
    pub fn page_block<'a>(&self, title: &str) -> ratatui::widgets::Block<'a> {
        use ratatui::widgets::Borders;
        self.block_with(title, Borders::TOP | Borders::LEFT | Borders::BOTTOM)
    }

    fn block_with<'a>(&self, title: &str, borders: ratatui::widgets::Borders) -> ratatui::widgets::Block<'a> {
        use ratatui::text::{Line, Span};
        use ratatui::widgets::{Block, BorderType};
        let mut b = Block::new()
            .borders(borders)
            .border_type(BorderType::Rounded)
            .border_style(self.border())
            .style(self.panel());
        if !title.is_empty() {
            b = b.title(Line::from(vec![
                Span::styled("[ ", self.border()),
                Span::styled(title.to_uppercase(), self.title()),
                Span::styled(" ]", self.border()),
            ]));
        }
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phosphor_roles() {
        let t = Theme::default();
        assert_eq!(t.bg_rgb(), [0x1c, 0x08, 0x03]);
        assert_eq!(t.border().fg, Some(Color::Rgb(0x7a, 0x40, 0x20)));
        assert_eq!(t.label().fg, Some(Color::Rgb(0xa0, 0x60, 0x3a)));
        assert_eq!(t.value().fg, Some(Color::Rgb(0xf5, 0xb8, 0x88)));
        assert_eq!(t.highlight().fg, Some(Color::Rgb(0xff, 0xe0, 0xb8)));
        assert_eq!(t.accent().fg, Some(Color::Rgb(0xd2, 0x6a, 0x2a)));
        assert_eq!(t.selection().bg, Some(Color::Rgb(0x7a, 0x2c, 0x10)));
    }

    #[test]
    fn base_background_is_terminal_default() {
        let t = Theme::default();
        assert_eq!(t.bg(), Color::Reset);
        assert_eq!(t.panel().bg, Some(Color::Reset));
        // deliberately different backgrounds stay explicit
        assert!(matches!(t.selection().bg, Some(Color::Rgb(..))));
    }

    #[test]
    fn explicit_background_without_osc11() {
        let t = Theme::default().with_explicit_bg(true);
        assert_eq!(t.bg(), Color::Rgb(0x1c, 0x08, 0x03));
        assert_eq!(t.panel().bg, Some(Color::Rgb(0x1c, 0x08, 0x03)));
        assert_eq!(t.selection().bg, Theme::default().selection().bg);
        assert_eq!(t.bg_explicit(), Some([0x1c, 0x08, 0x03]));
        let fg = t.palette.title_top;
        let bold = Style::new().fg(Color::Rgb(255, 224, 184)).add_modifier(Modifier::BOLD);
        assert_eq!(t.bold_on_base(fg), bold.bg(Color::Rgb(28, 8, 3)));
        let t = t.with_explicit_bg(false);
        assert_eq!(t.bg(), Color::Reset);
        assert_eq!(t.bg_explicit(), None);
        assert_eq!(t.bold_on_base(fg), bold);
    }

    #[test]
    fn tint_changes_accents_not_background() {
        let green = Theme::new(DisplayTint::Green);
        assert_eq!(green.bg_rgb(), Theme::default().bg_rgb());
        assert_ne!(green.accent().fg, Theme::default().accent().fg);
    }
}
