//! Processes page.

mod columns;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use insider_core::processes::{
    ProcKey, ProcRow, RankGlow, Sort, SortColumn, SortDirection, Tree, filter_rows, matches_filter, rows, sort_rows,
};
use insider_core::raw::ProcessAction;
use insider_core::{Frame as EngineFrame, State, Value};
use insider_kitty::{KeyCode, MouseButton, MouseEvent, MouseKind};
use insider_render::Rgba;
use insider_render::format::{self, MISSING};
use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

use crate::frontend::{Effect, Overlay};
use crate::keymap::{self, Action, Binding, Chord, Context};
use crate::page::{Ctx, EventCtx, ListNav, Page, PageEvent, Target};
use crate::settings::{self, Settings};
use crate::theme::{Theme, color};

pub use columns::Col;

const SLUG: &str = "processes";
pub const REUSED: &str = "That process has exited or its process ID was reused.";

/// A confirmation waiting for an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirm {
    pub action: ProcessAction,
    pub key: ProcKey,
    pub name: String,
}

impl Confirm {
    fn title(&self) -> String {
        match self.action {
            ProcessAction::Kill => "Force quit 1 process?".into(),
            _ => "End 1 process?".into(),
        }
    }

    fn message(&self) -> &'static str {
        match self.action {
            ProcessAction::Kill => {
                "The selected processes will be stopped immediately without a chance to save or clean up. \
                 Unsaved data will be lost."
            }
            _ => "Unsaved data in the selected processes may be lost.",
        }
    }

    fn verb(&self) -> &'static str {
        match self.action {
            ProcessAction::Kill => "Force quit",
            _ => "End task",
        }
    }
}

/// One displayed row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    key: ProcKey,
    depth: usize,
    parent: Option<ProcKey>,
    has_children: bool,
    exited: bool,
    /// shown only as the ancestor of a filter match (tree mode)
    context: bool,
}

/// An OSC 8 run written over cells left `Skip`.
#[derive(Clone, Debug, PartialEq)]
struct Link {
    x: u16,
    y: u16,
    url: String,
    text: String,
    style: Style,
}

#[derive(Debug, Default)]
pub struct Processes {
    nav: ListNav,
    order: Vec<Entry>,
    selected: Option<ProcKey>,
    collapsed: HashSet<ProcKey>,
    /// key to select once it shows up (navigation from another page)
    reveal: Option<ProcKey>,
    glow: RankGlow,
    glow_gen: Option<u64>,
    /// sort (and whether frozen) the glow ranking was seeded under
    glow_key: Option<(Sort, bool)>,
    /// `f`: the row order is frozen; each process's place in it. Session only, never in settings.
    frozen: Option<HashMap<ProcKey, usize>>,
    now_ns: u64,
    /// a glow was still fading at the last draw
    animating: bool,
    /// columns whose value is `not_supported` for every row
    absent: Vec<Col>,
    total: usize,
    matches: usize,
    pub confirm: Option<Confirm>,
    pub inspector: bool,
    /// column popup cursor when open
    pub popup: Option<usize>,
    // hit areas of the last draw
    header: Vec<(Col, Rect)>,
    twisty: Vec<(u16, u16, u16)>,
    buttons: Vec<(bool, Rect)>,
    popup_rows: Rect,
    // caps of the last draw
    clipboard: bool,
    hyperlinks: bool,
    links: Vec<Link>,
}

fn core_sort(s: &Settings) -> Sort {
    let column = Col::from_id(&s.process_table_sort_column)
        .and_then(Col::sort)
        .unwrap_or_default();
    let direction = match s.process_table_sort_direction {
        settings::SortDirection::Ascending => SortDirection::Ascending,
        settings::SortDirection::Descending => SortDirection::Descending,
    };
    Sort { column, direction }
}

fn set_sort(s: &mut Settings, column: SortColumn, direction: SortDirection) {
    s.process_table_sort_column = Col::of_sort(column).id().to_string();
    s.process_table_sort_direction = match direction {
        SortDirection::Ascending => settings::SortDirection::Ascending,
        SortDirection::Descending => settings::SortDirection::Descending,
    };
}

pub fn tree_enabled(s: &Settings) -> bool {
    s.process_tree_enabled
}

fn set_tree(s: &mut Settings, on: bool) {
    s.process_tree_enabled = on;
}

/// Filter matches plus every ancestor, so the tree keeps the path to each match.
fn with_ancestors<'a>(all: Vec<ProcRow<'a>>, filter: &str) -> Vec<ProcRow<'a>> {
    let tree = Tree::from_rows(&all);
    let mut keep = vec![false; all.len()];
    for (i, r) in all.iter().enumerate() {
        if !matches_filter(r.record, filter) {
            continue;
        }
        let mut cur = Some(i);
        while let Some(c) = cur {
            if keep[c] && c != i {
                break;
            }
            keep[c] = true;
            cur = tree.parent[c];
        }
    }
    all.into_iter().zip(keep).filter_map(|(r, k)| k.then_some(r)).collect()
}


