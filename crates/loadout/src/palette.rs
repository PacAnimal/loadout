//! Command palette: a text input over every action in the keymap, fuzzy-filtered.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::keymap::{Action, Binding, Context};
use crate::theme::Theme;

/// Subsequence score of `query` in `text`, case-insensitive. `None` when not a subsequence.
/// Consecutive runs and word starts score higher; earlier and shorter matches win ties.
pub fn fuzzy_score(query: &str, text: &str) -> Option<i64> {
    let q: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let mut score = 0i64;
    let mut qi = 0;
    let mut prev: Option<usize> = None;
    let mut first = None;
    for (i, c) in t.iter().enumerate() {
        if qi == q.len() {
            break;
        }
        if *c != q[qi] {
            continue;
        }
        let word_start = i == 0 || !t[i - 1].is_alphanumeric();
        score += 1;
        if word_start {
            score += 8;
        }
        if prev == Some(i.wrapping_sub(1)) {
            score += 5;
        } else if let Some(p) = prev {
            score -= ((i - p) as i64).min(5);
        }
        first.get_or_insert(i);
        prev = Some(i);
        qi += 1;
    }
    if qi < q.len() {
        return None;
    }
    Some(score * 16 - first.unwrap_or(0) as i64 - t.len() as i64 / 8)
}

/// One palette row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub action: Action,
    pub description: &'static str,
    pub hint: String,
}

#[derive(Clone, Debug, Default)]
pub struct CommandPalette {
    pub query: String,
    pub selected: usize,
    /// rows area of the last draw, for clicks
    pub rows_area: Rect,
}

impl CommandPalette {
    /// Entries matching the query, best first; ties keep table order. Only global bindings and
    /// those of `page` are offered: a page action runs on the current page.
    pub fn matches(&self, bindings: &[Binding], page: &Context) -> Vec<Entry> {
        let mut seen = std::collections::HashSet::new();
        let mut scored: Vec<(i64, usize, Entry)> = bindings
            .iter()
            .filter(|b| b.context == Context::Global || &b.context == page)
            .filter(|b| b.action != Action::Palette && b.action != Action::CloseOverlay)
            .filter(|b| seen.insert(b.action.clone()))
            .enumerate()
            .filter_map(|(i, b)| {
                let s = fuzzy_score(&self.query, b.description)?;
                Some((
                    s,
                    i,
                    Entry {
                        action: b.action.clone(),
                        description: b.description,
                        hint: b.hint(),
                    },
                ))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, _, e)| e).collect()
    }

    pub fn move_by(&mut self, delta: isize, len: usize) {
        if len == 0 {
            self.selected = 0;
        } else {
            self.selected = self.selected.saturating_add_signed(delta).min(len - 1);
        }
    }

    pub fn input(&mut self, text: &str) {
        self.query.push_str(text);
        self.selected = 0;
    }

    pub fn backspace(&mut self) {
        self.query.pop();
        self.selected = 0;
    }

    /// Row index under a cell.
    pub fn row_at(&self, col: u16, row: u16) -> Option<usize> {
        let a = self.rows_area;
        (col >= a.x && col < a.x + a.width && row >= a.y && row < a.y + a.height).then(|| usize::from(row - a.y))
    }

    pub fn draw(&mut self, f: &mut Frame, screen: Rect, bindings: &[Binding], page: &Context, theme: &Theme) {
        let entries = self.matches(bindings, page);
        self.selected = self.selected.min(entries.len().saturating_sub(1));
        let w = screen.width.min(64).max(20.min(screen.width));
        let h = (entries.len() as u16 + 3)
            .min(screen.height.saturating_sub(4))
            .max(3.min(screen.height));
        let area = Rect {
            x: screen.x + (screen.width - w) / 2,
            y: screen.y + screen.height / 6,
            width: w,
            height: h,
        }
        .intersection(screen);
        f.render_widget(Clear, area);
        let block = theme.block("Command");
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height == 0 {
            return;
        }
        let input = Line::from(vec![
            Span::styled("› ", theme.accent()),
            Span::styled(self.query.clone(), theme.highlight()),
            Span::styled("▏", theme.accent()),
        ]);
        f.render_widget(Paragraph::new(input), Rect { height: 1, ..inner });
        let rows = Rect {
            y: inner.y + 1,
            height: inner.height.saturating_sub(1),
            ..inner
        };
        self.rows_area = rows;
        let skip = self.selected.saturating_sub(usize::from(rows.height).saturating_sub(1));
        self.rows_area.y = rows.y;
        let width = usize::from(rows.width);
        let lines: Vec<Line> = entries
            .iter()
            .enumerate()
            .skip(skip)
            .take(usize::from(rows.height))
            .map(|(i, e)| {
                let style = if i == self.selected {
                    theme.selection()
                } else {
                    theme.panel()
                };
                let hint_w = e.hint.chars().count();
                let desc_w = width.saturating_sub(hint_w + 1);
                Line::from(vec![
                    Span::styled(format!("{:<desc_w$}", e.description), style.patch(theme.value())),
                    Span::styled(format!(" {}", e.hint), style.patch(theme.label())),
                ])
            })
            .collect();
        f.render_widget(Paragraph::new(lines), rows);
    }

    /// The entry a click on (col,row) hits, accounting for scrolling.
    pub fn entry_at(&self, col: u16, row: u16, bindings: &[Binding], page: &Context) -> Option<Entry> {
        let r = self.row_at(col, row)?;
        let skip = self
            .selected
            .saturating_sub(usize::from(self.rows_area.height).saturating_sub(1));
        self.matches(bindings, page).into_iter().nth(skip + r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::{Chord, global_bindings};

    #[test]
    fn subsequence_required() {
        assert!(fuzzy_score("qt", "Quit").is_some());
        assert!(fuzzy_score("tq", "Quit").is_none());
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        assert!(fuzzy_score("QUIT", "quit").is_some());
    }

    #[test]
    fn word_starts_and_runs_win() {
        let a = fuzzy_score("np", "Next page").unwrap();
        let b = fuzzy_score("np", "Snap up").unwrap();
        assert!(a > b, "{a} {b}");
        let run = fuzzy_score("ref", "Refresh now").unwrap();
        let spread = fuzzy_score("ref", "Run every frame").unwrap();
        assert!(run > spread);
    }

    #[test]
    fn palette_ranks_and_filters() {
        let g = global_bindings();
        let mut p = CommandPalette::default();
        let all = p.matches(&g, &Context::Global);
        assert!(all.iter().all(|e| e.action != Action::Palette));
        assert_eq!(all.first().map(|e| e.action.clone()), Some(Action::NextPage));
        p.input("quit");
        let m = p.matches(&g, &Context::Global);
        assert_eq!(m[0].action, Action::Quit);
        assert!(m[0].hint.contains("Ctrl+Q"));
        p.query = "settings".into();
        assert_eq!(p.matches(&g, &Context::Global)[0].action, Action::GoPage(3));
        p.query = "zzzz".into();
        assert!(p.matches(&g, &Context::Global).is_empty());
    }

    #[test]
    fn palette_offers_only_current_page_actions() {
        let mut g = global_bindings();
        g.push(Binding::new(
            &[Chord::ch('x')],
            Action::Page("up"),
            "Processes: select previous row",
            Context::Page("processes"),
        ));
        let p = CommandPalette {
            query: "proc".into(),
            ..CommandPalette::default()
        };
        assert_eq!(p.matches(&g, &Context::Page("summary"))[0].action, Action::GoPage(2));
        assert_eq!(p.matches(&g, &Context::Page("processes"))[0].action, Action::Page("up"));
    }
}
