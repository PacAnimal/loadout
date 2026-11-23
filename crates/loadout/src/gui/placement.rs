//! Where the window opens: the placement it last had under the same monitor configuration
//! (settings `windowPlacements`).

use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use winit::monitor::MonitorHandle;
use winit::window::{Window, WindowAttributes};

use crate::settings::WindowPlacement;

/// One monitor as the configuration key sees it: name, physical origin and size, scale.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

/// The monitors as the event loop or a window lists them.
pub fn monitors(handles: impl Iterator<Item = MonitorHandle>) -> Vec<Monitor> {
    handles
        .map(|m| {
            let (p, s) = (m.position(), m.size());
            Monitor {
                name: m.name().unwrap_or_else(|| "?".into()),
                x: p.x,
                y: p.y,
                width: s.width,
                height: s.height,
                scale: m.scale_factor(),
            }
        })
        .collect()
}

/// The monitor configuration as a settings key: every monitor's name, size, origin and scale, in a
/// fixed order, so the same displays in the same arrangement give the same key.
pub fn config_key(monitors: &[Monitor]) -> String {
    let mut parts: Vec<String> = monitors
        .iter()
        .map(|m| format!("{} {}x{}@{},{}*{:.2}", m.name, m.width, m.height, m.x, m.y, m.scale))
        .collect();
    parts.sort();
    parts.join("|")
}

/// macOS places windows in points; the other window systems in device px.
const LOGICAL: bool = cfg!(target_os = "macos");

/// The window as winit reports it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Observed {
    /// outer position in the window system's units; `None` where it hides positions
    pub position: Option<(i32, i32)>,
    /// inner size in logical px
    pub size: (u32, u32),
    pub minimized: bool,
    pub maximized: bool,
    pub fullscreen: bool,
}

pub fn observe(window: &Window) -> Observed {
    let scale = window.scale_factor();
    let position = window.outer_position().ok().map(|p| {
        if LOGICAL {
            let p: LogicalPosition<i32> = p.to_logical(scale);
            (p.x, p.y)
        } else {
            (p.x, p.y)
        }
    });
    let size: LogicalSize<u32> = window.inner_size().to_logical(scale);
    Observed {
        position,
        size: (size.width, size.height),
        minimized: window.is_minimized() == Some(true),
        maximized: window.is_maximized(),
        fullscreen: window.fullscreen().is_some(),
    }
}

/// The placement to save for the window as it is `now`, given the one saved before (`prev`, same
/// monitor configuration). Nothing while minimised or fullscreen: those are no place to come back to. A
/// maximised window keeps the normal bounds saved before, so un-maximising returns to them; a window
/// system that hides positions keeps the position known before.
pub fn worth_saving(now: &Observed, prev: Option<&WindowPlacement>) -> Option<WindowPlacement> {
    if now.minimized || now.fullscreen || now.size.0 == 0 || now.size.1 == 0 {
        return None;
    }
    let normal = WindowPlacement {
        position: now.position.or(prev.and_then(|p| p.position)),
        width: now.size.0,
        height: now.size.1,
        maximized: false,
    };
    Some(match (now.maximized, prev) {
        (false, _) => normal,
        (true, Some(p)) => WindowPlacement { maximized: true, ..*p },
        (true, None) => WindowPlacement {
            maximized: true,
            ..normal
        },
    })
}

/// `attrs` opening at placement `p`. Outside macOS the position is set at creation, so a maximised
/// window maximises on the monitor it was on; macOS takes a creation position for the content area on
/// the main screen, so there [`move_to`] places it once it exists.
pub fn apply(attrs: WindowAttributes, p: &WindowPlacement) -> WindowAttributes {
    let attrs = attrs
        .with_inner_size(LogicalSize::new(p.width, p.height))
        .with_maximized(p.maximized);
    match p.position {
        Some((x, y)) if !LOGICAL => attrs.with_position(PhysicalPosition::new(x, y)),
        _ => attrs,
    }
}

