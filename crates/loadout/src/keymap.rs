//! The single key binding table. Help overlay and command palette are generated from it.

use loadout_kitty::{KeyCode, KeyEvent, KeyKind};

/// A key plus modifiers. Printable keys without ctrl/alt/super are stored as the produced
/// character with no shift flag, so `+`, `?` and `Q` match on any layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub code: KeyCode,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_: bool,
}

impl Chord {
    pub const fn key(code: KeyCode) -> Self {
        Self {
            code,
            ctrl: false,
            alt: false,
            shift: false,
            super_: false,
        }
    }

    pub const fn ch(c: char) -> Self {
        Self::key(KeyCode::Char(c))
    }

    pub const fn ctrl(code: KeyCode) -> Self {
        Self {
            ctrl: true,
            ..Self::key(code)
        }
    }

    pub const fn ctrl_ch(c: char) -> Self {
        Self::ctrl(KeyCode::Char(c))
    }

    pub const fn shift(code: KeyCode) -> Self {
        Self {
            shift: true,
            ..Self::key(code)
        }
    }

    pub const fn ctrl_shift_ch(c: char) -> Self {
        Self {
            ctrl: true,
            shift: true,
            ..Self::key(KeyCode::Char(c))
        }
    }

    /// Normalises a key event; releases and bare modifier keys give `None`.
    pub fn from_event(k: &KeyEvent) -> Option<Chord> {
        if k.kind == KeyKind::Release || matches!(k.code, KeyCode::Modifier(_)) {
            return None;
        }
        let m = k.modifiers.without_locks();
        if let KeyCode::Char(c) = k.code {
            if !m.ctrl && !m.alt && !m.super_ {
                let mut chars = k.text.as_deref().unwrap_or("").chars();
                let produced = match (chars.next(), chars.next()) {
                    (Some(t), None) => t,
                    _ => match (m.shift, k.shifted) {
                        (true, Some(KeyCode::Char(s))) => s,
                        (true, _) => c.to_uppercase().next().unwrap_or(c),
                        _ => c,
                    },
                };
                return Some(Chord::ch(produced));
            }
            let lower = c.to_lowercase().next().unwrap_or(c);
            return Some(Chord {
                code: KeyCode::Char(lower),
                ctrl: m.ctrl,
                alt: m.alt,
                shift: m.shift || c.is_uppercase(),
                super_: m.super_,
            });
        }
        Some(Chord {
            code: k.code,
            ctrl: m.ctrl,
            alt: m.alt,
            shift: m.shift,
            super_: m.super_,
        })
    }

    pub fn label(&self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s.push_str("Ctrl+");
        }
        if self.alt {
            s.push_str("Alt+");
        }
        if self.super_ {
            s.push_str("Super+");
        }
        if self.shift {
            s.push_str("Shift+");
        }
        let name = match self.code {
            KeyCode::Char(' ') => "Space".to_string(),
            KeyCode::Char(c) if self.ctrl || self.alt || self.super_ => c.to_uppercase().collect(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "Enter".into(),
            KeyCode::Esc => "Esc".into(),
            KeyCode::Backspace => "Backspace".into(),
            KeyCode::Tab => "Tab".into(),
            KeyCode::Insert => "Ins".into(),
            KeyCode::Delete => "Del".into(),
            KeyCode::Left => "←".into(),
            KeyCode::Right => "→".into(),
            KeyCode::Up => "↑".into(),
            KeyCode::Down => "↓".into(),
            KeyCode::PageUp => "PgUp".into(),
            KeyCode::PageDown => "PgDn".into(),
            KeyCode::Home => "Home".into(),
            KeyCode::End => "End".into(),
            KeyCode::F(n) => format!("F{n}"),
            other => format!("{other:?}"),
        };
        s.push_str(&name);
        s
    }
}

/// Everything a key, the palette or a click can trigger.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    NextPage,
    PrevPage,
    /// index into the page list
    GoPage(usize),
    Filter,
    Refresh,
    Pause,
    Faster,
    Slower,
    Tint,
    Theme,
    ToggleSidebar,
    ToggleStatusBar,
    Help,
    Palette,
    CloseOverlay,
    Quit,
    /// page-specific action, handled by the page that registered it
    Page(&'static str),
}

