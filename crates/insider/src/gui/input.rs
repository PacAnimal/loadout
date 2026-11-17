//! winit keyboard, mouse and wheel input → `insider_kitty::Event`, the same events the kitty parser
//! produces, so the app's keymap and mouse handling apply unchanged.

use insider_kitty::{Event, KeyCode, KeyEvent, KeyKind, Modifiers, MouseButton, MouseEvent, MouseKind};
use winit::event::{ElementState, MouseButton as WinitButton, MouseScrollDelta};
use winit::keyboard::{Key, ModifiersState, NamedKey};

pub fn modifiers(m: ModifiersState) -> Modifiers {
    Modifiers {
        shift: m.shift_key(),
        alt: m.alt_key(),
        ctrl: m.control_key(),
        super_: m.super_key(),
        ..Modifiers::NONE
    }
}

/// Key code of a winit logical key; `None` for keys the app has no use for.
pub fn key_code(key: &Key) -> Option<KeyCode> {
    let named = match key {
        Key::Character(s) => {
            let c = s.chars().next()?;
            // ctrl+letter may arrive as its control character
            let c = match c as u32 {
                1..=26 => char::from(c as u8 + b'a' - 1),
                _ => c,
            };
            return Some(KeyCode::Char(c.to_lowercase().next().unwrap_or(c)));
        }
        Key::Named(n) => n,
        _ => return None,
    };
    Some(match named {
        NamedKey::Enter => KeyCode::Enter,
        NamedKey::Escape => KeyCode::Esc,
        NamedKey::Backspace => KeyCode::Backspace,
        NamedKey::Tab => KeyCode::Tab,
        NamedKey::Space => KeyCode::Char(' '),
        NamedKey::Insert => KeyCode::Insert,
        NamedKey::Delete => KeyCode::Delete,
        NamedKey::ArrowLeft => KeyCode::Left,
        NamedKey::ArrowRight => KeyCode::Right,
        NamedKey::ArrowUp => KeyCode::Up,
        NamedKey::ArrowDown => KeyCode::Down,
        NamedKey::PageUp => KeyCode::PageUp,
        NamedKey::PageDown => KeyCode::PageDown,
        NamedKey::Home => KeyCode::Home,
        NamedKey::End => KeyCode::End,
        NamedKey::CapsLock => KeyCode::CapsLock,
        NamedKey::ScrollLock => KeyCode::ScrollLock,
        NamedKey::NumLock => KeyCode::NumLock,
        NamedKey::PrintScreen => KeyCode::PrintScreen,
        NamedKey::Pause => KeyCode::Pause,
        NamedKey::ContextMenu => KeyCode::Menu,
        NamedKey::F1 => KeyCode::F(1),
        NamedKey::F2 => KeyCode::F(2),
        NamedKey::F3 => KeyCode::F(3),
        NamedKey::F4 => KeyCode::F(4),
        NamedKey::F5 => KeyCode::F(5),
        NamedKey::F6 => KeyCode::F(6),
        NamedKey::F7 => KeyCode::F(7),
        NamedKey::F8 => KeyCode::F(8),
        NamedKey::F9 => KeyCode::F(9),
        NamedKey::F10 => KeyCode::F(10),
        NamedKey::F11 => KeyCode::F(11),
        NamedKey::F12 => KeyCode::F(12),
        _ => return None,
    })
}

/// One key transition. `text` is what the key typed (winit's `KeyEvent::text`); control
/// characters are dropped and releases carry none, as with kitty's keyboard protocol.
pub fn key_event(key: &Key, text: Option<&str>, state: ElementState, repeat: bool, mods: Modifiers) -> Option<Event> {
    let code = key_code(key)?;
    let kind = match (state, repeat) {
        (ElementState::Released, _) => KeyKind::Release,
        (ElementState::Pressed, true) => KeyKind::Repeat,
        (ElementState::Pressed, false) => KeyKind::Press,
    };
    let mut ev = KeyEvent::new(code, mods).with_kind(kind);
    let text = text
        .or(match key {
            Key::Named(NamedKey::Space) => Some(" "),
            _ => None,
        })
        .filter(|t| !t.is_empty() && !t.chars().any(char::is_control));
    if kind != KeyKind::Release
        && let Some(t) = text
    {
        ev = ev.with_text(t);
        if let (KeyCode::Char(_), Some(c)) = (code, t.chars().next())
            && mods.shift
        {
            ev.shifted = Some(KeyCode::Char(c));
        }
    }
    Some(Event::Key(ev))
}

