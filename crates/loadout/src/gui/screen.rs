//! One window's worth of drawing, without a window: the ratatui grid, slot rasters and the canvas.
//! The event loop and the golden tests both draw through [`Screen`].

use std::convert::Infallible;

use loadout_core::History;
use loadout_kitty::Caps;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::font::{CellMetrics, Fonts};
use super::gpu::Renderer;
use super::paint::{Canvas, Look, alpha_of, frame_ops, paint};
use crate::app::App;
use crate::frontend::Overlay;
use crate::gfx::Rasters;

/// What the GUI can do, in the terms pages ask about: pixel images, sized text, links, pointer
/// shapes and a clipboard, with the cell size known. The base background is the window's own, so
/// it counts as the "default" background (`default_bg` set) and cells left at `Reset` show images.
pub fn caps(m: &CellMetrics, window_px: (u32, u32), bg: [u8; 3]) -> Caps {
    let clamp = |v: u32| u16::try_from(v).unwrap_or(u16::MAX);
    Caps {
        kitty_graphics: true,
        text_sizing: true,
        text_width: true,
        sgr_pixel_mouse: true,
        truecolor: true,
        hyperlinks: true,
        clipboard_osc52: true,
        pointer_shapes: true,
        cell_px: Some(m.cell()),
        window_px: Some((clamp(window_px.0), clamp(window_px.1))),
        default_bg: Some(bg),
        answered: true,
        ..Caps::default()
    }
}

fn never<T>(e: Infallible) -> T {
    match e {}
}

pub struct Screen {
    pub fonts: Fonts,
    pub metrics: CellMetrics,
    /// the CPU painter's frame; on the GPU path it stays empty (the frame lives on the GPU)
    pub canvas: Canvas,
    /// draws on the GPU instead of into `canvas`
    gpu: Option<Renderer>,
    /// size in device px
    px: (u32, u32),
    terminal: Terminal<TestBackend>,
    rasters: Rasters,
    /// the last drawn grid
    buffer: Buffer,
    /// overlays of the last paint, and whether the canvas must be painted afresh (new size)
    overlays: Vec<Overlay>,
    stale: bool,
    /// the terminal defaults and opacity of the last draw
    look: Look,
}

impl Screen {
    /// A screen of `px` device px at `scale`.
    pub fn new(fonts: Fonts, scale: f64, px: (u32, u32)) -> Self {
        let metrics = fonts.metrics(scale).placed(px);
        let (cols, rows) = grid(&metrics, px);
        let terminal = Terminal::new(TestBackend::new(cols, rows)).unwrap_or_else(never);
        Self {
            fonts,
            metrics,
            canvas: Canvas::new(px.0, px.1),
            gpu: None,
            px,
            terminal,
            rasters: Rasters::new(),
            buffer: Buffer::empty(Rect::new(0, 0, cols, rows)),
            overlays: Vec::new(),
            stale: true,
            look: Look::on([0; 3]),
        }
    }

    /// New size or scale; returns the grid in cells.
    pub fn set_size(&mut self, scale: f64, px: (u32, u32)) -> (u16, u16) {
        self.metrics = self.fonts.metrics(scale).placed(px);
        let (cols, rows) = grid(&self.metrics, px);
        self.px = px;
        if self.gpu.is_none() {
            self.canvas.resize(px.0, px.1);
        }
        self.terminal.backend_mut().resize(cols, rows);
        self.terminal.resize(Rect::new(0, 0, cols, rows)).unwrap_or_else(never);
        self.stale = true;
        (cols, rows)
    }

    /// Draws on the GPU with `renderer` from now on: graphs show every visible step (the scroll cap
    /// is for terminals and the CPU painter), and [`Screen::canvas`] is no longer painted.
    pub fn use_gpu(&mut self, renderer: Renderer) {
        self.rasters.set_uncapped(true);
        self.canvas = Canvas::new(0, 0);
        self.gpu = Some(renderer);
        self.stale = true;
    }

    pub fn gpu(&mut self) -> Option<&mut Renderer> {
        self.gpu.as_mut()
    }

    /// Back to the CPU painter when the GPU renderer failed (an uncaptured error, a lost device):
    /// returns the reason once, at the switch. The next draw paints the whole frame on the CPU.
    pub fn fall_back_if_failed(&mut self) -> Option<String> {
        let reason = self.gpu.as_ref()?.failure()?;
        self.gpu = None;
        self.rasters.set_uncapped(false);
        self.canvas = Canvas::new(self.px.0, self.px.1);
        self.stale = true;
        Some(reason)
    }