/// Where a binding applies. Page bindings win over global ones.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Context {
    Global,
    Page(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub chords: Vec<Chord>,
    pub action: Action,
    pub description: &'static str,
    pub context: Context,
}

impl Binding {
    pub fn new(chords: &[Chord], action: Action, description: &'static str, context: Context) -> Self {
        Self {
            chords: chords.to_vec(),
            action,
            description,
            context,
        }
    }

    /// Key hint: all chords joined.
    pub fn hint(&self) -> String {
        self.chords.iter().map(Chord::label).collect::<Vec<_>>().join(" / ")
    }
}

/// Page titles for go-to-page descriptions; order
pub const PAGE_COUNT: usize = 4;

/// The global table: Ctrl+digits, Ctrl+PageUp/PageDown, Ctrl+, Ctrl+Shift+S, Ctrl+F.
pub fn global_bindings() -> Vec<Binding> {
    use Action as A;
    use KeyCode as K;
    let g = |chords: &[Chord], action: Action, d: &'static str| Binding::new(chords, action, d, Context::Global);
    vec![
        g(
            &[Chord::ctrl(K::PageDown), Chord::key(K::Tab)],
            A::NextPage,
            "Next page",
        ),
        g(
            &[Chord::ctrl(K::PageUp), Chord::shift(K::Tab)],
            A::PrevPage,
            "Previous page",
        ),
        g(&[Chord::ch('1'), Chord::ctrl_ch('1')], A::GoPage(0), "Go to Summary"),
        g(
            &[Chord::ch('2'), Chord::ctrl_ch('2')],
            A::GoPage(1),
            "Go to Performance",
        ),
        g(&[Chord::ch('3'), Chord::ctrl_ch('3')], A::GoPage(2), "Go to Processes"),
        g(
            &[Chord::ch('4'), Chord::ctrl_ch('4'), Chord::ctrl_ch(',')],
            A::GoPage(3),
            "Go to Settings",
        ),
        g(&[Chord::ch('/'), Chord::ctrl_ch('f')], A::Filter, "Filter / find"),
        g(&[Chord::ch('r'), Chord::key(K::F(5))], A::Refresh, "Refresh now"),
        g(&[Chord::ch('p')], A::Pause, "Pause / resume sampling"),
        g(&[Chord::ch('+'), Chord::ch('=')], A::Faster, "Faster update speed"),
        g(&[Chord::ch('-')], A::Slower, "Slower update speed"),
        g(&[Chord::ch('t')], A::Tint, "Cycle display colour"),
        g(&[Chord::ctrl_ch('t')], A::Theme, "Cycle theme"),
        g(&[Chord::ctrl_shift_ch('s')], A::ToggleSidebar, "Show / hide sidebar"),
        g(&[Chord::ctrl_ch('b')], A::ToggleStatusBar, "Show / hide status bar"),
        g(&[Chord::ch('?'), Chord::key(K::F(1))], A::Help, "Keyboard help"),
        g(&[Chord::ch(':'), Chord::ctrl_ch('p')], A::Palette, "Command palette"),
        g(&[Chord::key(K::Esc)], A::CloseOverlay, "Close overlay"),
        g(
            &[Chord::ch('q'), Chord::ctrl_ch('c'), Chord::ctrl_ch('q')],
            A::Quit,
            "Quit",
        ),
    ]
}

/// First binding in `context`, then global, whose chords contain `chord`.
pub fn lookup<'a>(bindings: &'a [Binding], context: &Context, chord: &Chord) -> Option<&'a Binding> {
    let hit = |ctx: &Context| bindings.iter().find(|b| &b.context == ctx && b.chords.contains(chord));
    hit(context).or_else(|| hit(&Context::Global))
}

