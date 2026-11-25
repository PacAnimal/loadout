//! The page contract. Each page owns its state, registers its bindings and draws into the body area.

use loadout_core::processes::ProcKey;
use loadout_core::raw::ProcessAction;
use loadout_core::{Frame as EngineFrame, History};
use loadout_kitty::{Caps, KeyEvent, MouseEvent, MouseKind};
use ratatui::Frame;
use ratatui::layout::Rect;

use crate::frontend::{Effect, Overlay};
use crate::gfx::{GraphView, Slots};
use crate::keymap::Binding;
use crate::settings::Settings;
use crate::theme::Theme;

/// Everything a page may read while drawing.
pub struct Ctx<'a> {
    /// newest engine frame; `None` before the first sample
    pub frame: Option<&'a EngineFrame>,
    pub history: &'a History,
    pub theme: &'a Theme,
    /// register pixel graphics here (graph and meter widgets do it themselves)
    pub slots: &'a mut Slots,
    pub settings: &'a Settings,
    pub caps: &'a Caps,
    /// graph clock state for every graph in this draw
    pub view: GraphView,
    /// bloom multiplier from `visualBloomLevel`
    pub bloom: f32,
    /// current filter text of this page (`/`, Ctrl+F); empty when none
    pub filter: &'a str,
    /// whether the page has keyboard focus (no overlay is open)
    pub focused: bool,
    /// monotonic time of this draw (the engine clock's timebase), for animations
    pub now_ns: u64,
    /// live odometers of counting readouts (meters, rates), stepped once per draw
    pub gauges: &'a mut crate::odometer::Gauges,
    /// whether the window system blurs behind the window (`windowBlur`); `None` outside the GUI
    pub window_blur: Option<bool>,
}

/// Input routed to a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageEvent {
    /// a page binding (`Action::Page(name)`) fired, from a key or the palette
    Action(&'static str),
    /// a key press no binding claimed
    Key(KeyEvent),
    /// mouse inside the body area; absolute cell coordinates
    Mouse(MouseEvent),
}

/// What a page should select after a navigation lands on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// a process row (Processes page)
    Process(ProcKey),
    /// a device id (Performance page): `cpu`, `memory`, `disk`, `network`
    Device(String),
}

/// A request to switch page, optionally selecting something there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Navigation {
    /// page slug or alias (see `pages::index_for_slug`)
    pub slug: &'static str,
    pub target: Option<Target>,
}

/// What a page may change while handling an event.
pub struct EventCtx<'a> {
    pub frame: Option<&'a EngineFrame>,
    /// edits are applied live and saved by the app after the event
    pub settings: &'a mut Settings,
    pub filter: &'a str,
    /// set by [`EventCtx::navigate`]; the app switches page after the event
    pub navigation: Option<Navigation>,
    /// status-bar notice shown after the event
    pub notice: Option<String>,
    /// queued by [`EventCtx::process_action`]; the app sends them to the engine and shows the result
    pub process_actions: Vec<(ProcKey, ProcessAction)>,
    /// effects (e.g. a clipboard copy) the front end carries out after the event
    pub effects: Vec<Effect>,
}

impl<'a> EventCtx<'a> {
    pub fn new(frame: Option<&'a EngineFrame>, settings: &'a mut Settings, filter: &'a str) -> Self {
        Self {
            frame,
            settings,
            filter,
            navigation: None,
            notice: None,
            process_actions: Vec::new(),
            effects: Vec::new(),
        }
    }

    /// Queues a process action for the engine; its result becomes the status-bar notice. The
    /// provider re-checks `key` against the live start time.
    pub fn process_action(&mut self, key: ProcKey, action: ProcessAction) {
        self.process_actions.push((key, action));
    }

    /// Asks the app to open page `slug` and hand it `target` via [`Page::reveal`].
    pub fn navigate(&mut self, slug: &'static str, target: Option<Target>) {
        self.navigation = Some(Navigation { slug, target });
    }
}

