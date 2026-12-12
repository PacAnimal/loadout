//! App state, input dispatch and the full-screen draw. Pure enough to drive from tests with a
//! `TestBackend`; the engine plumbing lives in [`crate::session`], the terminal loop in `crate::tui`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use loadout_core::processes::ProcKey;
use loadout_core::raw::ProcessAction;
use loadout_core::{Command, DeriveOptions, Frame as EngineFrame, History, State, UpdateSpeed};
use loadout_kitty::term::PointerShape;
use loadout_kitty::{Caps, Event, KeyCode, KeyEvent, MouseButton, MouseEvent, MouseKind};
use loadout_render::{GraphClock, bloom_multiplier, timex};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::chrome::{self, Areas, StatusInfo};
use crate::frontend::{Effect, Overlay as FrontOverlay};
use crate::gfx::{GraphScales, GraphView, Render, Slots};
use crate::keymap::{self, Action, Binding, Chord, Context};
use crate::page::{Ctx, EventCtx, Page, PageEvent};
use crate::palette::CommandPalette;
use crate::settings::{DISPLAY_MODES, Settings, step_speed};
use crate::theme::Theme;

#[derive(Clone, Debug, Default)]
pub enum Overlay {
    #[default]
    None,
    Help {
        scroll: usize,
    },
    Palette(CommandPalette),
    /// editing the current page's filter text
    Filter,
}

/// Mouse position for graph tooltips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hover {
    pub col: u16,
    pub row: u16,
    /// x in device px when the terminal reports pixels
    pub px: Option<u32>,
}

pub struct App {
    pub pages: Vec<Box<dyn Page>>,
    pub current: usize,
    pub bindings: Vec<Binding>,
    pub settings: Settings,
    pub settings_path: Option<PathBuf>,
    pub theme: Theme,
    pub caps: Caps,
    pub frame: Option<EngineFrame>,
    pub clock: GraphClock,
    /// [`GraphView::tail_ease_ns`]; the GUI sets it, the terminal keeps the plain curve (0)
    pub tail_ease_ns: u64,
    pub overlay: Overlay,
    pub filters: HashMap<&'static str, String>,
    pub areas: Areas,
    pub slots: Slots,
    pub hover: Option<Hover>,
    pub dragging_sidebar: bool,
    pub pointer: PointerShape,
    /// area the sized wordmark overlay covers after the draw
    pub wordmark: Option<Rect>,
    /// `p`: sampling paused for this session; never saved, `settings.update_speed` stays the speed to
    /// resume at
    pub paused: bool,
    /// the sampling speed last given to the engine and the graph clock
    speed_sent: UpdateSpeed,
    pub notice: Option<String>,
    /// whether the window system blurs behind the window (`windowBlur`); set by the GUI
    pub window_blur: Option<bool>,
    pub quit: bool,
    /// a kitty in-band resize arrived; the loop re-reads sizes
    pub resize_pending: bool,
    /// terminal width in cells; 0 until the first [`App::resize`]
    pub screen_cols: u16,
    /// last retention sent to the engine
    pub retention_sent: u64,
    /// engine commands produced by input, drained by the loop
    pub commands: Vec<Command>,
    /// process actions queued by pages; the loop sends them via `Engine::process_action`
    pub process_actions: Vec<(ProcKey, ProcessAction)>,
    /// effects (pointer shape, clipboard) produced by input, carried out by the front end
    pub effects: Vec<Effect>,
    /// monotonic time of the next draw (the engine clock); set by the loop
    pub now_ns: u64,
    /// the last draw left a page animation running
    pub animating: bool,
    /// live counting readouts of every page
    pub gauges: crate::odometer::Gauges,
    /// eased value axes of every graph
    pub scales: GraphScales,
}

fn interval_ns(speed: UpdateSpeed) -> u64 {
    loadout_render::graph_interval_ns(speed)
}

pub fn derive_options(s: &Settings) -> DeriveOptions {
    DeriveOptions {
        per_core_cpu: s.per_core_cpu_statistics,
        hide_pid: (!s.show_self_in_reports).then(std::process::id),
        ..DeriveOptions::default()
    }
}

/// the app theme; paints its base bg explicitly when the terminal can't take it via osc 11
fn theme_for(settings: &Settings, caps: &Caps) -> Theme {
    Theme::for_settings(settings).with_explicit_bg(caps.default_bg.is_none())
}

impl App {
    pub fn new(settings: Settings, caps: Caps, start_page: Option<&str>) -> Self {
        let pages = crate::pages::all();
        let mut bindings = keymap::global_bindings();
        for p in &pages {
            bindings.extend(p.bindings());
        }
        let current = start_page
            .and_then(crate::pages::index_for_slug)
            .or_else(|| crate::pages::index_for_slug(&settings.default_page))
            .unwrap_or(0);
        let clock = GraphClock::new(
            interval_ns(settings.update_speed),
            settings.graph_pixels_per_update,
            settings.visual_frame_rate,
        );
        let speed_sent = settings.update_speed;
        Self {
            pages,
            current,
            bindings,
            theme: theme_for(&settings, &caps),
            slots: Slots::new(caps.kitty_graphics, caps.cell_px),
            caps,
            settings,
            settings_path: None,
            frame: None,
            clock,
            tail_ease_ns: 0,
            overlay: Overlay::None,
            filters: HashMap::new(),
            areas: Areas::default(),
            hover: None,
            dragging_sidebar: false,
            pointer: PointerShape::Default,
            wordmark: None,
            paused: false,
            speed_sent,
            notice: None,
            window_blur: None,
            quit: false,
            resize_pending: false,
            screen_cols: 0,
            retention_sent: 0,
            commands: Vec::new(),
            process_actions: Vec::new(),
            effects: Vec::new(),
            now_ns: 0,
            animating: false,
            gauges: crate::odometer::Gauges::new(),
            scales: GraphScales::new(),
        }
    }

    pub fn page(&self) -> &dyn Page {
        self.pages[self.current].as_ref()
    }

    pub fn context(&self) -> Context {
        Context::Page(self.page().slug())
    }

    pub fn filter(&self) -> &str {
        self.filters.get(self.page().slug()).map_or("", String::as_str)
    }

    pub fn sidebar_width(&self) -> u16 {
        self.settings.sidebar_width.unwrap_or(chrome::SIDEBAR_DEFAULT)
    }

    pub fn view(&self) -> GraphView {
        let s = &self.settings;
        GraphView {
            shown_ns: self.clock.shown(),
            ns_per_pixel: self.clock.ns_per_pixel(),
            multiplier: timex::history_multiplier(s.compressed_graph_time, s.graph_history_multiplier),
            smooth: s.smooth_graph_curves,
            tail_ease_ns: self.tail_ease_ns,
            bloom: self.bloom(),
            filled_secondary: false,
            color_keyed: s.color_keyed_graphs,
        }
    }

    pub fn bloom(&self) -> f32 {
        bloom_multiplier(
            self.settings.visual_bloom_level as f32,
            self.theme.palette.light_appearance(),
            None,
        )
    }

    /// History retention for the widest possible graph: the full screen width in graph px.
    pub fn retention_ns(&self) -> u64 {
        let s = &self.settings;
        let width = self.slots.dip_width(self.screen_cols).round() as u32;
        loadout_core::history::required_retention_ns(
            width,
            s.update_speed,
            s.graph_pixels_per_update,
            s.graph_history_multiplier,
            s.compressed_graph_time,
        )
    }

    /// Queues `SetRetention` when the needed retention changed; no-op before the size is known.
    fn update_retention(&mut self) {
        if self.screen_cols == 0 {
            return;
        }
        let want = self.retention_ns();
        if want != self.retention_sent {
            self.retention_sent = want;
            self.commands.push(Command::SetRetention(want));
        }
    }

