//! The Kitty terminal front end: setup and restore, the event-driven loop, and the one place that
//! turns overlays and effects into escapes.

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use loadout_kitty::term::{HYPERLINK_END, TextSize, clipboard_copy, hyperlink_start, pointer_shape, sized_text};
use loadout_kitty::{Caps, Event};
use ratatui::style::{Color, Modifier, Style};

use crate::app::{App, Waits, dispatch, next_wait};
use crate::frontend::{Effect, Overlay};
use crate::session::Session;
use crate::settings::Settings;
use crate::theme::Theme;

/// What wakes the loop besides its own deadlines.
#[derive(Debug)]
pub enum LoopEvent {
    Input(Event),
    /// the engine published a frame or an action result
    Wake,
    /// the input thread ended (read error or hang-up)
    Closed,
}

fn rgb(c: Option<Color>) -> Option<(u8, u8, u8)> {
    match c {
        Some(Color::Rgb(r, g, b)) => Some((r, g, b)),
        _ => None,
    }
}

/// Escapes drawing `overlays` after the ratatui draw.
pub fn write_overlays(out: &mut String, overlays: &[Overlay]) {
    for o in overlays {
        match o {
            Overlay::Text {
                col,
                row,
                scale,
                text,
                style,
            } => {
                out.push_str(&format!("\x1b[{};{}H{}", row + 1, col + 1, text_sgr(style)));
                out.push_str(&sized_text(&TextSize::scaled(*scale), text));
                out.push_str("\x1b[0m");
            }
            Overlay::Link {
                col,
                row,
                text,
                url,
                style,
            } => {
                out.push_str(&format!("\x1b[{};{}H\x1b[0m", row + 1, col + 1));
                if let Some((r, g, b)) = rgb(style.fg) {
                    out.push_str(&format!("\x1b[38;2;{r};{g};{b}m"));
                }
                if let Some((r, g, b)) = rgb(style.bg) {
                    out.push_str(&format!("\x1b[48;2;{r};{g};{b}m"));
                }
                out.push_str(&hyperlink_start(url, None));
                out.push_str(text);
                out.push_str(HYPERLINK_END);
                out.push_str("\x1b[0m");
            }
        }
    }
}

/// One sgr resetting attributes, then bold and truecolour fg / bg as `style` asks.
fn text_sgr(style: &Style) -> String {
    let mut s = String::from("\x1b[0");
    if style.add_modifier.contains(Modifier::BOLD) {
        s.push_str(";1");
    }
    if let Some((r, g, b)) = rgb(style.fg) {
        s.push_str(&format!(";38;2;{r};{g};{b}"));
    }
    if let Some((r, g, b)) = rgb(style.bg) {
        s.push_str(&format!(";48;2;{r};{g};{b}"));
    }
    s.push('m');
    s
}

/// Escapes carrying out `effects`; pointer shapes only where the terminal takes them.
pub fn write_effects(out: &mut String, effects: &[Effect], caps: &Caps) {
    for e in effects {
        match e {
            Effect::Clipboard(text) => out.push_str(&clipboard_copy(text)),
            Effect::Pointer(shape) if caps.pointer_shapes => out.push_str(&pointer_shape(*shape)),
            Effect::Pointer(_) => {}
        }
    }
}

/// The terminal session: setup, the loop, restore.
pub fn run(args: crate::Args) -> io::Result<()> {
    // `--demo` runs on defaults: the settings file is neither read nor written
    let path = crate::settings::default_path().filter(|_| !crate::demo::active());
    let mut loaded = path.as_deref().map(Settings::load).unwrap_or_default();
    let themed = crate::settings::apply_theme_arg(&mut loaded, args.theme.as_deref());
    let theme = Theme::for_settings(&loaded.settings);
    let session = match crate::term::setup(theme.bg_rgb(), theme.text_rgb()) {
        Ok(s) => s,
        Err(e) => {
            crate::term::restore();
            return Err(e);
        }
    };
    let result = run_session(args, loaded, path, session, themed);
    crate::term::restore();
    result
}