// keep updating: rows keep their places, new processes go at the end (in sort order among
// themselves), exited ones drop out as they would. In tree mode it is the sibling order that holds
// (the tree is built from the frozen list, children in list order). A new sort or the tree toggle
// unfreezes.
/// Updates the frozen places `ranks` for `sorted` (every row, filtered or not, in sort order, so a
/// filter change moves nothing): rows gone lose their place, new rows get the next places in sort order.
fn refreeze(ranks: &mut HashMap<ProcKey, usize>, sorted: &[ProcRow<'_>]) {
    let present: HashSet<ProcKey> = sorted.iter().map(ProcRow::key).collect();
    ranks.retain(|k, _| present.contains(k));
    let mut next = ranks.values().max().map_or(0, |m| m + 1);
    for r in sorted {
        ranks.entry(r.key()).or_insert_with(|| {
            next += 1;
            next - 1
        });
    }
}

/// Puts `list` into the frozen order of `ranks` (stable: rows without a place keep their order, last).
fn frozen_order(ranks: &HashMap<ProcKey, usize>, list: &mut [ProcRow<'_>]) {
    list.sort_by_key(|r| ranks.get(&r.key()).copied().unwrap_or(usize::MAX));
}

fn hidden(s: &Settings, c: Col) -> bool {
    c != Col::Name && s.process_table_hidden_columns.iter().any(|h| h == c.id())
}

/// exited-row wash alpha below which the row shows the default background
const WASH_GONE: f64 = 0.02;

fn mix(a: Rgba, b: Rgba, t: f64) -> Color {
    color(a.lerp(b, t as f32))
}

fn fit(text: &str, w: u16, right: bool) -> String {
    let w = usize::from(w);
    let n = text.chars().count();
    let s: String = if n > w {
        let mut s: String = text.chars().take(w.saturating_sub(1)).collect();
        if w > 0 {
            s.push('…');
        }
        s
    } else {
        text.to_string()
    };
    if right { format!("{s:>w$}") } else { format!("{s:<w$}") }
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    )
}

fn inside(r: Rect, col: u16, row: u16) -> bool {
    col >= r.x && col < r.right() && row >= r.y && row < r.bottom()
}

impl Processes {
    /// Visible columns for these settings, in display order.
    pub fn columns(&self, s: &Settings) -> Vec<Col> {
        Col::ALL
            .into_iter()
            .filter(|c| *c == Col::Name || (!hidden(s, *c) && !self.absent.contains(c)))
            .collect()
    }

    /// Keys in display order (after the last build).
    pub fn order(&self) -> Vec<ProcKey> {
        self.order.iter().map(|e| e.key).collect()
    }

    pub fn selected(&self) -> Option<ProcKey> {
        self.selected
    }

    pub fn match_count(&self) -> usize {
        self.matches
    }

    /// Whether the row order is frozen (`f`).
    pub fn frozen(&self) -> bool {
        self.frozen.is_some()
    }

    /// Rebuilds the display order from `frame`; returns the rows aligned with it.
    fn build<'f>(&mut self, frame: Option<&'f EngineFrame>, s: &Settings, filter: &str) -> Vec<ProcRow<'f>> {
        let Some(fr) = frame else {
            self.order.clear();
            self.total = 0;
            self.matches = 0;
            return Vec::new();
        };
        let hide = (!s.show_self_in_reports).then(std::process::id);
        let all = rows(&fr.snapshot, &fr.derived, true, hide);
        let sort = core_sort(s);
        self.now_ns = fr.derived.timestamp_ns;
        self.total = all.iter().filter(|r| !r.is_exited()).count();
        self.absent = Col::ALL
            .into_iter()
            .filter(|c| !all.is_empty() && all.iter().all(|r| c.state(r).is_some_and(columns::absent)))
            .collect();
        // a new sort reorders everything; the next ranking only seeds the glow. The ranking is
        // over all rows, so a filter does not change it and does not reseed.
        // freezing and unfreezing reorder at once too
        let glow_key = (sort, self.frozen.is_some());
        if self.glow_key != Some(glow_key) {
            self.glow.reseed();
            self.glow_key = Some(glow_key);
            self.glow_gen = None;
        }
        if let Some(ranks) = &mut self.frozen {
            let mut sorted = all.clone();
            sort_rows(&mut sorted, sort, true);
            refreeze(ranks, &sorted);
        }
        if self.glow_gen != Some(fr.derived.generation) {
            self.update_glow(&all, sort);
            self.glow_gen = Some(fr.derived.generation);
        }
        let tree_on = tree_enabled(s);
        let filtering = !filter.trim().is_empty();
        let mut list = if tree_on && filtering {
            with_ancestors(all, filter)
        } else {
            filter_rows(all, filter)
        };
        self.matches = list.iter().filter(|r| matches_filter(r.record, filter)).count();
        sort_rows(&mut list, sort, true);
        if let Some(ranks) = &self.frozen {
            frozen_order(ranks, &mut list);
        }
        let (list, order) = if tree_on {
            let tree = Tree::from_rows(&list);
            if let Some(k) = self.reveal
                && let Some(i) = list
                    .iter()
                    .position(|r| r.key() == k)
                    .or_else(|| list.iter().position(|r| r.key().pid == k.pid))
            {
                let mut p = tree.parent[i];
                while let Some(pi) = p {
                    self.collapsed.remove(&list[pi].key());
                    p = tree.parent[pi];
                }
            }
            let flat = tree.flatten(|i| self.collapsed.contains(&list[i].key()));
            let order = flat
                .iter()
                .map(|&(i, depth)| Entry {
                    key: list[i].key(),
                    depth,
                    parent: tree.parent[i].map(|p| list[p].key()),
                    has_children: !tree.children[i].is_empty(),
                    exited: list[i].is_exited(),
                    context: filtering && !matches_filter(list[i].record, filter),
                })
                .collect();
            (flat.iter().map(|&(i, _)| list[i]).collect(), order)
        } else {
            let order = list
                .iter()
                .map(|r| Entry {
                    key: r.key(),
                    depth: 0,
                    parent: None,
                    has_children: false,
                    exited: r.is_exited(),
                    context: false,
                })
                .collect();
            (list, order)
        };
        self.order = order;
        if let Some(k) = self.reveal {
            let hit = self
                .order
                .iter()
                .find(|e| e.key == k)
                .or_else(|| self.order.iter().find(|e| e.key.pid == k.pid));
            if let Some(e) = hit {
                self.selected = Some(e.key);
                self.reveal = None;
            }
        }
        self.sync_selection();
        list
    }

    fn update_glow(&mut self, all: &[ProcRow<'_>], sort: Sort) {
        let mut ranked = all.to_vec();
        sort_rows(&mut ranked, sort, true);
        // frozen, the ranking is the order shown: rows do not move, so nothing climbs; a newcomer
        // goes to the end, out of the top window
        if let Some(ranks) = &self.frozen {
            frozen_order(ranks, &mut ranked);
        }
        let keys: Vec<ProcKey> = ranked.iter().filter(|r| !r.is_exited()).map(ProcRow::key).collect();
        // the first ranking only seeds, so the first table does not light up
        self.glow.update(&keys, self.now_ns);
    }

    fn glow_alpha(&self, key: &ProcKey, now_ns: u64) -> f64 {
        self.glow.alpha(key, now_ns)
    }

    /// Keeps the selection on its key; falls back to the same index when the row is gone.
    fn sync_selection(&mut self) {
        let len = self.order.len();
        if len == 0 {
            self.nav.selected = 0;
            return;
        }
        match self.selected.and_then(|k| self.order.iter().position(|e| e.key == k)) {
            Some(i) => self.nav.selected = i,
            None => {
                self.nav.selected = self.nav.selected.min(len - 1);
                self.selected = Some(self.order[self.nav.selected].key);
            }
        }
    }

    fn select_index(&mut self, i: usize) {
        if let Some(e) = self.order.get(i) {
            self.nav.selected = i;
            self.selected = Some(e.key);
        }
    }

    fn move_by(&mut self, d: isize) {
        self.nav.move_by(d, self.order.len());
        self.select_index(self.nav.selected);
    }

    fn page_rows(&self) -> isize {
        self.nav.area.height.max(1) as isize
    }

    fn current(&self) -> Option<Entry> {
        self.order.get(self.nav.selected).copied()
    }

    fn cycle_sort(&mut self, s: &mut Settings, delta: isize) {
        let cols: Vec<Col> = self.columns(s).into_iter().filter(|c| c.sort().is_some()).collect();
        if cols.is_empty() {
            return;
        }
        let cur = Col::of_sort(core_sort(s).column);
        let i = cols.iter().position(|c| *c == cur).map_or(0, |i| i as isize);
        let next = cols[(i + delta).rem_euclid(cols.len() as isize) as usize];
        self.sort_by(s, next, false);
    }

    /// Sorts by `col`; `toggle` reverses when it is already the sort column (header click).
    fn sort_by(&mut self, s: &mut Settings, col: Col, toggle: bool) {
        let Some(column) = col.sort() else {
            return;
        };
        // a new sort re-sorts: no longer frozen
        self.frozen = None;
        let cur = core_sort(s);
        let direction = if toggle && cur.column == column {
            match cur.direction {
                SortDirection::Ascending => SortDirection::Descending,
                SortDirection::Descending => SortDirection::Ascending,
            }
        } else if col.text_sort() {
            SortDirection::Ascending
        } else {
            SortDirection::Descending
        };
        set_sort(s, column, direction);
    }

    fn toggle_node(&mut self, e: Entry, expand: Option<bool>) -> bool {
        if !e.has_children {
            return false;
        }
        let is_collapsed = self.collapsed.contains(&e.key);
        match expand {
            Some(true) if is_collapsed => self.collapsed.remove(&e.key),
            Some(false) if !is_collapsed => self.collapsed.insert(e.key),
            None if is_collapsed => self.collapsed.remove(&e.key),
            None => self.collapsed.insert(e.key),
            _ => false,
        }
    }

    /// Asks for confirmation (terminate / kill) or queues the action at once (suspend / resume).
    fn request(&mut self, action: ProcessAction, ctx: &mut EventCtx) {
        let Some(e) = self.current() else {
            return;
        };
        if e.exited {
            ctx.notice = Some(REUSED.into());
            return;
        }
        let name = ctx
            .frame
            .and_then(|f| f.snapshot.process_records().iter().find(|r| ProcKey::of(r) == e.key))
            .and_then(|r| r.name.shown())
            .unwrap_or_else(|| e.key.pid.to_string());
        match action {
            ProcessAction::Terminate | ProcessAction::Kill => {
                self.confirm = Some(Confirm {
                    action,
                    key: e.key,
                    name,
                });
            }
            _ => send(action, e.key, ctx),
        }
    }

    fn answer(&mut self, yes: bool, ctx: &mut EventCtx) {
        if let Some(c) = self.confirm.take()
            && yes
        {
            send(c.action, c.key, ctx);
        }
    }

    fn copy(&self, ctx: &mut EventCtx) {
        let Some(e) = self.current() else {
            return;
        };
        if !self.clipboard {
            ctx.notice = Some("Clipboard not available in this terminal".into());
            return;
        }
        let Some(row) = ctx.frame.and_then(|f| {
            let hide = (!ctx.settings.show_self_in_reports).then(std::process::id);
            rows(&f.snapshot, &f.derived, true, hide)
                .into_iter()
                .find(|r| r.key() == e.key)
                .map(|r| {
                    self.columns(ctx.settings)
                        .iter()
                        .map(|c| c.text(&r))
                        .collect::<Vec<_>>()
                        .join("\t")
                })
        }) else {
            return;
        };
        ctx.effects.push(Effect::Clipboard(row));
        ctx.notice = Some("Copied process row".into());
    }

    fn toggle_column(&mut self, s: &mut Settings, i: usize) {
        let Some(&c) = Col::ALL.get(i) else {
            return;
        };
        if c == Col::Name {
            return;
        }
        if hidden(s, c) {
            s.process_table_hidden_columns.retain(|h| h != c.id());
        } else {
            s.process_table_hidden_columns.push(c.id().to_string());
            s.process_table_hidden_columns
                .sort_by_key(|h| Col::from_id(h).map_or(usize::MAX, |c| c as usize));
        }
    }

    fn act(&mut self, name: &str, ctx: &mut EventCtx) -> bool {
        if self.confirm.is_some() {
            match name {
                "confirm" | "inspector" | "copy" => self.answer(true, ctx),
                "cancel" => self.answer(false, ctx),
                _ => return false,
            }
            return true;
        }
        if let Some(cur) = self.popup {
            let n = Col::ALL.len();
            match name {
                "up" => self.popup = Some(cur.saturating_sub(1)),
                "down" => self.popup = Some((cur + 1).min(n - 1)),
                "home" => self.popup = Some(0),
                "end" => self.popup = Some(n - 1),
                "inspector" | "toggle" => self.toggle_column(ctx.settings, cur),
                "cancel" | "columns" => self.popup = None,
                _ => return false,
            }
            return true;
        }
        let page = self.page_rows();
        match name {
            "up" => self.move_by(-1),
            "down" => self.move_by(1),
            "page_up" => self.move_by(-page),
            "page_down" => self.move_by(page),
            "home" => self.move_by(isize::MIN / 2),
            "end" => self.move_by(isize::MAX / 2),
            "sort_next" => self.cycle_sort(ctx.settings, 1),
            "sort_prev" => self.cycle_sort(ctx.settings, -1),
            "sort_reverse" => {
                let s = core_sort(ctx.settings);
                self.sort_by(ctx.settings, Col::of_sort(s.column), true);
            }
            "tree" => {
                let on = !tree_enabled(ctx.settings);
                set_tree(ctx.settings, on);
                self.frozen = None;
            }
            "freeze" => {
                self.frozen = match self.frozen {
                    // the order shown now (on_event built it from the current frame); rows not shown
                    // (collapsed, filtered out) get their places after them at the next build
                    None => Some(self.order.iter().enumerate().map(|(i, e)| (e.key, i)).collect()),
                    Some(_) => None,
                };
            }
            "collapse" => {
                let Some(e) = self.current() else {
                    return false;
                };
                if !self.toggle_node(e, Some(false))
                    && let Some(p) = e.parent.and_then(|p| self.order.iter().position(|x| x.key == p))
                {
                    self.select_index(p);
                }
            }
            "expand" => {
                let Some(e) = self.current() else {
                    return false;
                };
                if !self.toggle_node(e, Some(true)) && e.has_children {
                    self.move_by(1);
                }
            }
            "expand_all" => self.collapsed.clear(),
            "collapse_all" => {
                let parents = self.order.iter().filter(|e| e.has_children).map(|e| e.key);
                self.collapsed.extend(parents);
            }
            "end_task" => self.request(ProcessAction::Terminate, ctx),
            "force_quit" => self.request(ProcessAction::Kill, ctx),
            "suspend" => self.request(ProcessAction::Suspend, ctx),
            "resume" => self.request(ProcessAction::Resume, ctx),
            "copy" => self.copy(ctx),
            "inspector" => self.inspector = !self.inspector,
            "columns" => self.popup = Some(0),
            "cancel" => {
                if !self.inspector {
                    return false;
                }
                self.inspector = false;
            }
            _ => return false,
        }
        true
    }

    fn on_mouse(&mut self, m: &MouseEvent, ctx: &mut EventCtx) -> bool {
        let left_down = m.kind == MouseKind::Down && m.button == MouseButton::Left;
        if self.confirm.is_some() {
            if left_down && let Some(&(yes, _)) = self.buttons.iter().find(|(_, r)| inside(*r, m.col, m.row)) {
                self.answer(yes, ctx);
                return true;
            }
            return false;
        }
        if self.popup.is_some() {
            let r = self.popup_rows;
            if inside(r, m.col, m.row) {
                let i = usize::from(m.row - r.y);
                match m.kind {
                    MouseKind::Down if m.button == MouseButton::Left => {
                        self.popup = Some(i);
                        self.toggle_column(ctx.settings, i);
                    }
                    MouseKind::ScrollUp => return self.act("up", ctx),
                    MouseKind::ScrollDown => return self.act("down", ctx),
                    _ => return false,
                }
                return true;
            }
            if left_down {
                self.popup = None;
                return true;
            }
            return false;
        }
        if left_down && let Some(&(col, _)) = self.header.iter().find(|(_, r)| inside(*r, m.col, m.row)) {
            self.sort_by(ctx.settings, col, true);
            return true;
        }
        let len = self.order.len();
        if left_down
            && let Some(i) = self.nav.row_at(m.col, m.row, len)
            && let Some(&(_, from, to)) = self.twisty.iter().find(|(y, _, _)| *y == m.row)
            && m.col >= from
            && m.col < to
        {
            self.select_index(i);
            let e = self.order[i];
            self.toggle_node(e, None);
            return true;
        }
        let changed = self.nav.on_mouse(m, len);
        if changed {
            self.select_index(self.nav.selected);
        }
        changed
    }

    fn draw_table(&mut self, f: &mut Frame, area: Rect, list: &[ProcRow<'_>], ctx: &Ctx) {
        let t = ctx.theme;
        let p = &t.palette;
        let cols = columns::layout(&self.columns(ctx.settings), area.width);
        let [head, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        let sort = core_sort(ctx.settings);
        self.header.clear();
        let mut spans = Vec::new();
        for (i, &(c, x, w)) in cols.iter().enumerate() {
            let arrow = match (c.sort() == Some(sort.column), sort.direction) {
                // frozen: the column no longer orders the rows
                (true, _) if self.frozen.is_some() => " ■",
                (true, SortDirection::Ascending) => " ▲",
                (true, SortDirection::Descending) => " ▼",
                _ => "",
            };
            let style = if arrow.is_empty() { t.label() } else { t.highlight() };
            if i > 0 {
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(
                fit(&format!("{}{arrow}", c.title()), w, c.right_aligned()),
                style,
            ));
            self.header.push((c, Rect::new(head.x + x, head.y, w, 1)));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), head);

        self.nav.layout(self.order.len(), body);
        self.twisty.clear();
        let glow_on = ctx.settings.highlight_process_updates;
        let now = self.now_ns;
        let draw_ns = ctx.now_ns;
        self.animating = glow_on && self.glow.active(draw_ns);
        let mut lines = Vec::new();
        let visible = self
            .order
            .iter()
            .zip(list)
            .enumerate()
            .skip(self.nav.offset)
            .take(usize::from(body.height));
        for (n, (i, (e, row))) in visible.enumerate() {
            let y = body.y + n as u16;
            let selected = i == self.nav.selected;
            let mut style = t.value().bg(t.bg());
            let mut name_style = None;
            if e.context {
                style = style.fg(color(p.caption));
            } else if row.is_exited() {
                let a = row.exited_alpha(now);
                // a spent wash falls back to the default bg rather than an opaque shadow band
                let bg = if a > WASH_GONE {
                    mix(p.shadow, p.ramp[2], a)
                } else {
                    t.bg()
                };
                style = style.fg(color(p.caption)).bg(bg);
            } else if glow_on && !(selected && ctx.focused) {
                // the glow tints the name text, never the row background
                let a = self.glow_alpha(&e.key, draw_ns);
                if a > 0.0 {
                    name_style = Some(Style::new().fg(mix(p.title_light, p.title_top, a)));
                }
            }
            if selected && ctx.focused {
                style = t.selection();
            }
            let mut spans = Vec::new();
            for (ci, &(c, x, w)) in cols.iter().enumerate() {
                if ci > 0 {
                    spans.push(Span::raw(" "));
                }
                let mut text = c.text(row);
                if c == Col::Name && tree_enabled(ctx.settings) {
                    let indent = "  ".repeat(e.depth.min(12));
                    let mark = match (e.has_children, self.collapsed.contains(&e.key)) {
                        (true, true) => "▸ ",
                        (true, false) => "▾ ",
                        _ => "  ",
                    };
                    let from = area.x + x + indent.chars().count() as u16;
                    if e.has_children {
                        self.twisty.push((y, from, from + 2));
                    }
                    text = format!("{indent}{mark}{text}");
                }
                let cell = fit(&text, w, c.right_aligned());
                if c == Col::Path
                    && self.hyperlinks
                    && ctx.focused
                    && row.record.path.is_ok()
                    && row.record.path.value.starts_with('/')
                    && cell.is_ascii()
                    && !cell.contains('…')
                {
                    self.links.push(Link {
                        x: area.x + x,
                        y,
                        url: columns::file_url(&row.record.path.value),
                        text: cell.clone(),
                        style,
                    });
                }
                match name_style {
                    Some(s) if c == Col::Name => spans.push(Span::styled(cell, s)),
                    _ => spans.push(Span::raw(cell)),
                }
            }
            lines.push(Line::from(spans).style(style));
        }
        f.render_widget(Paragraph::new(lines).style(t.panel()), body);
        // leave link cells to the OSC 8 overlay (same text, so later diffs stay right)
        let buf = f.buffer_mut();
        for l in &self.links {
            for dx in 0..l.text.chars().count() as u16 {
                let pos = (l.x + dx, l.y);
                if buf.area.contains(pos.into()) {
                    buf[pos].set_diff_option(CellDiffOption::Skip);
                }
            }
        }
    }

    fn draw_inspector(&self, f: &mut Frame, area: Rect, row: Option<&ProcRow<'_>>, t: &Theme) {
        let block = t.block("Inspector");
        let inner = block.inner(area);
        f.render_widget(Clear, area);
        f.render_widget(block, area);
        let Some(row) = row else {
            f.render_widget(Paragraph::new(Span::styled("No process selected", t.label())), inner);
            return;
        };
        let fields = inspector_fields(row);
        let h = usize::from(inner.height.max(1));
        let ncols = fields.len().div_ceil(h).max(1);
        let cw = (inner.width / ncols as u16).max(1);
        let label_w = 13u16;
        for (i, (label, value)) in fields.iter().enumerate() {
            let (c, r) = (i / h, i % h);
            let x = inner.x + c as u16 * cw;
            if x >= inner.right() {
                break;
            }
            let rect = Rect::new(x, inner.y + r as u16, cw.min(inner.right().saturating_sub(x)), 1);
            let line = Line::from(vec![
                Span::styled(fit(label, label_w, false), t.label()),
                Span::styled(fit(value, cw.saturating_sub(label_w + 1), false), t.value()),
            ]);
            f.render_widget(Paragraph::new(line), rect);
        }
    }

    fn draw_popup(&mut self, f: &mut Frame, area: Rect, s: &Settings, t: &Theme) {
        let cur = self.popup.unwrap_or(0);
        let n = Col::ALL.len() as u16;
        let r = centered(area, 32, n + 2);
        let block = t.block("Columns");
        let inner = block.inner(r);
        f.render_widget(Clear, r);
        f.render_widget(block, r);
        self.popup_rows = inner;
        let lines: Vec<Line> = Col::ALL
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                let mark = if hidden(s, c) { "[ ]" } else { "[x]" };
                let note = if c == Col::Name {
                    " (always)"
                } else if self.absent.contains(&c) {
                    " (n/a)"
                } else {
                    ""
                };
                let style = if i == cur { t.selection() } else { t.value() };
                Line::styled(format!("{mark} {}{note}", c.title()), style)
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_confirm(&mut self, f: &mut Frame, area: Rect, c: &Confirm, t: &Theme) {
        let r = centered(area, 60, 9);
        let block = t.block(&c.title());
        let inner = block.inner(r);
        f.render_widget(Clear, r);
        f.render_widget(block, r);
        let [who, msg, keys] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(1), Constraint::Length(1)]).areas(inner);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(c.name.clone(), t.highlight()),
                Span::styled(format!(" (PID {})", c.key.pid), t.label()),
            ])),
            who,
        );
        f.render_widget(
            Paragraph::new(Span::styled(c.message(), t.value())).wrap(Wrap { trim: true }),
            msg,
        );
        let yes = format!("[ {} (y) ]", c.verb());
        let no = "[ Cancel (n) ]".to_string();
        let yw = yes.chars().count() as u16;
        let nw = no.chars().count() as u16;
        let x0 = keys.x + keys.width.saturating_sub(yw + nw + 2);
        let yes_r = Rect::new(x0, keys.y, yw.min(keys.width), 1);
        let no_r = Rect::new(x0 + yw + 2, keys.y, nw.min(keys.right().saturating_sub(x0 + yw + 2)), 1);
        f.render_widget(Paragraph::new(Span::styled(yes, t.selection())), yes_r);
        f.render_widget(Paragraph::new(Span::styled(no, t.highlight())), no_r);
        self.buttons = vec![(true, yes_r), (false, no_r)];
    }
}