    /// New terminal size (startup and every resize).
    pub fn resize(&mut self, cols: u16) {
        self.screen_cols = cols;
        self.slots = Slots::new(self.caps.kitty_graphics, self.caps.cell_px);
        self.update_retention();
    }

    /// Accepts a new engine frame; returns true when it needs a redraw.
    pub fn on_frame(&mut self, frame: EngineFrame) -> bool {
        self.clock.on_sample(frame.snapshot.timestamp_ns);
        self.frame = Some(frame);
        true
    }

    /// The speed the engine samples at: paused for the session, else the saved one.
    pub fn speed(&self) -> UpdateSpeed {
        if self.paused {
            UpdateSpeed::Paused
        } else {
            self.settings.update_speed
        }
    }

    /// Gives the engine and the graph clock the current [`App::speed`] when it changed.
    fn sync_speed(&mut self) {
        let speed = self.speed();
        if speed != self.speed_sent {
            self.speed_sent = speed;
            self.commands.push(Command::SetSpeed(speed));
            self.clock.set_interval_ns(interval_ns(speed));
        }
    }

    /// Applies changed settings live, queues engine commands and saves.
    pub fn settings_changed(&mut self, old: &Settings) {
        // a new speed (keys or the Settings page) is a request to sample: it resumes too
        if self.settings.update_speed != old.update_speed {
            self.paused = false;
        }
        self.sync_speed();
        let s = &self.settings;
        if s == old {
            return;
        }
        if s.display_mode != old.display_mode || s.theme != old.theme {
            self.theme = theme_for(s, &self.caps);
        }
        if s.visual_frame_rate != old.visual_frame_rate {
            self.clock.set_fps(s.visual_frame_rate);
        }
        if s.graph_pixels_per_update != old.graph_pixels_per_update {
            self.clock.set_pixels_per_update(s.graph_pixels_per_update);
        }
        if derive_options(s) != derive_options(old) {
            self.commands.push(Command::SetDeriveOptions(derive_options(s)));
        }
        self.update_retention();
        self.save();
    }

    pub fn save(&mut self) {
        if let Some(path) = &self.settings_path
            && let Err(e) = self.settings.save(path)
        {
            self.notice = Some(format!("settings not saved: {e}"));
        }
    }

    pub fn go_page(&mut self, i: usize) {
        if i < self.pages.len() {
            self.current = i;
            if matches!(self.overlay, Overlay::Filter) {
                self.overlay = Overlay::None;
            }
        }
    }

    /// Runs one action. Returns true when a redraw is needed.
    pub fn run_action(&mut self, action: &Action) -> bool {
        let old = self.settings.clone();
        let n = self.pages.len();
        match action {
            Action::NextPage => self.go_page((self.current + 1) % n),
            Action::PrevPage => self.go_page((self.current + n - 1) % n),
            Action::GoPage(i) => self.go_page(*i),
            Action::Filter => self.overlay = Overlay::Filter,
            Action::Refresh => self.commands.push(Command::Refresh),
            // a pause lasts for the session only; the saved speed is untouched, so loadout never
            // starts paused (with no data)
            Action::Pause => self.paused = !self.paused,
            Action::Faster => self.settings.update_speed = step_speed(self.settings.update_speed, true),
            Action::Slower => self.settings.update_speed = step_speed(self.settings.update_speed, false),
            Action::Tint => {
                let i = DISPLAY_MODES
                    .iter()
                    .position(|m| *m == self.settings.display_mode)
                    .unwrap_or(0);
                self.settings.display_mode = DISPLAY_MODES[(i + 1) % DISPLAY_MODES.len()].into();
            }
            Action::Theme => self.settings.theme = crate::settings::step_theme(&self.settings.theme, 1),
            Action::ToggleSidebar => self.settings.sidebar_visible = !self.settings.sidebar_visible,
            Action::ToggleStatusBar => self.settings.status_bar_visible = !self.settings.status_bar_visible,
            Action::Help => {
                self.overlay = match self.overlay {
                    Overlay::Help { .. } => Overlay::None,
                    _ => Overlay::Help { scroll: 0 },
                }
            }
            Action::Palette => self.overlay = Overlay::Palette(CommandPalette::default()),
            Action::CloseOverlay => {
                if matches!(self.overlay, Overlay::None) {
                    return false;
                }
                self.overlay = Overlay::None;
            }
            Action::Quit => self.quit = true,
            Action::Page(name) => {
                self.overlay = Overlay::None;
                return self.page_event(PageEvent::Action(name));
            }
        }
        self.settings_changed(&old);
        true
    }

    fn page_event(&mut self, ev: PageEvent) -> bool {
        let old = self.settings.clone();
        let filter = self.filters.get(self.page().slug()).cloned().unwrap_or_default();
        let mut ctx = EventCtx::new(self.frame.as_ref(), &mut self.settings, &filter);
        let changed = self.pages[self.current].on_event(&ev, &mut ctx);
        let nav = ctx.navigation.take();
        let notice = ctx.notice.take();
        let actions = std::mem::take(&mut ctx.process_actions);
        let effects = std::mem::take(&mut ctx.effects);
        self.settings_changed(&old);
        if notice.is_some() {
            self.notice = notice;
        }
        self.process_actions.extend(actions);
        self.effects.extend(effects);
        if let Some(nav) = nav {
            self.navigate(&nav);
            return true;
        }
        changed
    }

    /// Switches to the page of `nav` and hands it the target. Unknown slugs are ignored.
    pub fn navigate(&mut self, nav: &crate::page::Navigation) {
        if let Some(i) = crate::pages::index_for_slug(nav.slug) {
            self.go_page(i);
            if let Some(t) = &nav.target {
                self.pages[i].reveal(t);
            }
        }
    }

    /// Dispatches one input event. Returns true when a redraw is needed.
    pub fn on_event(&mut self, ev: Event) -> bool {
        match ev {
            Event::Key(k) => self.on_key(k),
            Event::Mouse(m) => self.on_mouse(m),
            Event::Paste(text) => self.on_text(&text),
            Event::Resize {
                cols,
                rows,
                width_px,
                height_px,
            } => {
                if cols > 0 && rows > 0 && width_px > 0 && height_px > 0 {
                    self.caps.cell_px = Some((width_px / cols, height_px / rows));
                }
                self.resize_pending = true;
                true
            }
            Event::Focus(_) | Event::Reply(_) => false,
        }
    }

    fn on_text(&mut self, text: &str) -> bool {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        match &mut self.overlay {
            Overlay::Palette(p) => p.input(&text),
            Overlay::Filter => {
                let slug = self.page().slug();
                self.filters.entry(slug).or_default().push_str(&text);
            }
            _ => return false,
        }
        true
    }