    /// Size in device px.
    pub fn px(&self) -> (u32, u32) {
        self.px
    }

    /// The frame on screen: the canvas, or the GPU's frame read back.
    pub fn frame(&self) -> std::io::Result<Canvas> {
        match &self.gpu {
            Some(r) => r.read_back(),
            None => Ok(self.canvas.clone()),
        }
    }

    pub fn grid(&self) -> (u16, u16) {
        let a = self.terminal.backend().buffer().area;
        (a.width, a.height)
    }

    /// Draws the app and paints it into [`Screen::canvas`]; returns whether anything visible changed
    /// (cells, overlays, graph images or the size). An unchanged frame is not painted again, so the
    /// window need not present it.
    pub fn draw(&mut self, app: &mut App, history: &History) -> bool {
        let done = self.terminal.draw(|f| app.draw(f, history)).unwrap_or_else(never);
        let look = Look {
            fg: app.theme.text_rgb(),
            opacity: alpha_of(app.settings.window_opacity),
            coretext: self.fonts.coretext,
            ..Look::on(app.theme.bg_rgb())
        };
        self.stale |= look != std::mem::replace(&mut self.look, look);
        let cells = *done.buffer != self.buffer;
        if cells {
            self.buffer = done.buffer.clone();
        }
        let images = self.rasters.sync(&app.slots, &app.theme, self.metrics.cell());
        let overlays = app.overlays();
        let changed = std::mem::take(&mut self.stale) || cells || images || overlays != self.overlays;
        if changed {
            self.overlays = overlays;
            self.paint_now();
        }
        changed
    }

    /// A graph holds a visible step for the scroll cap: draw again at the animation frame.
    pub fn needs_sync(&self) -> bool {
        self.rasters.needs_sync()
    }

    /// Paints the last grid again with the app's current slots and overlays.
    pub fn paint(&mut self, app: &App) {
        self.rasters.sync(&app.slots, &app.theme, self.metrics.cell());
        self.overlays = app.overlays();
        self.paint_now();
    }

    fn paint_now(&mut self) {
        let images = self.rasters.images();
        if let Some(gpu) = &mut self.gpu {
            let ops = frame_ops(&self.buffer, &self.overlays, &self.fonts, &self.metrics, self.look);
            gpu.render(self.px, self.look, &images, &ops, &self.metrics);
            return;
        }
        paint(
            &mut self.canvas,
            &self.buffer,
            &self.overlays,
            &images,
            &self.fonts,
            &self.metrics,
            self.look,
        );
    }

    /// The last grid, for tests that need to adjust it before painting.
    pub fn buffer_mut(&mut self) -> &mut Buffer {
        &mut self.buffer
    }

    /// Cell symbols of the last draw, one string per row, trailing spaces trimmed.
    pub fn text_rows(&self) -> Vec<String> {
        screen_text(&self.buffer, &[])
    }

    /// The text a terminal would report for the last draw: the cells with `overlays` written in.
    pub fn screen_rows(&self, overlays: &[Overlay]) -> Vec<String> {
        screen_text(&self.buffer, overlays)
    }
}