fn send(action: ProcessAction, key: ProcKey, ctx: &mut EventCtx) {
    // early refusal for rows already gone; the provider re-reads the start time before acting
    let live = ctx
        .frame
        .is_some_and(|f| f.snapshot.process_records().iter().any(|r| ProcKey::of(r) == key));
    if live {
        ctx.process_action(key, action);
    } else {
        ctx.notice = Some(REUSED.into());
    }
}

fn opt<T>(v: &Value<T>, f: impl FnOnce(&T) -> String) -> Option<String> {
    (!columns::absent(&v.state)).then(|| columns::shown(v, f))
}

/// Every available field of a row.
fn inspector_fields(row: &ProcRow<'_>) -> Vec<(String, String)> {
    let r = row.record;
    let m = row.metrics;
    let bytes = |b: &u64| format::bytes(*b as f64);
    let count = |n: &u64| n.to_string();
    let int = |n: &i32| n.to_string();
    let fields: Vec<(&str, Option<String>)> = vec![
        ("Name", Some(columns::shown(&r.name, String::clone))),
        ("PID", Some(r.pid.to_string())),
        ("Parent", opt(&r.ppid, u32::to_string)),
        ("User", opt(&r.user, String::clone)),
        ("UID", opt(&r.uid, u32::to_string)),
        ("Status", Some(r.status.label().to_string())),
        ("Path", opt(&r.path, String::clone)),
        ("Command line", opt(&r.cmdline, String::clone)),
        ("Architecture", opt(&r.arch, String::clone)),
        ("Started", opt(&r.started_at_unix_ns, |ns| columns::utc(*ns))),
        ("App", r.app_group.as_ref().map(|g| g.name.clone())),
        ("CPU", opt(&m.cpu, |v| format::percent(*v))),
        ("CPU smoothed", opt(&m.cpu_smoothed, |v| format::percent(*v))),
        ("CPU time", opt(&m.cpu_time_ns, |ns| columns::duration(*ns))),
        ("User time", opt(&r.user_time_ns, |ns| columns::duration(*ns))),
        ("Kernel time", opt(&r.kernel_time_ns, |ns| columns::duration(*ns))),
        ("Memory", opt(&r.mem, bytes)),
        ("Resident", opt(&r.mem_resident, bytes)),
        ("Peak", opt(&r.mem_peak, bytes)),
        ("Private", opt(&r.mem_private, bytes)),
        ("Virtual", opt(&r.mem_virtual, bytes)),
        ("Shared", opt(&r.mem_shared, bytes)),
        ("Swap", opt(&r.mem_swap, bytes)),
        ("Threads", opt(&m.threads, count)),
        ("Page faults", opt(&r.page_faults, count)),
        ("Disk read", opt(&m.disk_read_rate, |v| format::byte_rate(*v))),
        ("Disk write", opt(&m.disk_write_rate, |v| format::byte_rate(*v))),
        ("Read ops", opt(&r.io_read_ops, count)),
        ("Write ops", opt(&r.io_write_ops, count)),
        ("Other ops", opt(&r.io_other_ops, count)),
        ("Handles", opt(&r.handles, count)),
        ("Priority", opt(&r.priority, int)),
        ("Nice", opt(&r.nice, int)),
        ("Session", opt(&r.session, u32::to_string)),
    ];
    fields
        .into_iter()
        .filter_map(|(l, v)| v.map(|v| (l.to_string(), v)))
        .collect()
}