    fn on_key(&mut self, k: KeyEvent) -> bool {
        let Some(chord) = Chord::from_event(&k) else {
            return false;
        };
        self.notice = None;
        let quit_chord = chord == Chord::ctrl_ch('c') || chord == Chord::ctrl_ch('q');
        let ctx = self.context();
        match &mut self.overlay {
            Overlay::Palette(p) => {
                let entries = p.matches(&self.bindings, &ctx);
                match k.code {
                    _ if quit_chord => self.quit = true,
                    KeyCode::Esc => self.overlay = Overlay::None,
                    KeyCode::Up => p.move_by(-1, entries.len()),
                    KeyCode::Down => p.move_by(1, entries.len()),
                    KeyCode::PageUp => p.move_by(-10, entries.len()),
                    KeyCode::PageDown => p.move_by(10, entries.len()),
                    KeyCode::Backspace => p.backspace(),
                    KeyCode::Enter => {
                        let pick = entries.get(p.selected).map(|e| e.action.clone());
                        self.overlay = Overlay::None;
                        if let Some(a) = pick {
                            self.run_action(&a);
                        }
                    }
                    _ if !k.modifiers.ctrl && !k.modifiers.alt => {
                        if let Some(t) = &k.text {
                            p.input(t);
                        }
                    }
                    _ => return false,
                }
                return true;
            }
            Overlay::Help { scroll } => {
                match k.code {
                    _ if quit_chord => self.quit = true,
                    KeyCode::Up => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down => *scroll += 1,
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
                    KeyCode::PageDown => *scroll += 10,
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::F(1) => {
                        self.overlay = Overlay::None
                    }
                    _ => return false,
                }
                return true;
            }
            Overlay::Filter => {
                let slug = self.page().slug();
                match k.code {
                    _ if quit_chord => self.quit = true,
                    KeyCode::Esc => {
                        self.filters.remove(slug);
                        self.overlay = Overlay::None;
                    }
                    KeyCode::Enter => self.overlay = Overlay::None,
                    KeyCode::Backspace => {
                        self.filters.entry(slug).or_default().pop();
                    }
                    KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                        return self.page_event(PageEvent::Key(k));
                    }
                    _ if !k.modifiers.ctrl && !k.modifiers.alt => {
                        if let Some(t) = k.text.clone() {
                            self.filters.entry(slug).or_default().push_str(&t);
                        }
                    }
                    _ => return false,
                }
                return true;
            }
            Overlay::None => {}
        }
        let ctx = self.context();
        if let Some(b) = keymap::lookup(&self.bindings, &ctx, &chord) {
            let action = b.action.clone();
            return self.run_action(&action);
        }
        self.page_event(PageEvent::Key(k))
    }

    /// The pointer left the window: forget the hover (graph tooltip). Returns true when a redraw
    /// is needed.
    pub fn pointer_left(&mut self) -> bool {
        self.hover.take().is_some()
    }

    fn set_pointer(&mut self, shape: PointerShape) {
        if shape != self.pointer {
            self.pointer = shape;
            self.effects.push(Effect::Pointer(shape));
        }
    }

    /// Overlays of the last draw: the sized wordmark, then the current page's.
    pub fn overlays(&self) -> Vec<FrontOverlay> {
        let mut v = Vec::new();
        if let Some(area) = self.wordmark {
            v.push(FrontOverlay::Text {
                col: area.x,
                row: area.y,
                scale: 2,
                text: chrome::WORDMARK.to_string(),
                style: self.theme.bold_on_base(self.theme.palette.title_top),
            });
        }
        v.extend(self.page().overlays());
        v
    }

    fn on_mouse(&mut self, m: MouseEvent) -> bool {
        let n = self.pages.len();
        let side = self.areas.sidebar;
        let handle = chrome::sidebar_handle(side);
        let ctx = self.context();
        if m.kind == MouseKind::Move || m.kind == MouseKind::Drag {
            let shape = if self.dragging_sidebar || handle == Some(m.col) && m.row >= side.y && m.row < side.bottom() {
                PointerShape::EwResize
            } else if chrome::sidebar_hit(side, m.col, m.row, n).is_some() {
                PointerShape::Pointer
            } else if let Overlay::Palette(p) = &self.overlay {
                if p.entry_at(m.col, m.row, &self.bindings, &ctx).is_some() {
                    PointerShape::Pointer
                } else {
                    PointerShape::Default
                }
            } else {
                PointerShape::Default
            };
            self.set_pointer(shape);
        }
        if self.dragging_sidebar {
            match m.kind {
                MouseKind::Drag | MouseKind::Move => {
                    let w = (m.col + 1)
                        .saturating_sub(side.x)
                        .clamp(chrome::SIDEBAR_MIN, chrome::SIDEBAR_MAX);
                    let changed = self.settings.sidebar_width != Some(w);
                    self.settings.sidebar_width = Some(w);
                    return changed;
                }
                MouseKind::Up => {
                    self.dragging_sidebar = false;
                    self.save();
                    return true;
                }
                _ => {}
            }
        }
        match &mut self.overlay {
            Overlay::Palette(p) => {
                match m.kind {
                    MouseKind::Down if m.button == MouseButton::Left => {
                        let hit = p.entry_at(m.col, m.row, &self.bindings, &ctx);
                        self.overlay = Overlay::None;
                        if let Some(e) = hit {
                            self.run_action(&e.action);
                        }
                    }
                    MouseKind::ScrollDown => {
                        let len = p.matches(&self.bindings, &ctx).len();
                        p.move_by(1, len);
                    }
                    MouseKind::ScrollUp => p.move_by(-1, usize::MAX),
                    _ => return false,
                }
                return true;
            }
            Overlay::Help { scroll } => {
                match m.kind {
                    MouseKind::ScrollDown => *scroll += 3,
                    MouseKind::ScrollUp => *scroll = scroll.saturating_sub(3),
                    MouseKind::Down => self.overlay = Overlay::None,
                    _ => return false,
                }
                return true;
            }
            _ => {}
        }
        if m.kind == MouseKind::Down && m.button == MouseButton::Left {
            if handle == Some(m.col) && m.row >= side.y && m.row < side.bottom() {
                self.dragging_sidebar = true;
                return false;
            }
            if let Some(i) = chrome::sidebar_hit(side, m.col, m.row, n) {
                self.go_page(i);
                return true;
            }
        }
        if m.kind == MouseKind::Move {
            let prev = self.hover;
            let over_graph = self
                .slots
                .hit(m.col, m.row)
                .is_some_and(|s| matches!(s.render, Render::Graph(_)));
            self.hover = Some(Hover {
                col: m.col,
                row: m.row,
                px: m.pixel.then_some(m.x),
            });
            let was_graph = prev.is_some_and(|h| {
                self.slots
                    .hit(h.col, h.row)
                    .is_some_and(|s| matches!(s.render, Render::Graph(_)))
            });
            return over_graph || was_graph;
        }
        let b = self.areas.body;
        if m.col >= b.x && m.col < b.right() && m.row >= b.y && m.row < b.bottom() {
            return self.page_event(PageEvent::Mouse(m));
        }
        false
    }

    /// Draws the whole screen; registered image slots end up in `self.slots`.
    pub fn draw(&mut self, f: &mut Frame, history: &History) {
        let screen = f.area();
        let theme = self.theme.clone();
        f.render_widget(Block::new().style(theme.panel()), screen);
        let sidebar = self.settings.sidebar_visible.then(|| self.sidebar_width());
        let mark_end = chrome::wordmark_end(self.caps.text_sizing);
        self.areas = chrome::split(screen, sidebar, self.settings.status_bar_visible, mark_end);
        let a = self.areas;
        self.wordmark = chrome::draw_header(
            f,
            a.header,
            self.frame.as_ref(),
            self.caps.text_sizing,
            self.settings.uptime_visible,
            &theme,
        );
        let titles: Vec<&str> = self.pages.iter().map(|p| p.title()).collect();
        chrome::draw_sidebar(f, a.sidebar, &titles, self.current, &theme);

        let mut slots = Slots::new(self.caps.kitty_graphics, self.caps.cell_px);
        let filtering = matches!(self.overlay, Overlay::Filter);
        let filter = self.filter().to_string();
        let show_filter = filtering || !filter.is_empty();
        let body = if show_filter && a.body.height > 1 {
            Rect {
                height: a.body.height - 1,
                ..a.body
            }
        } else {
            a.body
        };
        let view = self.view();
        let bloom = self.bloom();
        let focused = matches!(self.overlay, Overlay::None | Overlay::Filter);
        // never behind the newest sample, so a glow started on it is not seen from the past
        let now_ns = self
            .now_ns
            .max(self.frame.as_ref().map_or(0, |fr| fr.snapshot.timestamp_ns));
        self.gauges.begin_frame(now_ns);
        slots.scales = std::mem::take(&mut self.scales);
        slots.step_interval = self.settings.graph_scroll.step_interval();
        slots.scales.begin_frame(now_ns);
        {
            let mut ctx = Ctx {
                frame: self.frame.as_ref(),
                history,
                theme: &theme,
                slots: &mut slots,
                settings: &self.settings,
                caps: &self.caps,
                view,
                bloom,
                filter: &filter,
                focused,
                now_ns,
                gauges: &mut self.gauges,
                window_blur: self.window_blur,
            };
            self.pages[self.current].draw(f, body, &mut ctx);
        }
        chrome::draw_base_line(f, body, screen, &theme);
        if show_filter && a.body.height > 1 {
            let row = Rect {
                y: a.body.bottom() - 1,
                height: 1,
                ..a.body
            };
            let cursor = if filtering { "▏" } else { "" };
            let line = Line::from(vec![
                Span::styled(" FILTER ", theme.selection()),
                Span::styled(format!(" {filter}"), theme.highlight()),
                Span::styled(cursor, theme.accent()),
            ]);
            f.render_widget(Paragraph::new(line).style(theme.panel()), row);
        }
        let info = StatusInfo {
            frame: self.frame.as_ref(),
            speed: self.settings.update_speed,
            paused: self.paused,
            uptime_visible: self.settings.uptime_visible,
        };
        chrome::draw_status(f, a.status, &info, &mut self.gauges, &theme);
        // lines of the chrome and the page that meet get their junction glyphs; overlays (notice,
        // tooltip, help, palette) float over them and are drawn after
        crate::junctions::join_lines(f.buffer_mut(), screen);
        self.gauges.end_frame();
        slots.scales.end_frame();
        self.scales = std::mem::take(&mut slots.scales);
        self.animating = self.pages[self.current].animating() || self.gauges.is_moving() || self.scales.is_moving();
        if let Some(n) = &self.notice
            && a.status.height > 0
        {
            let w = (n.chars().count() as u16 + 2).min(a.status.width);
            let r = Rect {
                x: a.status.right() - w,
                width: w,
                ..a.status
            };
            f.render_widget(Paragraph::new(Span::styled(format!(" {n} "), theme.warning())), r);
        }
        if matches!(self.overlay, Overlay::None) {
            self.draw_tooltip(f, &slots, &theme);
        }
        let has_graph = slots.items.iter().any(|s| matches!(s.render, Render::Graph(_)));
        self.clock.set_visible(has_graph);
        match &mut self.overlay {
            Overlay::Help { scroll } => {
                let ctx = Context::Page(self.pages[self.current].slug());
                draw_help(f, screen, &self.bindings, &ctx, scroll, &theme);
            }
            Overlay::Palette(p) => {
                let ctx = Context::Page(self.pages[self.current].slug());
                p.draw(f, screen, &self.bindings, &ctx, &theme)
            }
            _ => {}
        }
        self.slots = slots;
    }

    fn draw_tooltip(&self, f: &mut Frame, slots: &Slots, theme: &Theme) {
        let Some(h) = self.hover else {
            return;
        };
        let Some(slot) = slots.hit(h.col, h.row) else {
            return;
        };
        let Render::Graph(g) = &slot.render else {
            return;
        };
        let area = slot.area;
        let fx = match (h.px, slots.cell_px) {
            (Some(px), Some((cw, _))) => {
                let x0 = f64::from(area.x) * f64::from(cw);
                (f64::from(px) - x0) / (f64::from(area.width) * f64::from(cw))
            }
            _ => (f64::from(h.col - area.x) + 0.5) / f64::from(area.width),
        };
        let ts = g.timestamp_at(fx, slots.dip_width(area.width));
        let age_s = g.view.shown_ns.saturating_sub(ts) as f64 / 1e9;
        // labels in the value colour, values bright: both well above 4.5:1 on the tooltip's ground
        let mut lines = vec![Line::from(Span::styled(format!("−{age_s:.1} s"), theme.value()))];
        for (label, v) in g.values_at(ts) {
            let v = v.map_or_else(|| loadout_render::format::MISSING.to_string(), |v| format!("{v:.1}"));
            lines.push(Line::from(vec![
                Span::styled(format!("{label} "), theme.value()),
                Span::styled(v, theme.highlight()),
            ]));
        }
        let w = lines.iter().map(Line::width).max().unwrap_or(0) as u16 + 2;
        let hgt = lines.len() as u16;
        let screen = f.area();
        let x = if h.col + 2 + w <= screen.right() {
            h.col + 2
        } else {
            h.col.saturating_sub(w + 1)
        };
        let y = if h.row + hgt < screen.bottom() {
            h.row + 1
        } else {
            h.row.saturating_sub(hgt)
        };
        let r = Rect::new(x, y, w, hgt).intersection(screen);
        f.render_widget(Clear, r);
        f.render_widget(Paragraph::new(lines).style(theme.tooltip()), r);
    }
}

