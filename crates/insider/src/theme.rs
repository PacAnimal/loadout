//! Ratatui styles derived from the render palette.

use insider_render::{DisplayTint, Palette, Rgba};
use ratatui::style::{Color, Modifier, Style};

#[derive(Clone, Debug)]
pub struct Theme {
    pub palette: Palette,
    pub tint: DisplayTint,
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
    pub fn new(tint: DisplayTint) -> Self {
        Self {
            palette: Palette::phosphor().tinted(tint, None),
            tint,
        }
    }

    /// the base background: the terminal default, so kitty's `background_opacity` applies to it
    /// like to the window padding. setup sets the default to [`Theme::bg_rgb`] via OSC 11.
    pub fn bg(&self) -> Color {
        Color::Reset
    }

    /// the panel colour the terminal default background is set to
    pub fn bg_rgb(&self) -> [u8; 3] {
        let [r, g, b, _] = self.palette.shadow.to_rgba8();
        [r, g, b]
    }

    /// whole-screen background
    pub fn base(&self) -> Style {
        Style::new().bg(self.bg()).fg(color(self.palette.title_light))
    }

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
        use ratatui::text::{Line, Span};
        use ratatui::widgets::{Block, BorderType, Borders};
        let mut b = Block::new()
            .borders(Borders::ALL)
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
        assert_eq!(t.base().bg, Some(Color::Reset));
        assert_eq!(t.panel().bg, Some(Color::Reset));
        // deliberately different backgrounds stay explicit
        assert!(matches!(t.selection().bg, Some(Color::Rgb(..))));
    }

    #[test]
    fn tint_changes_accents_not_background() {
        let green = Theme::new(DisplayTint::Green);
        assert_eq!(green.bg_rgb(), Theme::default().bg_rgb());
        assert_ne!(green.accent().fg, Theme::default().accent().fg);
    }
}