/// Screen text of `buf` with `overlays` written over it, one string per row, trailing spaces
/// trimmed. A sized text puts each character in the first of its `scale` columns on its top row and
/// the other columns read as nothing, as kitty's `get-text` reports OSC 66 text; a link's text sits on
/// its cells.
pub fn screen_text(buf: &Buffer, overlays: &[Overlay]) -> Vec<String> {
    let a = buf.area;
    let mut rows: Vec<Vec<String>> = (a.top()..a.bottom())
        .map(|y| {
            (a.left()..a.right())
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    let mut put = |col: usize, row: u16, step: usize, text: &str| {
        let Some(cells) = rows.get_mut(usize::from(row.saturating_sub(a.top()))) else {
            return;
        };
        let start = col.saturating_sub(usize::from(a.left()));
        for (i, c) in text.chars().enumerate() {
            let x = start + i * step;
            if let Some(cell) = cells.get_mut(x) {
                *cell = c.to_string();
            }
            for pad in 1..step {
                if let Some(cell) = cells.get_mut(x + pad) {
                    *cell = String::new();
                }
            }
        }
    };
    for o in overlays {
        match o {
            Overlay::Text {
                col, row, scale, text, ..
            } => put(usize::from(*col), *row, usize::from((*scale).max(1)), text),
            Overlay::Link { col, row, text, .. } => put(usize::from(*col), *row, 1, text),
        }
    }
    rows.into_iter()
        .map(|cells| cells.concat().trim_end().to_string())
        .collect()
}

/// Whole cells in `px`, at least one each way.
fn grid(m: &CellMetrics, px: (u32, u32)) -> (u16, u16) {
    let (c, r) = m.grid(px);
    (c.max(1), r.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_frames_are_not_repainted() {
        let fonts = Fonts::load().unwrap();
        let m = fonts.metrics(1.0);
        let px = (u32::from(m.width) * 100, u32::from(m.height) * 30);
        let mut screen = Screen::new(fonts, 1.0, px);
        let mut app = App::new(crate::settings::Settings::default(), caps(&m, px, [0; 3]), None);
        app.resize(100);
        let history = History::default();
        assert!(screen.draw(&mut app, &history), "the first frame paints");
        assert!(
            !screen.draw(&mut app, &history),
            "the same frame again: nothing to present"
        );
        // a change of text repaints
        app.on_event(loadout_kitty::Event::Key(loadout_kitty::KeyEvent::new(
            loadout_kitty::KeyCode::Char('?'),
            loadout_kitty::Modifiers::NONE,
        )));
        assert!(screen.draw(&mut app, &history), "the help overlay changes the cells");
        assert!(!screen.draw(&mut app, &history));
        // a new size repaints even when the cells would match
        screen.set_size(1.0, px);
        assert!(screen.draw(&mut app, &history), "resized: painted afresh");
        assert!(!screen.draw(&mut app, &history));
    }

    #[test]
    fn grid_follows_size_and_scale() {
        let fonts = Fonts::load().unwrap();
        let m = fonts.metrics(1.0);
        let px = (
            u32::from(m.width) * 100 + 2 * m.pad + 5,
            u32::from(m.height) * 30 + 2 * m.pad + 2,
        );
        let mut s = Screen::new(fonts, 1.0, px);
        assert_eq!(s.terminal.backend().buffer().area, Rect::new(0, 0, 100, 30));
        // the same window at scale 2: twice the device px; kitty's cells there are not exactly
        // twice the 1x cells (17×35 vs 9×16), so the grid differs a little
        let px2 = (px.0 * 2, px.1 * 2);
        let m2 = s.fonts.metrics(2.0);
        let want = m2.grid(px2);
        assert_eq!(s.set_size(2.0, px2), want);
        assert_eq!(s.grid(), want);
        assert_eq!((s.canvas.width, s.canvas.height), px2);
        assert_eq!(s.set_size(1.0, (0, 0)), (1, 1));
    }

    #[test]
    fn screen_text_includes_overlays() {
        use ratatui::style::Style;
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 3));
        buf.set_string(20, 0, "HOST x", Style::new());
        buf.set_string(0, 2, "path: ????", Style::new());
        let overlays = [
            Overlay::Text {
                col: 0,
                row: 0,
                scale: 2,
                text: crate::chrome::WORDMARK.into(),
                style: Style::new(),
            },
            Overlay::Link {
                col: 6,
                row: 2,
                text: "/bin".into(),
                url: "file:///bin".into(),
                style: Style::new(),
            },
            // off the screen: ignored
            Overlay::Text {
                col: 0,
                row: 9,
                scale: 3,
                text: "x".into(),
                style: Style::new(),
            },
        ];
        let rows = screen_text(&buf, &overlays);
        // 7 characters over 14 columns, then 6 blank columns before HOST at column 20
        assert_eq!(rows[0], format!("{}{}HOST x", crate::chrome::WORDMARK, " ".repeat(6)));
        assert_eq!(rows[1], "", "only the top row of sized text carries it");
        assert_eq!(rows[2], "path: /bin");
        assert_eq!(
            screen_text(&buf, &[])[0],
            format!("{}HOST x", " ".repeat(20)).trim_end()
        );
    }

    #[test]
    fn caps_ask_for_the_full_quality_path() {
        let fonts = Fonts::load().unwrap();
        let m = fonts.metrics(2.0);
        let c = caps(&m, (2560, 1600), [1, 2, 3]);
        assert!(c.kitty_graphics && c.text_sizing && c.hyperlinks && c.pointer_shapes && c.clipboard_osc52);
        assert_eq!(c.cell_px, Some(m.cell()));
        assert!(c.use_pixel_mouse());
        let app = App::new(crate::settings::Settings::default(), c, None);
        assert!(app.slots.images);
        assert!(!app.theme.explicit_bg, "the window paints the base itself");
    }
}
