//! Settings page: every v0.1 setting, changed in place and saved at once.

use loadout_kitty::{KeyCode, MouseKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::page::{Ctx, EventCtx, ListNav, Page, PageEvent};
use crate::settings::{GROUPS, Item};

/// One display row: a group heading or an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Group(&'static str),
    Item(Item),
}

fn rows() -> Vec<Row> {
    let mut v = Vec::new();
    for (name, items) in GROUPS {
        v.push(Row::Group(name));
        v.extend(items.iter().map(|i| Row::Item(*i)));
    }
    v
}

#[derive(Debug, Default)]
pub struct SettingsPage {
    /// index among items (headings are skipped)
    nav: ListNav,
    offset: usize,
    rows_area: Rect,
}

impl SettingsPage {
    pub fn selected_item(&self) -> Item {
        Item::all().nth(self.nav.selected).unwrap_or(Item::DisplayMode)
    }

    fn row_of_item(index: usize) -> usize {
        rows()
            .iter()
            .enumerate()
            .filter(|(_, r)| matches!(r, Row::Item(_)))
            .nth(index)
            .map_or(0, |(i, _)| i)
    }

    fn item_at_row(row: usize) -> Option<usize> {
        let rows = rows();
        match rows.get(row)? {
            Row::Group(_) => None,
            Row::Item(_) => Some(rows[..row].iter().filter(|r| matches!(r, Row::Item(_))).count()),
        }
    }
}

/// Columns of a row's selection marker, and where its value starts.
const MARKER_W: u16 = 2;
const VALUE_COL: u16 = MARKER_W + 34;

/// A row's value between its step arrows.
fn value_text(item: Item, s: &crate::settings::Settings) -> String {
    format!("‹ {} ›", item.value(s))
}

impl Page for SettingsPage {
    fn title(&self) -> &'static str {
        "Settings"
    }

    fn slug(&self) -> &'static str {
        "settings"
    }

    fn on_event(&mut self, event: &PageEvent, ctx: &mut EventCtx) -> bool {
        let n = Item::all().count();
        match event {
            PageEvent::Key(k) => match k.code {
                KeyCode::Up | KeyCode::Char('k') => self.nav.move_by(-1, n),
                KeyCode::Down | KeyCode::Char('j') => self.nav.move_by(1, n),
                KeyCode::Home => self.nav.selected = 0,
                KeyCode::End => self.nav.selected = n - 1,
                KeyCode::Left | KeyCode::Char('h') => self.selected_item().adjust(ctx.settings, -1),
                KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter | KeyCode::Char(' ') => {
                    self.selected_item().adjust(ctx.settings, 1)
                }
                _ => return false,
            },
            PageEvent::Mouse(m) => {
                let a = self.rows_area;
                let inside = m.col >= a.x && m.col < a.x + a.width && m.row >= a.y && m.row < a.y + a.height;
                if !inside {
                    return false;
                }
                match m.kind {
                    MouseKind::ScrollDown => self.nav.move_by(3, n),
                    MouseKind::ScrollUp => self.nav.move_by(-3, n),
                    MouseKind::Down => {
                        let row = self.offset + usize::from(m.row - a.y);
                        let Some(i) = Self::item_at_row(row) else {
                            return false;
                        };
                        // the value's ‹ half steps down, its › half up; elsewhere a click selects, then steps up
                        let value_x = a.x + VALUE_COL;
                        let value_w = value_text(Item::all().nth(i).unwrap(), ctx.settings).chars().count() as u16;
                        let was = self.nav.selected;
                        self.nav.selected = i;
                        if (value_x..value_x + value_w).contains(&m.col) {
                            let delta = if m.col < value_x + value_w / 2 { -1 } else { 1 };
                            self.selected_item().adjust(ctx.settings, delta);
                        } else if i == was {
                            self.selected_item().adjust(ctx.settings, 1);
                        }
                    }
                    _ => return false,
                }
            }
            PageEvent::Action(_) => return false,
        }
        true
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &mut Ctx) {
        let block = ctx.theme.page_block(self.title());
        let inner = block.inner(area);
        f.render_widget(block, area);
        let [list, hint] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
        let t = ctx.theme;
        let rows = rows();
        let h = usize::from(list.height).max(1);
        let sel_row = Self::row_of_item(self.nav.selected);
        if sel_row < self.offset {
            self.offset = sel_row.saturating_sub(1);
        } else if sel_row >= self.offset + h {
            self.offset = sel_row + 1 - h;
        }
        self.offset = self.offset.min(rows.len().saturating_sub(h));
        self.rows_area = list;
        let label_w = usize::from(VALUE_COL - MARKER_W);
        let lines: Vec<Line> = rows
            .iter()
            .enumerate()
            .skip(self.offset)
            .take(h)
            .map(|(i, r)| match r {
                Row::Group(name) => Line::from(vec![
                    Span::styled("── ", t.border()),
                    Span::styled(name.to_uppercase(), t.accent()),
                    Span::styled(" ──", t.border()),
                ]),
                Row::Item(item) => {
                    let selected = i == sel_row;
                    let marker = if selected { "▸ " } else { "  " };
                    let value = value_text(*item, ctx.settings);
                    let base = if selected && ctx.focused {
                        t.selection()
                    } else {
                        t.panel()
                    };
                    let mut spans = vec![
                        Span::styled(marker, base.patch(t.highlight())),
                        Span::styled(format!("{:<label_w$}", item.label()), base.patch(t.label())),
                        Span::styled(value, base.patch(t.value())),
                    ];
                    if *item == Item::WindowBlur && ctx.window_blur == Some(false) && ctx.settings.window_blur > 0 {
                        spans.push(Span::styled(" not available on this desktop", t.ghost()));
                    }
                    Line::from(spans)
                }
            })
            .collect();
        f.render_widget(Paragraph::new(lines), list);
        let path = crate::settings::default_path().map_or_else(String::new, |p| p.display().to_string());
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("↑↓ select  ←→/Enter change  ", t.label()),
                Span::styled(path, t.ghost()),
            ])),
            hint,
        );
    }
}