/// Chords bound more than once within one context.
pub fn duplicates(bindings: &[Binding]) -> Vec<(Context, Chord)> {
    let mut seen = std::collections::HashSet::new();
    let mut dups = Vec::new();
    for b in bindings {
        for c in &b.chords {
            if !seen.insert((b.context.clone(), *c)) {
                dups.push((b.context.clone(), *c));
            }
        }
    }
    dups
}

#[cfg(test)]
mod tests {
    use super::*;
    use loadout_kitty::Modifiers;

    fn ev(code: KeyCode, ctrl: bool, shift: bool) -> KeyEvent {
        KeyEvent::new(
            code,
            Modifiers {
                ctrl,
                shift,
                ..Modifiers::NONE
            },
        )
    }

    #[test]
    fn no_duplicate_chords_in_global() {
        assert!(duplicates(&global_bindings()).is_empty());
    }

    #[test]
    fn duplicates_are_reported() {
        let b = vec![
            Binding::new(&[Chord::ch('x')], Action::Quit, "a", Context::Global),
            Binding::new(&[Chord::ch('x')], Action::Help, "b", Context::Global),
            Binding::new(&[Chord::ch('x')], Action::Help, "c", Context::Page("p")),
        ];
        assert_eq!(duplicates(&b), vec![(Context::Global, Chord::ch('x'))]);
    }

    #[test]
    fn lookup_prefers_page_context() {
        let mut b = global_bindings();
        b.push(Binding::new(
            &[Chord::ch('r')],
            Action::Page("reverse"),
            "Reverse",
            Context::Page("processes"),
        ));
        let r = Chord::ch('r');
        assert_eq!(
            lookup(&b, &Context::Page("processes"), &r).map(|b| &b.action),
            Some(&Action::Page("reverse"))
        );
        assert_eq!(
            lookup(&b, &Context::Page("summary"), &r).map(|b| &b.action),
            Some(&Action::Refresh)
        );
        assert!(lookup(&b, &Context::Global, &Chord::ch('z')).is_none());
    }

    #[test]
    fn chords_from_events() {
        let g = global_bindings();
        let find = |k: KeyEvent| {
            let c = Chord::from_event(&k)?;
            lookup(&g, &Context::Global, &c).map(|b| b.action.clone())
        };
        assert_eq!(
            find(ev(KeyCode::Char('q'), false, false).with_text("q")),
            Some(Action::Quit)
        );
        assert_eq!(find(ev(KeyCode::Char('c'), true, false)), Some(Action::Quit));
        assert_eq!(find(ev(KeyCode::PageDown, true, false)), Some(Action::NextPage));
        assert_eq!(find(ev(KeyCode::Tab, false, true)), Some(Action::PrevPage));
        assert_eq!(find(ev(KeyCode::Char('s'), true, true)), Some(Action::ToggleSidebar));
        assert_eq!(find(ev(KeyCode::Char('2'), true, false)), Some(Action::GoPage(1)));
        assert_eq!(find(ev(KeyCode::Char(','), true, false)), Some(Action::GoPage(3)));
        assert_eq!(find(ev(KeyCode::F(5), false, false)), Some(Action::Refresh));
        // kitty: shift+= with text "+"
        let mut plus = ev(KeyCode::Char('='), false, true);
        plus.shifted = Some(KeyCode::Char('+'));
        assert_eq!(find(plus.clone()), Some(Action::Faster));
        plus.text = Some("+".into());
        assert_eq!(find(plus), Some(Action::Faster));
        assert_eq!(find(ev(KeyCode::Char('/'), true, false)), None);
        let release = ev(KeyCode::Char('q'), false, false).with_kind(KeyKind::Release);
        assert_eq!(Chord::from_event(&release), None);
    }

    #[test]
    fn labels() {
        assert_eq!(Chord::ctrl_shift_ch('s').label(), "Ctrl+Shift+S");
        assert_eq!(Chord::ctrl(KeyCode::PageDown).label(), "Ctrl+PgDn");
        assert_eq!(Chord::ch('?').label(), "?");
        assert_eq!(Chord::shift(KeyCode::Tab).label(), "Shift+Tab");
        let b = &global_bindings()[0];
        assert_eq!(b.hint(), "Ctrl+PgDn / Tab");
    }
}