pub trait Page {
    fn title(&self) -> &'static str;
    /// stable id; also the `--page` slug and the binding context
    fn slug(&self) -> &'static str;
    /// page bindings, `context: Context::Page(self.slug())`
    fn bindings(&self) -> Vec<Binding> {
        Vec::new()
    }
    /// returns true when the page changed and wants a redraw
    fn on_event(&mut self, _event: &PageEvent, _ctx: &mut EventCtx) -> bool {
        false
    }
    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &mut Ctx);
    /// selects `target` after another page navigated here; returns true when it was found
    fn reveal(&mut self, _target: &Target) -> bool {
        false
    }
    /// what is selected now, as a target another page could navigate to
    fn selected_target(&self, _settings: &crate::settings::Settings) -> Option<Target> {
        None
    }
    /// drawn by the front end after the draw (e.g. sized text over cells left `Skip`)
    fn overlays(&self) -> Vec<Overlay> {
        Vec::new()
    }
    /// the last draw left an animation running (a fading glow, a counting readout): redraw soon
    fn animating(&self) -> bool {
        false
    }
}

/// A scrollable, selectable row list: keyboard, wheel and click handling for page tables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListNav {
    pub selected: usize,
    pub offset: usize,
    /// rows area of the last draw (cells), for hit-testing clicks
    pub area: Rect,
}

impl ListNav {
    /// Clamps selection and scrolls it into view for `len` rows in `area`.
    pub fn layout(&mut self, len: usize, area: Rect) {
        self.area = area;
        let h = usize::from(area.height).max(1);
        self.selected = self.selected.min(len.saturating_sub(1));
        if self.selected < self.offset {
            self.offset = self.selected;
        } else if self.selected >= self.offset + h {
            self.offset = self.selected + 1 - h;
        }
        self.offset = self.offset.min(len.saturating_sub(h));
    }

    pub fn move_by(&mut self, delta: isize, len: usize) {
        if len == 0 {
            self.selected = 0;
            return;
        }
        self.selected = self.selected.saturating_add_signed(delta).min(len - 1);
    }

    /// Wheel scrolls the view by 3 rows; a left click selects. Returns true when it changed.
    pub fn on_mouse(&mut self, m: &MouseEvent, len: usize) -> bool {
        let inside = m.col >= self.area.x
            && m.col < self.area.x + self.area.width
            && m.row >= self.area.y
            && m.row < self.area.y + self.area.height;
        if !inside {
            return false;
        }
        let h = usize::from(self.area.height).max(1);
        match m.kind {
            MouseKind::ScrollDown => {
                self.offset = (self.offset + 3).min(len.saturating_sub(h));
                self.selected = self.selected.max(self.offset).min(self.offset + h - 1);
                self.selected = self.selected.min(len.saturating_sub(1));
                true
            }
            MouseKind::ScrollUp => {
                self.offset = self.offset.saturating_sub(3);
                self.selected = self.selected.clamp(self.offset, self.offset + h - 1);
                true
            }
            MouseKind::Down => {
                let i = self.offset + usize::from(m.row - self.area.y);
                if i < len {
                    self.selected = i;
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Row index under a cell, if any.
    pub fn row_at(&self, col: u16, row: u16, len: usize) -> Option<usize> {
        let a = self.area;
        if col < a.x || col >= a.x + a.width || row < a.y || row >= a.y + a.height {
            return None;
        }
        let i = self.offset + usize::from(row - a.y);
        (i < len).then_some(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loadout_kitty::{Modifiers, MouseButton};

    fn mouse(kind: MouseKind, col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            button: MouseButton::Left,
            x: u32::from(col),
            y: u32::from(row),
            pixel: false,
            col,
            row,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn list_nav_scrolls_selection_into_view() {
        let mut n = ListNav::default();
        let area = Rect::new(0, 10, 20, 5);
        n.layout(100, area);
        n.move_by(7, 100);
        n.layout(100, area);
        assert_eq!((n.selected, n.offset), (7, 3));
        n.move_by(-100, 100);
        n.layout(100, area);
        assert_eq!((n.selected, n.offset), (0, 0));
        n.move_by(1000, 100);
        n.layout(100, area);
        assert_eq!((n.selected, n.offset), (99, 95));
    }

    #[test]
    fn list_nav_mouse() {
        let mut n = ListNav::default();
        n.layout(20, Rect::new(0, 10, 20, 5));
        assert!(n.on_mouse(&mouse(MouseKind::Down, 2, 12), 20));
        assert_eq!(n.selected, 2);
        assert!(n.on_mouse(&mouse(MouseKind::ScrollDown, 2, 12), 20));
        assert_eq!((n.offset, n.selected), (3, 3));
        assert!(!n.on_mouse(&mouse(MouseKind::Down, 2, 2), 20));
        assert_eq!(n.row_at(1, 14, 20), Some(7));
        assert_eq!(n.row_at(1, 15, 20), None);
    }
}