/// Help overlay generated from the keymap: global section then the current page.
/// Status-bar text for a finished process action; gone or PID reused (`unavailable`) uses the
/// identity text.
pub fn action_notice(key: ProcKey, action: ProcessAction, result: &Result<(), State>) -> String {
    let pid = key.pid;
    let verb = match action {
        ProcessAction::Terminate => "End task",
        ProcessAction::Kill => "Force quit",
        ProcessAction::Suspend => "Suspend",
        ProcessAction::Resume => "Resume",
        ProcessAction::Signal(_) => "Signal",
        ProcessAction::SetPriority(_) => "Set priority",
    };
    match result {
        Ok(()) => format!("{verb} {pid}: done"),
        Err(State::AccessDenied) => format!("{verb} {pid}: Access denied"),
        Err(State::Unavailable) => crate::pages::processes::REUSED.to_string(),
        Err(State::NotSupported | State::NotApplicable) => format!("{verb} {pid}: not supported"),
        Err(State::Error(text)) => format!("{verb} {pid}: {text}"),
        Err(other) => format!("{verb} {pid}: {other}"),
    }
}

pub fn help_lines(bindings: &[Binding], page: &Context) -> Vec<(String, String)> {
    let mut v = Vec::new();
    for b in bindings.iter().filter(|b| &b.context == page) {
        v.push((b.description.to_string(), b.hint()));
    }
    for b in bindings.iter().filter(|b| b.context == Context::Global) {
        v.push((b.description.to_string(), b.hint()));
    }
    v
}