/// macOS: moves `window` to placement `p`'s position (the frame, on any screen).
pub fn move_to(window: &Window, p: &WindowPlacement) {
    if let Some((x, y)) = p.position.filter(|_| LOGICAL) {
        window.set_outer_position(LogicalPosition::new(x, y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(name: &str, x: i32, w: u32) -> Monitor {
        Monitor {
            name: name.into(),
            x,
            y: 0,
            width: w,
            height: 1440,
            scale: 1.0,
        }
    }

    #[test]
    fn the_key_names_the_arrangement_not_the_listing_order() {
        let a = monitor("DELL", 0, 2560);
        let b = monitor("LG", 2560, 1440);
        assert_eq!(config_key(&[a.clone(), b.clone()]), config_key(&[b.clone(), a.clone()]));
        assert_eq!(config_key(std::slice::from_ref(&a)), "DELL 2560x1440@0,0*1.00");
        // another arrangement, another scale or another set of displays is another key
        let moved = monitor("LG", -1440, 1440);
        assert_ne!(config_key(&[a.clone(), b.clone()]), config_key(&[a.clone(), moved]));
        let hidpi = Monitor {
            scale: 2.0,
            ..b.clone()
        };
        assert_ne!(config_key(&[a.clone(), b.clone()]), config_key(&[a.clone(), hidpi]));
        assert_ne!(config_key(&[a.clone(), b]), config_key(&[a]));
    }

    fn window(position: Option<(i32, i32)>) -> Observed {
        Observed {
            position,
            size: (1280, 800),
            minimized: false,
            maximized: false,
            fullscreen: false,
        }
    }

    fn placed(position: Option<(i32, i32)>, (width, height): (u32, u32), maximized: bool) -> WindowPlacement {
        WindowPlacement {
            position,
            width,
            height,
            maximized,
        }
    }

    #[test]
    fn a_normal_window_is_saved_as_it_is() {
        let prev = placed(Some((5, 5)), (900, 600), false);
        let want = Some(placed(Some((40, 60)), (1280, 800), false));
        assert_eq!(worth_saving(&window(Some((40, 60))), Some(&prev)), want);
        assert_eq!(worth_saving(&window(Some((40, 60))), None), want);
    }

    #[test]
    fn minimised_and_fullscreen_windows_are_not_saved() {
        // a minimised win32 window reports -32000,-32000 and 0x0
        let minimised = Observed {
            position: Some((-32000, -32000)),
            size: (0, 0),
            minimized: true,
            ..window(None)
        };
        assert_eq!(worth_saving(&minimised, None), None);
        let fullscreen = Observed {
            fullscreen: true,
            ..window(Some((0, 0)))
        };
        assert_eq!(worth_saving(&fullscreen, None), None);
    }

    #[test]
    fn a_maximised_window_keeps_its_normal_bounds() {
        let maximised = Observed {
            position: Some((-8, -8)),
            size: (2560, 1380),
            maximized: true,
            ..window(None)
        };
        let prev = placed(Some((300, 200)), (1280, 800), false);
        assert_eq!(
            worth_saving(&maximised, Some(&prev)),
            Some(placed(Some((300, 200)), (1280, 800), true))
        );
        // nothing saved before: the maximised bounds, marked maximised
        assert_eq!(
            worth_saving(&maximised, None),
            Some(placed(Some((-8, -8)), (2560, 1380), true))
        );
    }

    #[test]
    fn a_hidden_position_keeps_the_one_known_before() {
        // Wayland: no position, so one an X11 session saved under the same key survives
        let prev = placed(Some((300, 200)), (900, 600), false);
        assert_eq!(
            worth_saving(&window(None), Some(&prev)),
            Some(placed(Some((300, 200)), (1280, 800), false))
        );
        assert_eq!(
            worth_saving(&window(None), None),
            Some(placed(None, (1280, 800), false))
        );
    }
}