fn run_session(
    args: crate::Args,
    loaded: crate::settings::Loaded,
    path: Option<PathBuf>,
    term: crate::term::Session,
    themed: bool,
) -> io::Result<()> {
    use ratatui::Terminal;
    use ratatui::backend::CrosstermBackend;

    let mut caps = term.caps;
    if let Some(ws) = crate::term::winsize() {
        caps.apply_winsize(ws);
    }
    let notice = crate::settings::first_notice(&loaded);
    let mut settings = loaded.settings;
    let overridden = settings.apply_window_overrides(args.transparency, args.blur) | themed;
    let mut app = App::new(settings, caps.clone(), args.page.as_deref());
    app.settings_path = path;
    app.notice = notice;
    if overridden {
        app.save();
    }

    let (tx, rx) = crossbeam_channel::unbounded();
    let waker = tx.clone();
    let mut session = Session::start(
        &app,
        Arc::new(move || {
            let _ = waker.send(LoopEvent::Wake);
        }),
    )?;
    let input = crate::term::Input::start(tx.clone(), caps.use_pixel_mouse().then_some(caps.cell_px).flatten())?;
    for e in term.early_events {
        let _ = tx.send(LoopEvent::Input(e));
    }
    drop(tx);

    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut gfx = crate::gfx::Gfx::new(loadout_kitty::graphics::ImageManager::for_caps(&caps));
    let mut size = crossterm::terminal::size()?;
    app.resize(size.0);
    let mut dirty = true;

    let mut colors = (app.theme.bg_rgb(), app.theme.text_rgb());
    while !app.quit && !crate::term::terminate_requested() {
        if dirty {
            app.now_ns = session.now_ns();
            let backend = terminal.backend_mut();
            if app.caps.sync_output {
                backend.write_all(loadout_kitty::term::SYNC_BEGIN.as_bytes())?;
            }
            // a new theme or tint moves the terminal's default colours with it
            let now = (app.theme.bg_rgb(), app.theme.text_rgb());
            if now != colors {
                colors = now;
                backend.write_all(crate::term::theme_colors(&app.caps, now.0, now.1).as_bytes())?;
            }
            {
                let history = session.history();
                terminal.draw(|f| app.draw(f, &history))?;
            }
            // encode and write are timed together: they pace direct graph uploads
            let started = Instant::now();
            let mut out = gfx.sync_at(&app.slots, &app.theme, started);
            write_overlays(&mut out, &app.overlays());
            if app.caps.sync_output {
                out.push_str(loadout_kitty::term::SYNC_END);
            }
            let backend = terminal.backend_mut();
            backend.write_all(out.as_bytes())?;
            backend.flush()?;
            gfx.after_write(started.elapsed());
            dirty = false;
        }
        dirty |= session.pump(&mut app);
        if !app.effects.is_empty() {
            let mut out = String::new();
            write_effects(&mut out, &std::mem::take(&mut app.effects), &app.caps);
            let backend = terminal.backend_mut();
            backend.write_all(out.as_bytes())?;
            backend.flush()?;
        }

        let wait = next_wait(&Waits {
            now: Instant::now(),
            tick: session.tick_deadline(&app),
            // a graph upload held back for a busy terminal is retried at the animation frame
            animating: app.animating || gfx.needs_sync(),
        });
        let mut closed = false;
        crossbeam_channel::select! {
            recv(rx) -> ev => match ev {
                Ok(ev) => {
                    for ev in std::iter::once(ev).chain(rx.try_iter()) {
                        match ev {
                            LoopEvent::Input(ev) => dirty |= dispatch(&mut app, &mut gfx, ev),
                            LoopEvent::Wake => {}
                            LoopEvent::Closed => closed = true,
                        }
                    }
                }
                Err(_) => closed = true,
            },
            default(wait) => {}
        }
        if closed {
            break;
        }
        dirty |= session.pump(&mut app);
        dirty |= session.tick(&mut app);
        // a running animation redraws on its own frame period, as does a held-back graph upload
        dirty |= app.animating || gfx.needs_sync();
        let resized = crate::term::take_resized() | std::mem::take(&mut app.resize_pending);
        let now_size = crossterm::terminal::size()?;
        if resized || now_size != size {
            size = now_size;
            if let Some(ws) = crate::term::winsize() {
                app.caps.cell_px = ws.cell_px().or(app.caps.cell_px);
            }
            app.resize(size.0);
            input.set_pixel_cell(app.caps.use_pixel_mouse().then_some(app.caps.cell_px).flatten());
            gfx.invalidate_placements();
            terminal.autoresize()?;
            dirty = true;
        }
    }
    let mut out = gfx.clear();
    out.push_str(&crate::gfx::Gfx::delete_all());
    let _ = terminal.backend_mut().write_all(out.as_bytes());
    let _ = terminal.backend_mut().flush();
    drop(input);
    session.shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use loadout_kitty::term::PointerShape;

    #[test]
    fn text_overlay_escapes() {
        let theme = Theme::default();
        let style = theme.bold_on_base(theme.palette.title_top);
        let text = |style| {
            let mut out = String::new();
            write_overlays(
                &mut out,
                &[Overlay::Text {
                    col: 4,
                    row: 2,
                    scale: 5,
                    text: " 42%".into(),
                    style,
                }],
            );
            out
        };
        assert_eq!(
            text(style),
            "\x1b[3;5H\x1b[0;1;38;2;255;224;184m\x1b]66;s=5; 42%\x1b\\\x1b[0m"
        );
        let explicit = Theme::default().with_explicit_bg(true);
        assert!(text(explicit.bold_on_base(explicit.palette.title_top)).contains(";48;2;28;8;3m\x1b]66;s=5; 42%"));
    }

    #[test]
    fn link_overlay_escapes() {
        let mut out = String::new();
        write_overlays(
            &mut out,
            &[Overlay::Link {
                col: 0,
                row: 0,
                text: "/bin/sh".into(),
                url: "file:///bin/sh".into(),
                style: Style::new().fg(Color::Rgb(1, 2, 3)).bg(Color::Rgb(4, 5, 6)),
            }],
        );
        assert_eq!(
            out,
            "\x1b[1;1H\x1b[0m\x1b[38;2;1;2;3m\x1b[48;2;4;5;6m\x1b]8;;file:///bin/sh\x1b\\/bin/sh\x1b]8;;\x1b\\\x1b[0m"
        );
    }

    #[test]
    fn effects_follow_caps() {
        let effects = [Effect::Clipboard("a".into()), Effect::Pointer(PointerShape::Pointer)];
        let mut plain = String::new();
        write_effects(&mut plain, &effects, &Caps::default());
        assert!(plain.starts_with("\x1b]52;c;"));
        assert!(!plain.contains("\x1b]22;"));
        let caps = Caps {
            pointer_shapes: true,
            ..Caps::default()
        };
        let mut out = String::new();
        write_effects(&mut out, &effects, &caps);
        assert!(out.ends_with(&pointer_shape(PointerShape::Pointer)));
    }
}