pub fn button(b: WinitButton) -> MouseButton {
    match b {
        WinitButton::Left => MouseButton::Left,
        WinitButton::Right => MouseButton::Right,
        WinitButton::Middle => MouseButton::Middle,
        WinitButton::Back => MouseButton::Extra(8),
        WinitButton::Forward => MouseButton::Extra(9),
        WinitButton::Other(n) => MouseButton::Extra(n.min(255) as u8),
    }
}

/// Pointer position in device px → (x, y, col, row); negative positions clamp to 0.
pub fn locate(pos: (f64, f64), cell: (u16, u16)) -> (u32, u32, u16, u16) {
    let px = |v: f64| {
        if v.is_finite() {
            v.max(0.0).min(f64::from(u32::MAX)) as u32
        } else {
            0
        }
    };
    let (x, y) = (px(pos.0), px(pos.1));
    let col = x / u32::from(cell.0.max(1));
    let row = y / u32::from(cell.1.max(1));
    (
        x,
        y,
        u16::try_from(col).unwrap_or(u16::MAX),
        u16::try_from(row).unwrap_or(u16::MAX),
    )
}

/// Pointer and button state between winit events.
#[derive(Clone, Debug, Default)]
pub struct Mouse {
    pub pos: (f64, f64),
    pub mods: Modifiers,
    /// held buttons, most recent last
    held: Vec<MouseButton>,
    /// fractional wheel travel in lines, per axis
    wheel: (f64, f64),
}

impl Mouse {
    fn event(&self, kind: MouseKind, button: MouseButton, cell: (u16, u16)) -> Event {
        let (x, y, col, row) = locate(self.pos, cell);
        Event::Mouse(MouseEvent {
            kind,
            button,
            x,
            y,
            pixel: true,
            col,
            row,
            modifiers: self.mods,
        })
    }

    /// The pointer moved to `pos` device px: a drag while a button is held, else a move.
    pub fn moved(&mut self, pos: (f64, f64), cell: (u16, u16)) -> Event {
        self.pos = pos;
        match self.held.last() {
            Some(&b) => self.event(MouseKind::Drag, b, cell),
            None => self.event(MouseKind::Move, MouseButton::None, cell),
        }
    }

    pub fn button(&mut self, b: WinitButton, state: ElementState, cell: (u16, u16)) -> Event {
        let b = button(b);
        self.held.retain(|&h| h != b);
        match state {
            ElementState::Pressed => {
                self.held.push(b);
                self.event(MouseKind::Down, b, cell)
            }
            ElementState::Released => self.event(MouseKind::Up, b, cell),
        }
    }

    /// Wheel travel → one scroll event per whole line; pixel deltas count `line_px` per line.
    pub fn wheel(&mut self, delta: MouseScrollDelta, line_px: f64, cell: (u16, u16)) -> Vec<Event> {
        let (dx, dy) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (f64::from(x), f64::from(y)),
            MouseScrollDelta::PixelDelta(p) => (p.x / line_px.max(1.0), p.y / line_px.max(1.0)),
        };
        // a reversal drops the leftover travel, so a whole line the other way always scrolls
        let add = |acc: &mut f64, d: f64| {
            if *acc * d < 0.0 {
                *acc = 0.0;
            }
            *acc += d;
        };
        add(&mut self.wheel.0, dx);
        add(&mut self.wheel.1, dy);
        let mut out = Vec::new();
        let mut drain = |acc: &mut f64, pos: MouseKind, neg: MouseKind| {
            while acc.abs() >= 1.0 {
                let kind = if *acc > 0.0 { pos } else { neg };
                out.push(self_event(self.pos, self.mods, kind, cell));
                *acc -= acc.signum();
            }
        };
        // positive y reveals content above: scroll up
        drain(&mut self.wheel.1, MouseKind::ScrollUp, MouseKind::ScrollDown);
        drain(&mut self.wheel.0, MouseKind::ScrollLeft, MouseKind::ScrollRight);
        out
    }

    /// Focus lost: buttons let go outside the window are never reported, so release every held
    /// one now; returns their `Up` events, most recent first.
    pub fn release_all(&mut self, cell: (u16, u16)) -> Vec<Event> {
        let held = std::mem::take(&mut self.held);
        held.into_iter()
            .rev()
            .map(|b| self.event(MouseKind::Up, b, cell))
            .collect()
    }
}