/// `412` or `—`.
fn count_text(v: Option<&Value<u64>>) -> String {
    v.and_then(Value::shown)
        .map_or_else(|| MISSING.to_string(), |n| n.to_string())
}

impl Page for Processes {
    fn title(&self) -> &'static str {
        "Processes"
    }

    fn slug(&self) -> &'static str {
        SLUG
    }

    fn bindings(&self) -> Vec<Binding> {
        use KeyCode as K;
        let b = |chords: &[Chord], name: &'static str, d: &'static str| {
            Binding::new(chords, Action::Page(name), d, Context::Page(SLUG))
        };
        vec![
            b(
                &[Chord::key(K::Up), Chord::ch('k')],
                "up",
                "Processes: select previous row",
            ),
            b(
                &[Chord::key(K::Down), Chord::ch('j')],
                "down",
                "Processes: select next row",
            ),
            b(&[Chord::key(K::PageUp)], "page_up", "Processes: page up"),
            b(&[Chord::key(K::PageDown)], "page_down", "Processes: page down"),
            b(&[Chord::key(K::Home), Chord::ch('g')], "home", "Processes: first row"),
            b(&[Chord::key(K::End), Chord::ch('G')], "end", "Processes: last row"),
            b(&[Chord::ch('s')], "sort_next", "Processes: sort by next column"),
            b(&[Chord::ch('S')], "sort_prev", "Processes: sort by previous column"),
            b(&[Chord::ch('R')], "sort_reverse", "Processes: reverse sort direction"),
            b(&[Chord::ch('f')], "freeze", "Processes: freeze / unfreeze row order"),
            b(&[Chord::ch('T')], "tree", "Processes: tree / flat view"),
            b(
                &[Chord::key(K::Left)],
                "collapse",
                "Processes: collapse row / go to parent",
            ),
            b(&[Chord::key(K::Right)], "expand", "Processes: expand row"),
            b(&[Chord::ch(']')], "expand_all", "Processes: expand all"),
            b(&[Chord::ch('[')], "collapse_all", "Processes: collapse all"),
            b(
                &[Chord::key(K::Delete), Chord::ch('e')],
                "end_task",
                "Processes: end task",
            ),
            b(
                &[Chord::shift(K::Delete), Chord::ch('K')],
                "force_quit",
                "Processes: force quit",
            ),
            b(&[Chord::ch('z')], "suspend", "Processes: suspend"),
            b(&[Chord::ch('Z')], "resume", "Processes: resume"),
            b(&[Chord::ch('y')], "copy", "Processes: copy row to clipboard"),
            b(&[Chord::key(K::Enter)], "inspector", "Processes: show / hide inspector"),
            b(&[Chord::ch('H')], "columns", "Processes: show / hide columns"),
            b(&[Chord::ch(' ')], "toggle", "Processes: toggle column (column list)"),
            b(&[Chord::key(K::Esc)], "cancel", "Processes: close dialog / inspector"),
        ]
    }

    fn on_event(&mut self, event: &PageEvent, ctx: &mut EventCtx) -> bool {
        self.build(ctx.frame, ctx.settings, ctx.filter);
        match event {
            PageEvent::Action(name) => self.act(name, ctx),
            PageEvent::Key(k) => {
                if self.confirm.is_some() && matches!(k.code, KeyCode::Char('n' | 'N')) {
                    self.answer(false, ctx);
                    return true;
                }
                if self.confirm.is_some() && k.code == KeyCode::Char('Y') {
                    self.answer(true, ctx);
                    return true;
                }
                let bindings = self.bindings();
                let name = Chord::from_event(k)
                    .and_then(|c| keymap::lookup(&bindings, &Context::Page(SLUG), &c))
                    .and_then(|b| match b.action {
                        Action::Page(n) => Some(n),
                        _ => None,
                    });
                name.is_some_and(|n| self.act(n, ctx))
            }
            PageEvent::Mouse(m) => self.on_mouse(m, ctx),
        }
    }

    fn reveal(&mut self, target: &Target) -> bool {
        let Target::Process(key) = target else {
            return false;
        };
        self.reveal = Some(*key);
        self.selected = Some(*key);
        self.popup = None;
        self.confirm = None;
        self.order.iter().any(|e| e.key == *key)
    }

    fn selected_target(&self, _settings: &Settings) -> Option<Target> {
        self.selected.map(Target::Process)
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &mut Ctx) {
        self.clipboard = ctx.caps.clipboard_osc52;
        self.hyperlinks = ctx.caps.hyperlinks;
        self.links.clear();
        let t = ctx.theme.clone();
        let block = t.block(self.title());
        let inner = block.inner(area);
        f.render_widget(block, area);
        let list = self.build(ctx.frame, ctx.settings, ctx.filter);
        let insp_h = if self.inspector && inner.height >= 12 {
            (inner.height / 2).min(12)
        } else if self.inspector {
            inner.height / 2
        } else {
            0
        };
        let [info, table, insp] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(insp_h)]).areas(inner);

        let d = ctx.frame.map(|fr| &fr.derived);
        let sort = core_sort(ctx.settings);
        let arrow = match sort.direction {
            SortDirection::Ascending => "▲",
            SortDirection::Descending => "▼",
        };
        let mut spans = vec![
            Span::styled("Processes ", t.label()),
            Span::styled(count_text(d.map(|d| &d.process_count)), t.value()),
            Span::styled("  Threads ", t.label()),
            Span::styled(count_text(d.map(|d| &d.thread_count)), t.value()),
            Span::styled("  Shown ", t.label()),
            Span::styled(self.order.len().to_string(), t.value()),
        ];
        if !ctx.filter.trim().is_empty() {
            spans.push(Span::styled("  Matches ", t.label()));
            spans.push(Span::styled(self.matches.to_string(), t.highlight()));
        }
        spans.push(Span::styled("  Sort ", t.label()));
        spans.push(Span::styled(
            format!("{} {arrow}", Col::of_sort(sort.column).title()),
            t.value(),
        ));
        spans.push(Span::styled(
            if tree_enabled(ctx.settings) { "  Tree" } else { "  Flat" },
            t.accent(),
        ));
        if self.frozen.is_some() {
            // the page's own state, so on its info line (beside Sort) rather than the app's status bar
            spans.push(Span::styled("  ■ ORDER FROZEN", t.warning()));
        }
        if ctx.frame.is_none() {
            spans = vec![Span::styled("Waiting for first sample", t.label())];
        } else if ctx.frame.is_some_and(|fr| !fr.snapshot.processes.has_value()) {
            let state = ctx
                .frame
                .map_or(State::Unavailable, |fr| fr.snapshot.processes.state.clone());
            spans.push(Span::styled(format!("  Process list {}", state.name()), t.warning()));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), info);

        self.draw_table(f, table, &list, ctx);
        if insp.height > 0 {
            let row = list.get(self.nav.selected);
            self.draw_inspector(f, insp, row, &t);
        }
        if self.popup.is_some() {
            self.draw_popup(f, area, ctx.settings, &t);
        } else {
            self.popup_rows = Rect::default();
        }
        if let Some(c) = self.confirm.clone() {
            self.draw_confirm(f, area, &c, &t);
        } else {
            self.buttons.clear();
        }
        if self.popup.is_some() || self.confirm.is_some() {
            // overlays cover the table; plain cells again, no links
            let buf = f.buffer_mut();
            for l in std::mem::take(&mut self.links) {
                for dx in 0..l.text.chars().count() as u16 {
                    let pos = (l.x + dx, l.y);
                    if buf.area.contains(pos.into()) {
                        buf[pos].set_diff_option(CellDiffOption::None);
                    }
                }
            }
        }
    }

    fn animating(&self) -> bool {
        self.animating
    }

    fn overlays(&self) -> Vec<Overlay> {
        self.links
            .iter()
            .map(|l| Overlay::Link {
                col: l.x,
                row: l.y,
                text: l.text.clone(),
                url: l.url.clone(),
                style: l.style,
            })
            .collect()
    }
}