fn draw_help(f: &mut Frame, screen: Rect, bindings: &[Binding], page: &Context, scroll: &mut usize, theme: &Theme) {
    let rows = help_lines(bindings, page);
    let w = screen.width.min(70);
    let h = (rows.len() as u16 + 2).min(screen.height.saturating_sub(2));
    let area = Rect {
        x: screen.x + (screen.width - w) / 2,
        y: screen.y + (screen.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    };
    f.render_widget(Clear, area);
    let block = theme.block("Keys");
    let inner = block.inner(area);
    f.render_widget(block, area);
    *scroll = (*scroll).min(rows.len().saturating_sub(usize::from(inner.height)));
    let desc_w = usize::from(inner.width).saturating_sub(24).max(10);
    let lines: Vec<Line> = rows
        .iter()
        .skip(*scroll)
        .map(|(d, k)| {
            Line::from(vec![
                Span::styled(format!(" {d:<desc_w$}"), theme.value()),
                Span::styled(k.clone(), theme.accent()),
            ])
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

/// Longest idle wait: SIGWINCH and SIGTERM only set flags, so they are noticed within this time.
const IDLE_MAX: Duration = Duration::from_millis(250);

/// What the loop is waiting for besides input and engine wakes, to compute how long it may block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waits {
    pub now: Instant,
    /// next graph-clock tick, when the clock runs
    pub tick: Option<Instant>,
    /// a page animation (readout counting, glow fading) is running
    pub animating: bool,
}

/// Redraw period while a page animates (about 30 fps).
pub const ANIMATION_FRAME: Duration = Duration::from_millis(33);

/// How long to block on input and engine wakes: the earliest of the graph tick, the animation frame
/// (while a page animates) and the idle cap.
pub fn next_wait(w: &Waits) -> Duration {
    let mut wait = IDLE_MAX;
    if w.animating {
        wait = wait.min(ANIMATION_FRAME);
    }
    if let Some(t) = w.tick {
        wait = wait.min(t.saturating_duration_since(w.now));
    }
    wait
}

/// Routes one input event: graphics replies go to the image layer, everything else to the app.
pub fn dispatch(app: &mut App, gfx: &mut crate::gfx::Gfx, ev: Event) -> bool {
    match ev {
        Event::Reply(loadout_kitty::Reply::Graphics(g)) => {
            gfx.on_reply(&g);
            false
        }
        ev => app.on_event(ev),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loadout_kitty::Modifiers;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn app() -> App {
        App::new(Settings::default(), Caps::default(), None)
    }

    fn render(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let hist = History::default();
        t.draw(|f| app.draw(f, &hist)).unwrap();
        let buf = t.backend().buffer().clone();
        let mut s = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    fn key(c: char) -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char(c), Modifiers::NONE).with_text(&c.to_string()))
    }

    fn code(c: KeyCode) -> Event {
        Event::Key(KeyEvent::new(c, Modifiers::NONE))
    }

    fn draw_buf(app: &mut App, w: u16, h: u16) -> ratatui::buffer::Buffer {
        // the frame's own buffer: the backend's copy does not keep the cells' diff options
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let hist = History::default();
        let mut out = None;
        t.draw(|f| {
            app.draw(f, &hist);
            out = Some(f.buffer_mut().clone());
        })
        .unwrap();
        out.unwrap()
    }

    fn sym(b: &ratatui::buffer::Buffer, x: u16, y: u16) -> &str {
        b[(x, y)].symbol()
    }

    #[test]
    fn the_page_box_frames_the_menu_and_runs_out_of_the_screen() {
        let mut a = app();
        let (w, h) = (120, 30);
        let b = draw_buf(&mut a, w, h);
        let row = |b: &ratatui::buffer::Buffer, y: u16| (0..w).map(|x| sym(b, x, y)).collect::<String>();
        let edge = chrome::SIDEBAR_DEFAULT - 1;
        // no rule under the header: the box's top border, title and all, is the header's second row
        assert!(row(&b, 0).contains("UPTIME"), "{}", row(&b, 0));
        assert_eq!(sym(&b, edge - 1, 1), " ");
        assert_eq!(sym(&b, edge, 1), "╭");
        assert!(row(&b, 1).contains("[ SUMMARY ]"), "{}", row(&b, 1));
        // no right border: the top border runs out of the right edge, and the page takes the last column
        assert_eq!(sym(&b, w - 1, 1), "─");
        assert!(row(&b, 1).chars().all(|c| c != '╮'), "{}", row(&b, 1));
        // its left border is the menu's edge
        assert!((2..h - 2).all(|y| sym(&b, edge, y) == "│"));
        // its bottom border runs out to both screen edges over the status bar, an inverted T at the menu's edge
        let base = h - 2;
        assert!(
            (0..edge).all(|x| sym(&b, x, base) == "─" || sym(&b, x, base) == "┬"),
            "{}",
            row(&b, base)
        );
        assert_eq!(sym(&b, edge, base), "┴");
        assert_eq!(sym(&b, w - 1, base), "─");
        assert!(
            row(&b, base)
                .chars()
                .skip(usize::from(edge) + 1)
                .all(|c| c == '─' || c == '┬'),
            "{}",
            row(&b, base)
        );
        // the last status field is closed off from the empty rest of the bar, joined to the line above
        let status = row(&b, h - 1);
        let last = status.trim_end();
        assert!(last.ends_with('│'), "{status}");
        let end = last.chars().count() as u16 - 1;
        assert_eq!(sym(&b, end, base), "┬", "{}", row(&b, base));
        // a status separator under the box's left border: a cross
        let sep = (0..w).find(|&x| sym(&b, x, h - 1) == "│").expect("a status separator");
        a.settings.sidebar_width = Some(sep + 1);
        let b = draw_buf(&mut a, w, h);
        assert_eq!(sym(&b, sep, base), "┼", "{}", row(&b, base));
        // no menu: the box starts at the left edge, its corner as drawn
        a.settings.sidebar_visible = false;
        let b = draw_buf(&mut a, w, h);
        assert_eq!(sym(&b, 0, 1), "╭");
        assert!(matches!(sym(&b, 0, base), "╰" | "├"), "{}", row(&b, base));
    }

    #[test]
    fn the_sized_wordmark_cells_stay_skipped() {
        let caps = Caps {
            text_sizing: true,
            ..Caps::default()
        };
        let mut a = App::new(
            Settings {
                sidebar_width: Some(chrome::SIDEBAR_MIN),
                ..Settings::default()
            },
            caps,
            None,
        );
        let b = draw_buf(&mut a, 120, 30);
        let mark = a.wordmark.expect("sized wordmark");
        for y in mark.top()..mark.bottom() {
            for x in mark.left()..mark.right() {
                assert_eq!(b[(x, y)].diff_option, ratatui::buffer::CellDiffOption::Skip);
                assert_eq!(sym(&b, x, y), " ");
            }
        }
        // the box would reach under the mark on the header's second row: it starts a row lower
        assert_eq!(sym(&b, chrome::SIDEBAR_MIN - 1, 2), "╭");
        assert_eq!(sym(&b, chrome::SIDEBAR_MIN - 1, 3), "│");
    }

    #[test]
    fn performance_dividers_join_the_page_border() {
        let mut a = App::new(Settings::default(), Caps::default(), Some("performance"));
        a.settings.sidebar_visible = false;
        // wide: the list / detail divider meets the top and bottom borders
        let b = draw_buf(&mut a, 140, 30);
        let (top, bottom) = (1, 28);
        let div = (1..139)
            .find(|&x| sym(&b, x, top + 3) == "│" && sym(&b, x, top + 10) == "│")
            .expect("divider");
        assert_eq!(sym(&b, div, top), "┬");
        assert_eq!(sym(&b, div, bottom), "┴");
    }

    #[test]
    fn the_help_overlay_border_is_not_joined() {
        let mut a = app();
        a.on_event(key('?'));
        let screen = render(&mut a, 120, 40);
        let lines: Vec<&str> = screen.lines().collect();
        let top = lines.iter().position(|l| l.contains("KEYS")).expect("help box");
        let left = lines[top].find('╭').expect("corner");
        let row: String = lines[top][left..].chars().take(70).collect();
        assert!(row.ends_with('╮'), "{row}");
        assert!(!row.contains(['┬', '┴', '┼', '├', '┤']), "{row}");
        let bottom = lines[top..].iter().position(|l| l.contains('╰')).unwrap() + top;
        let row: String = lines[bottom].chars().collect();
        assert!(
            !row[row.find('╰').unwrap()..]
                .chars()
                .take(70)
                .any(|c| "┬┴┼├┤".contains(c)),
            "{row}"
        );
    }

    #[test]
    fn pause_is_for_the_session_only() {
        let dir = std::env::temp_dir().join(format!("loadout-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        let mut a = App::new(
            Settings {
                update_speed: UpdateSpeed::Slow,
                ..Settings::default()
            },
            Caps::default(),
            None,
        );
        a.settings_path = Some(path.clone());
        a.on_event(key('p'));
        assert!(a.paused);
        assert_eq!(a.speed(), UpdateSpeed::Paused);
        assert_eq!(a.commands, vec![Command::SetSpeed(UpdateSpeed::Paused)]);
        assert!(
            render(&mut a, 160, 30).contains("PAUSED"),
            "the status bar shows the pause"
        );
        // a save while paused (any setting change) writes the saved speed, not paused
        a.on_event(key('t'));
        let saved = Settings::load(&path);
        assert_eq!(saved.settings.update_speed, UpdateSpeed::Slow);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap()["updateSpeed"],
            "slow"
        );
        a.commands.clear();
        a.on_event(key('p'));
        assert!(!a.paused);
        assert_eq!(a.speed(), UpdateSpeed::Slow, "sampling resumes at the saved speed");
        assert_eq!(a.commands, vec![Command::SetSpeed(UpdateSpeed::Slow)]);
        assert!(!render(&mut a, 160, 30).contains("PAUSED"));
        // a new speed while paused resumes at it
        a.on_event(key('p'));
        a.commands.clear();
        a.on_event(key('+'));
        assert!(!a.paused);
        assert_eq!(a.commands, vec![Command::SetSpeed(UpdateSpeed::Normal)]);
        // and so does a new speed chosen on the Settings page
        a.on_event(key('p'));
        assert!(a.paused);
        a.commands.clear();
        let old = a.settings.clone();
        crate::settings::Item::UpdateSpeed.adjust(&mut a.settings, 1);
        a.settings_changed(&old);
        assert!(!a.paused);
        assert_eq!(a.commands, vec![Command::SetSpeed(a.settings.update_speed)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_page_precedence() {
        assert_eq!(
            App::new(Settings::default(), Caps::default(), Some("processes")).current,
            2
        );
        assert_eq!(
            App::new(Settings::default(), Caps::default(), Some("details")).current,
            2
        );
        let s = Settings {
            default_page: "performance".into(),
            ..Settings::default()
        };
        assert_eq!(App::new(s.clone(), Caps::default(), None).current, 1);
        assert_eq!(App::new(s, Caps::default(), Some("bogus")).current, 1);
        let s = Settings {
            default_page: "users".into(),
            ..Settings::default()
        };
        assert_eq!(App::new(s, Caps::default(), None).current, 0);
    }

    #[test]
    fn chrome_renders() {
        let mut a = app();
        let s = render(&mut a, 120, 30);
        assert!(s.contains("LOADOUT"));
        assert!(s.contains("PAGES"));
        for t in ["Summary", "Performance", "Processes", "Settings"] {
            assert!(s.contains(t), "{t}");
        }
        assert!(s.contains("Processes —"));
        assert!(s.contains("Generation 0"));
        assert!(s.contains("Waiting for first sample"));
        assert!(s.contains("High"));
        assert!(s.contains("[ SUMMARY ]"));
    }

    #[test]
    fn settings_page_shows_graph_scrolling() {
        let mut a = app();
        a.go_page(3);
        let s = render(&mut a, 120, 50);
        let row = s
            .lines()
            .find(|l| l.contains("Graph scrolling"))
            .expect("a Graph scrolling row");
        assert!(row.contains("Efficient — 20/sec"), "{row}");
        a.settings.graph_scroll = crate::settings::GraphScroll::Smooth;
        let s = render(&mut a, 120, 50);
        let row = s.lines().find(|l| l.contains("Graph scrolling")).unwrap();
        assert!(row.contains("Smooth"), "{row}");
        // the cap reaches the image slots of the next draw
        assert_eq!(a.slots.step_interval, None);
        a.settings.graph_scroll = crate::settings::GraphScroll::Efficient;
        render(&mut a, 120, 50);
        assert_eq!(a.slots.step_interval, Some(Duration::from_millis(50)));
    }

    #[test]
    fn the_blur_row_says_where_the_window_system_cannot_blur() {
        let mut a = app();
        a.go_page(3);
        let row = |a: &mut App| {
            let s = render(a, 120, 50);
            s.lines().find(|l| l.contains("Window blur")).unwrap().to_string()
        };
        assert!(!row(&mut a).contains("not available"));
        a.window_blur = Some(true);
        assert!(!row(&mut a).contains("not available"));
        // where it cannot blur, said only once blur is asked for
        a.window_blur = Some(false);
        assert!(!row(&mut a).contains("not available"));
        a.settings.window_blur = 5;
        assert!(
            row(&mut a).contains("‹ 5 of 10 › not available on this desktop"),
            "{}",
            row(&mut a)
        );
    }

    #[test]
    fn settings_arrows_step_their_way_on_click() {
        let mut a = app();
        a.go_page(3);
        a.settings.window_blur = 5;
        let click = |a: &mut App, glyph: char| {
            let s = render(a, 120, 50);
            let (row, line) = s.lines().enumerate().find(|(_, l)| l.contains("Window blur")).unwrap();
            let col = line.chars().position(|c| c == glyph).unwrap() as u16;
            a.on_event(Event::Mouse(MouseEvent {
                kind: MouseKind::Down,
                button: MouseButton::Left,
                x: u32::from(col),
                y: row as u32,
                pixel: false,
                col,
                row: row as u16,
                modifiers: Modifiers::NONE,
            }));
            a.settings.window_blur
        };
        // an arrow steps its row whether it was selected or not
        assert_eq!(click(&mut a, '‹'), 4);
        assert_eq!(click(&mut a, '‹'), 3);
        assert_eq!(click(&mut a, '›'), 4);
    }

    #[test]
    fn every_page_renders() {
        let mut a = app();
        for (i, title) in ["SUMMARY", "PERFORMANCE", "PROCESSES", "SETTINGS"].iter().enumerate() {
            a.go_page(i);
            let s = render(&mut a, 120, 40);
            assert!(s.contains(&format!("[ {title} ]")), "{title}");
        }
        a.go_page(3);
        let s = render(&mut a, 120, 40);
        assert!(s.contains("Display colour"));
        assert!(s.contains("Real-time update speed"));
        assert!(s.contains("APPEARANCE"));
        a.go_page(1);
        // the stub's "Network receive" line is gone; the CPU device panel is the default view
        assert!(render(&mut a, 120, 40).contains("% UTILIZATION"));
    }

    #[test]
    fn keys_navigate_and_change_settings() {
        let mut a = app();
        // Tab is a Summary page binding (next panel); Ctrl+PageDown still switches page
        a.on_event(Event::Key(KeyEvent::new(
            KeyCode::PageDown,
            Modifiers {
                ctrl: true,
                ..Modifiers::NONE
            },
        )));
        assert_eq!(a.current, 1);
        a.on_event(key('4'));
        assert_eq!(a.current, 3);
        a.on_event(key('+'));
        assert_eq!(a.settings.update_speed, UpdateSpeed::High);
        assert_eq!(a.commands, vec![Command::SetSpeed(UpdateSpeed::High)]);
        a.on_event(key('p'));
        assert!(a.paused);
        assert_eq!(a.settings.update_speed, UpdateSpeed::High, "the saved speed stays");
        a.on_event(key('p'));
        assert!(!a.paused);
        assert_eq!(a.settings.update_speed, UpdateSpeed::High);
        a.on_event(key('t'));
        assert_eq!(a.settings.display_mode, "mono");
        // the first row is the theme
        a.on_event(code(KeyCode::Right));
        assert_eq!(a.settings.theme, "synthwave");
        a.on_event(code(KeyCode::Left));
        assert_eq!(a.settings.theme, "phosphor");
        a.on_event(Event::Key(KeyEvent::new(
            KeyCode::Char('t'),
            Modifiers {
                ctrl: true,
                ..Modifiers::NONE
            },
        )));
        assert_eq!(a.settings.theme, "synthwave");
        a.on_event(code(KeyCode::Down));
        a.on_event(code(KeyCode::Right));
        assert_eq!(a.settings.display_mode, "green");
        a.on_event(code(KeyCode::Down));
        a.on_event(code(KeyCode::Right));
        assert_eq!(a.settings.visual_bloom_level, 8);
        a.on_event(key('q'));
        assert!(a.quit);
    }

    #[test]
    fn overlays() {
        let mut a = app();
        a.on_event(key('?'));
        assert!(matches!(a.overlay, Overlay::Help { .. }));
        let s = render(&mut a, 120, 40);
        assert!(s.contains("[ KEYS ]"));
        assert!(s.contains("Next page"));
        a.on_event(code(KeyCode::Esc));
        assert!(matches!(a.overlay, Overlay::None));
        a.on_event(key(':'));
        for c in "proc".chars() {
            a.on_event(key(c));
        }
        let s = render(&mut a, 120, 40);
        assert!(s.contains("[ COMMAND ]"));
        assert!(s.contains("Go to Processes"));
        a.on_event(code(KeyCode::Enter));
        assert_eq!(a.current, 2);
        assert!(matches!(a.overlay, Overlay::None));
        a.on_event(key('/'));
        for c in "zsh".chars() {
            a.on_event(key(c));
        }
        assert_eq!(a.filter(), "zsh");
        assert!(render(&mut a, 120, 40).contains("FILTER"));
        a.on_event(code(KeyCode::Esc));
        assert_eq!(a.filter(), "");
    }

    #[test]
    fn retention_follows_size_and_settings() {
        use loadout_core::history::required_retention_ns;
        let mut a = app();
        // nothing before the size is known
        a.run_action(&Action::Faster);
        assert!(!a.commands.iter().any(|c| matches!(c, Command::SetRetention(_))));
        a.commands.clear();
        let want = |a: &App, cols: u32| {
            let s = &a.settings;
            required_retention_ns(
                cols * 8,
                s.update_speed,
                s.graph_pixels_per_update,
                s.graph_history_multiplier,
                s.compressed_graph_time,
            )
        };
        let retention = |a: &mut App| -> Vec<u64> {
            std::mem::take(&mut a.commands)
                .into_iter()
                .filter_map(|c| match c {
                    Command::SetRetention(r) => Some(r),
                    _ => None,
                })
                .collect()
        };
        a.resize(100);
        assert_eq!(retention(&mut a), vec![want(&a, 100)]);
        // same size again: nothing new
        a.resize(100);
        assert!(retention(&mut a).is_empty());
        a.resize(160);
        assert_eq!(retention(&mut a), vec![want(&a, 160)]);
        a.run_action(&Action::Slower);
        assert_eq!(retention(&mut a), vec![want(&a, 160)]);
        let old = a.settings.clone();
        a.settings.graph_pixels_per_update = 4;
        a.settings_changed(&old);
        assert_eq!(retention(&mut a), vec![want(&a, 160)]);
        let old = a.settings.clone();
        a.settings.graph_history_multiplier = 40;
        a.settings_changed(&old);
        assert_eq!(retention(&mut a), vec![want(&a, 160)]);
        let old = a.settings.clone();
        a.settings.compressed_graph_time = false;
        a.settings_changed(&old);
        let r = retention(&mut a);
        assert_eq!(r, vec![want(&a, 160)]);
        // multiplier does not matter while uncompressed
        let old = a.settings.clone();
        a.settings.graph_history_multiplier = 20;
        a.settings_changed(&old);
        assert!(retention(&mut a).is_empty());
        // unrelated settings send nothing
        a.run_action(&Action::Tint);
        assert!(retention(&mut a).is_empty());
    }

    #[test]
    fn sidebar_click_and_drag() {
        let mut a = app();
        render(&mut a, 120, 30);
        let m = |kind, col, row| {
            Event::Mouse(MouseEvent {
                kind,
                button: MouseButton::Left,
                x: u32::from(col),
                y: u32::from(row),
                pixel: false,
                col,
                row,
                modifiers: Modifiers::NONE,
            })
        };
        let side = a.areas.sidebar;
        a.on_event(m(MouseKind::Down, 2, side.y + 3));
        assert_eq!(a.current, 2);
        let handle = side.x + side.width - 1;
        a.on_event(m(MouseKind::Down, handle, side.y + 5));
        assert!(a.dragging_sidebar);
        a.on_event(m(MouseKind::Drag, 24, side.y + 5));
        a.on_event(m(MouseKind::Up, 24, side.y + 5));
        assert_eq!(a.settings.sidebar_width, Some(25));
        render(&mut a, 120, 30);
        assert_eq!(a.areas.sidebar.width, 25);
    }

    #[test]
    fn toggles_hide_chrome() {
        let mut a = app();
        a.run_action(&Action::ToggleSidebar);
        a.run_action(&Action::ToggleStatusBar);
        let s = render(&mut a, 100, 20);
        assert!(!s.contains("PAGES"));
        assert!(!s.contains("Generation"));
    }

    #[test]
    fn idle_wait_deadlines() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let idle = Waits {
            now: t0 + ms(100),
            tick: None,
            animating: false,
        };
        // frames and replies wake the loop themselves: nothing pending waits for the idle cap
        assert_eq!(next_wait(&idle), IDLE_MAX);
        // the graph tick is sooner
        assert_eq!(
            next_wait(&Waits {
                tick: Some(t0 + ms(116)),
                ..idle
            }),
            ms(16)
        );
        // a tick already due: no wait
        assert_eq!(next_wait(&Waits { tick: Some(t0), ..idle }), Duration::ZERO);
        // a far tick: capped
        assert_eq!(
            next_wait(&Waits {
                tick: Some(t0 + ms(2000)),
                ..idle
            }),
            IDLE_MAX
        );
        // animating: the frame period, unless the tick is sooner
        let anim = Waits {
            animating: true,
            ..idle
        };
        assert_eq!(next_wait(&anim), ANIMATION_FRAME);
        assert_eq!(
            next_wait(&Waits {
                tick: Some(t0 + ms(110)),
                ..anim
            }),
            ms(10)
        );
    }

    #[test]
    fn wait_follows_the_readout_odometer() {
        use crate::odometer::Odometer;
        let t0 = Instant::now();
        let idle = Waits {
            now: t0,
            tick: None,
            animating: false,
        };
        let mut o = Odometer::new(0.0);
        o.set_target(60.0);
        let dt = ANIMATION_FRAME.as_secs_f64();
        let mut frames = 0;
        while o.is_moving() {
            // awake at the animation frame period while counting
            assert_eq!(
                next_wait(&Waits {
                    animating: o.is_moving(),
                    ..idle
                }),
                ANIMATION_FRAME
            );
            o.update(60.0, dt);
            frames += 1;
            assert!(frames < 200, "settles");
        }
        assert_eq!(o.value(), 60);
        // settled: back to the idle cap
        assert_eq!(
            next_wait(&Waits {
                animating: o.is_moving(),
                ..idle
            }),
            IDLE_MAX
        );
    }

    #[test]
    fn wait_goes_idle_once_gauges_settle() {
        use crate::odometer::{Gauges, Profile};
        let t0 = Instant::now();
        let idle = Waits {
            now: t0,
            tick: None,
            animating: false,
        };
        let mut g = Gauges::new();
        let frame = |g: &mut Gauges, t: u64, cpu: f64, rate: f64| {
            g.begin_frame(t);
            g.follow("meter", Some(cpu), &Profile::METER);
            g.rate("rate", Some(rate), loadout_render::format::byte_rate);
            g.end_frame();
        };
        let step = ANIMATION_FRAME.as_nanos() as u64;
        frame(&mut g, 0, 10.0, 1e3);
        // first sight: settled, the loop idles
        assert_eq!(
            next_wait(&Waits {
                animating: g.is_moving(),
                ..idle
            }),
            IDLE_MAX
        );
        // a new sample: awake at the animation frame period until both have counted there
        let mut t = 0;
        let mut frames = 0;
        loop {
            t += step;
            frame(&mut g, t, 70.0, 5e8);
            if !g.is_moving() {
                break;
            }
            assert_eq!(
                next_wait(&Waits {
                    animating: true,
                    ..idle
                }),
                ANIMATION_FRAME
            );
            frames += 1;
            assert!(frames < 300, "settles");
        }
        assert!(frames > 3, "it animated");
        assert_eq!(
            next_wait(&Waits {
                animating: g.is_moving(),
                ..idle
            }),
            IDLE_MAX
        );
        // the page's readouts gone: nothing to keep awake
        g.begin_frame(t + step);
        g.end_frame();
        assert!(g.is_empty() && !g.is_moving());
    }

    // shared-memory uploads are unix only; the TUI never runs elsewhere
    #[test]
    #[cfg(unix)]
    fn graphics_replies_go_to_the_image_layer() {
        use loadout_kitty::Reply;
        use loadout_kitty::graphics::{ImageManager, Medium};
        use loadout_kitty::input::GraphicsReply;
        let mut a = app();
        let mut gfx = crate::gfx::Gfx::new(ImageManager::new(Medium::SharedMemory));
        // upload one meter over shared memory so the manager tracks a pending object
        let mut slots = Slots::new(true, Some((8, 16)));
        slots.push(crate::gfx::ImageSlot {
            key: "m".into(),
            area: Rect::new(0, 0, 4, 1),
            render: Render::Meter(crate::gfx::MeterData {
                value_pct: Some(10.0),
                bloom: 0.0,
            }),
        });
        let out = gfx.sync(&slots, &a.theme);
        let id: u32 = out
            .split(",i=")
            .nth(1)
            .and_then(|r| r.split(',').next())
            .and_then(|n| n.parse().ok())
            .expect("image id in upload");
        let reply = GraphicsReply {
            id: Some(id),
            number: None,
            placement: None,
            ok: false,
            message: "EBADF:refused".into(),
        };
        // shm_open works in the test environment (the kitty crate's own tests rely on it)
        assert!(out.contains(",t=s,"), "{out:?}");
        assert!(gfx.pending_shm(id).is_some());
        let redraw = dispatch(&mut a, &mut gfx, Event::Reply(Reply::Graphics(reply)));
        assert!(!redraw);
        // a refusal names no object, so it stays until a newer one is read or the image goes
        assert!(gfx.pending_shm(id).is_some(), "a refusal unlinks nothing");
        // other events still reach the app
        assert!(dispatch(&mut a, &mut gfx, key('?')));
        assert!(matches!(a.overlay, Overlay::Help { .. }));
        gfx.clear();
        assert_eq!(gfx.pending_shm(id), None, "clear releases the refused object");
    }

    #[test]
    fn bloom_follows_light_appearance() {
        let a = app();
        let dark = bloom_multiplier(a.settings.visual_bloom_level as f32, false, None);
        let light = bloom_multiplier(a.settings.visual_bloom_level as f32, true, None);
        let want = if a.theme.palette.light_appearance() {
            light
        } else {
            dark
        };
        assert_eq!(a.bloom(), want);
    }

    /// WCAG contrast of two colours (1–21).
    fn contrast(a: ratatui::style::Color, b: ratatui::style::Color) -> f64 {
        let lum = |c: ratatui::style::Color| {
            let ratatui::style::Color::Rgb(r, g, b) = c else {
                panic!("{c:?} is not an RGB colour")
            };
            let ch = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b)
        };
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn the_graph_tooltip_is_readable() {
        for mode in DISPLAY_MODES {
            let caps = Caps {
                kitty_graphics: true,
                cell_px: Some((8, 16)),
                ..Caps::default()
            };
            let settings = Settings {
                display_mode: mode.into(),
                ..Settings::default()
            };
            let mut a = App::new(settings, caps, None);
            render(&mut a, 120, 40);
            let area = a
                .slots
                .items
                .iter()
                .find(|s| s.key == "summary.cpu.graph")
                .unwrap()
                .area;
            let (col, row) = (area.x + 2, area.y + 1);
            a.on_event(Event::Mouse(MouseEvent {
                kind: MouseKind::Move,
                button: MouseButton::None,
                x: u32::from(col) * 8,
                y: u32::from(row) * 16,
                pixel: true,
                col,
                row,
                modifiers: Modifiers::NONE,
            }));
            let mut t = Terminal::new(TestBackend::new(120, 40)).unwrap();
            t.draw(|f| a.draw(f, &History::default())).unwrap();
            let buf = t.backend().buffer();
            let ground = a.theme.tooltip().bg.unwrap();
            // the tooltip: the cells right of and below the pointer on its ground
            let text: Vec<_> = (row + 1..row + 5)
                .flat_map(|y| (col + 2..col + 30).map(move |x| (x, y)))
                .map(|(x, y)| &buf[(x, y)])
                .filter(|c| c.bg == ground && c.symbol().trim() != "")
                .collect();
            assert!(text.len() > 10, "{mode}: the tooltip's text: {}", text.len());
            for c in text {
                let ratio = contrast(c.fg, c.bg);
                assert!(ratio >= 4.5, "{mode}: {:?} on {:?}: {ratio:.1}:1", c.fg, c.bg);
            }
        }
    }

    #[test]
    fn pointer_left_clears_the_graph_hover() {
        let caps = Caps {
            kitty_graphics: true,
            cell_px: Some((8, 16)),
            ..Caps::default()
        };
        let mut a = App::new(Settings::default(), caps, None);
        render(&mut a, 120, 40);
        let area = a
            .slots
            .items
            .iter()
            .find(|s| s.key == "summary.cpu.graph")
            .unwrap()
            .area;
        let (col, row) = (area.x + area.width / 2, area.y + area.height / 2);
        let moved = a.on_event(Event::Mouse(MouseEvent {
            kind: MouseKind::Move,
            button: MouseButton::None,
            x: u32::from(col) * 8,
            y: u32::from(row) * 16,
            pixel: true,
            col,
            row,
            modifiers: Modifiers::NONE,
        }));
        assert!(moved, "over a graph: redraw for the tooltip");
        assert_eq!(a.hover.map(|h| (h.col, h.row)), Some((col, row)));
        assert!(a.pointer_left(), "the tooltip goes away");
        assert_eq!(a.hover, None);
        assert!(!a.pointer_left(), "nothing left to clear");
    }

    #[test]
    fn image_mode_registers_slots() {
        let caps = Caps {
            kitty_graphics: true,
            cell_px: Some((8, 16)),
            ..Caps::default()
        };
        let mut a = App::new(Settings::default(), caps, None);
        render(&mut a, 120, 40);
        let keys: Vec<&str> = a.slots.items.iter().map(|s| s.key.as_str()).collect();
        assert!(keys.contains(&"summary.cpu.graph"));
        assert!(keys.contains(&"summary.cpu.meter"));
        let mut gfx = crate::gfx::Gfx::new(loadout_kitty::graphics::ImageManager::new(
            loadout_kitty::graphics::Medium::Direct,
        ));
        let out = gfx.sync(&a.slots, &a.theme);
        assert!(out.contains("a=p"));
    }
}