fn self_event(pos: (f64, f64), mods: Modifiers, kind: MouseKind, cell: (u16, u16)) -> Event {
    let m = Mouse {
        pos,
        mods,
        ..Mouse::default()
    };
    m.event(kind, MouseButton::None, cell)
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalPosition;

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    fn press(key: &Key, text: Option<&str>, mods: Modifiers) -> KeyEvent {
        match key_event(key, text, ElementState::Pressed, false, mods) {
            Some(Event::Key(k)) => k,
            other => panic!("{other:?}"),
        }
    }

    fn shift() -> Modifiers {
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        }
    }

    #[test]
    fn named_keys() {
        let cases = [
            (NamedKey::ArrowUp, KeyCode::Up),
            (NamedKey::ArrowDown, KeyCode::Down),
            (NamedKey::ArrowLeft, KeyCode::Left),
            (NamedKey::ArrowRight, KeyCode::Right),
            (NamedKey::Home, KeyCode::Home),
            (NamedKey::End, KeyCode::End),
            (NamedKey::PageUp, KeyCode::PageUp),
            (NamedKey::PageDown, KeyCode::PageDown),
            (NamedKey::Enter, KeyCode::Enter),
            (NamedKey::Escape, KeyCode::Esc),
            (NamedKey::Tab, KeyCode::Tab),
            (NamedKey::Backspace, KeyCode::Backspace),
            (NamedKey::Delete, KeyCode::Delete),
            (NamedKey::F1, KeyCode::F(1)),
            (NamedKey::F12, KeyCode::F(12)),
        ];
        for (n, code) in cases {
            assert_eq!(key_code(&Key::Named(n)), Some(code), "{n:?}");
        }
        assert_eq!(key_code(&Key::Named(NamedKey::Shift)), None);
        // shift+tab is tab with shift, which the keymap reads as back-tab
        let k = press(&Key::Named(NamedKey::Tab), Some("\t"), shift());
        assert_eq!((k.code, k.modifiers.shift, k.text), (KeyCode::Tab, true, None));
    }

    #[test]
    fn text_and_modifiers() {
        let k = press(&ch("q"), Some("q"), Modifiers::NONE);
        assert_eq!(
            (k.code, k.text.as_deref(), k.kind),
            (KeyCode::Char('q'), Some("q"), KeyKind::Press)
        );
        let k = press(&ch("P"), Some("P"), shift());
        assert_eq!((k.code, k.text.as_deref()), (KeyCode::Char('p'), Some("P")));
        assert_eq!(k.shifted, Some(KeyCode::Char('P')));
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        };
        // ctrl+c as a control character
        let k = press(&ch("\u{3}"), Some("\u{3}"), ctrl);
        assert_eq!((k.code, k.text, k.modifiers.ctrl), (KeyCode::Char('c'), None, true));
        let k = press(&Key::Named(NamedKey::Space), None, Modifiers::NONE);
        assert_eq!((k.code, k.text.as_deref()), (KeyCode::Char(' '), Some(" ")));
        let chord = crate::keymap::Chord::from_event(&press(&ch("?"), Some("?"), shift())).unwrap();
        assert_eq!(chord, crate::keymap::Chord::ch('?'));
    }

    #[test]
    fn press_repeat_release() {
        let kind = |state, repeat| match key_event(&ch("j"), Some("j"), state, repeat, Modifiers::NONE) {
            Some(Event::Key(k)) => (k.kind, k.text),
            other => panic!("{other:?}"),
        };
        assert_eq!(kind(ElementState::Pressed, false), (KeyKind::Press, Some("j".into())));
        assert_eq!(kind(ElementState::Pressed, true), (KeyKind::Repeat, Some("j".into())));
        assert_eq!(kind(ElementState::Released, false), (KeyKind::Release, None));
    }

    #[test]
    fn modifier_state() {
        let m =
            modifiers(ModifiersState::SHIFT | ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SUPER);
        assert!(m.shift && m.ctrl && m.alt && m.super_);
        assert_eq!(modifiers(ModifiersState::empty()), Modifiers::NONE);
    }

    fn mouse(e: Event) -> MouseEvent {
        match e {
            Event::Mouse(m) => m,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn mouse_cells_and_pixels() {
        let cell = (8, 17);
        assert_eq!(locate((0.0, 0.0), cell), (0, 0, 0, 0));
        assert_eq!(locate((15.9, 33.0), cell), (15, 33, 1, 1));
        assert_eq!(locate((-4.0, f64::NAN), cell), (0, 0, 0, 0));
        let mut m = Mouse::default();
        let mv = mouse(m.moved((20.0, 40.0), cell));
        assert_eq!(
            (mv.kind, mv.button, mv.col, mv.row, mv.x, mv.pixel),
            (MouseKind::Move, MouseButton::None, 2, 2, 20, true)
        );
        let down = mouse(m.button(WinitButton::Left, ElementState::Pressed, cell));
        assert_eq!(
            (down.kind, down.button, down.col),
            (MouseKind::Down, MouseButton::Left, 2)
        );
        let drag = mouse(m.moved((30.0, 40.0), cell));
        assert_eq!(
            (drag.kind, drag.button, drag.col),
            (MouseKind::Drag, MouseButton::Left, 3)
        );
        let up = mouse(m.button(WinitButton::Left, ElementState::Released, cell));
        assert_eq!((up.kind, up.button), (MouseKind::Up, MouseButton::Left));
        assert_eq!(mouse(m.moved((30.0, 40.0), cell)).kind, MouseKind::Move);
        assert_eq!(
            mouse(m.button(WinitButton::Right, ElementState::Pressed, cell)).button,
            MouseButton::Right
        );
        m.button(WinitButton::Left, ElementState::Pressed, cell);
        let ups: Vec<(MouseKind, MouseButton, u16)> = m
            .release_all(cell)
            .into_iter()
            .map(mouse)
            .map(|e| (e.kind, e.button, e.col))
            .collect();
        assert_eq!(
            ups,
            [
                (MouseKind::Up, MouseButton::Left, 3),
                (MouseKind::Up, MouseButton::Right, 3)
            ]
        );
        assert!(m.release_all(cell).is_empty(), "nothing held any more");
        assert_eq!(mouse(m.moved((1.0, 1.0), cell)).kind, MouseKind::Move);
    }

    #[test]
    fn focus_loss_ends_a_sidebar_drag() {
        let fonts = crate::gui::font::Fonts::load().unwrap();
        let m = fonts.metrics(1.0);
        let cell = m.cell();
        let caps = crate::gui::screen::caps(&m, (1000, 600), [0; 3]);
        let mut app = crate::app::App::new(crate::settings::Settings::default(), caps, None);
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        t.draw(|f| app.draw(f, &insider_core::History::default())).unwrap();
        let side = app.areas.sidebar;
        let handle = side.x + side.width - 1;
        let at = |col: u16, row: u16| {
            (
                f64::from(col) * f64::from(cell.0) + 1.0,
                f64::from(row) * f64::from(cell.1) + 1.0,
            )
        };
        let mut mouse = Mouse::default();
        app.on_event(mouse.moved(at(handle, side.y + 5), cell));
        app.on_event(mouse.button(WinitButton::Left, ElementState::Pressed, cell));
        assert!(app.dragging_sidebar);
        app.on_event(mouse.moved(at(handle + 3, side.y + 5), cell));
        for ev in mouse.release_all(cell) {
            app.on_event(ev);
        }
        assert!(!app.dragging_sidebar, "the lost release still ends the drag");
    }

    #[test]
    fn wheel_lines_and_pixels() {
        let cell = (8, 17);
        let mut m = Mouse::default();
        m.moved((9.0, 18.0), cell);
        let kinds = |v: Vec<Event>| v.into_iter().map(|e| mouse(e).kind).collect::<Vec<_>>();
        assert_eq!(
            kinds(m.wheel(MouseScrollDelta::LineDelta(0.0, 2.0), 17.0, cell)),
            [MouseKind::ScrollUp; 2]
        );
        assert_eq!(
            kinds(m.wheel(MouseScrollDelta::LineDelta(0.0, -1.0), 17.0, cell)),
            [MouseKind::ScrollDown]
        );
        let px = |y| MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, y));
        assert!(
            m.wheel(px(-10.0), 17.0, cell).is_empty(),
            "less than a line accumulates"
        );
        assert_eq!(kinds(m.wheel(px(-10.0), 17.0, cell)), [MouseKind::ScrollDown]);
        assert_eq!(
            kinds(m.wheel(MouseScrollDelta::LineDelta(1.0, 0.0), 17.0, cell)),
            [MouseKind::ScrollLeft]
        );
        let up = m.wheel(MouseScrollDelta::LineDelta(0.0, 1.0), 17.0, cell);
        assert_eq!(up.len(), 1, "a reversal is not eaten by leftover travel: {up:?}");
        let e = mouse(up[0].clone());
        assert_eq!((e.kind, e.col, e.row, e.pixel), (MouseKind::ScrollUp, 1, 1, true));
    }
}
