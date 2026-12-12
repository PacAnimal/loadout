//! The loadout app: keymap, theme, settings, pixel graphics slots, pages and the engine session,
//! plus two front ends: the Kitty terminal UI (Unix only) and the native window (`--gui`, every OS;
//! the only one on Windows).

/// The app's name where people read it: window titles, menus, the Dock.
pub const APP_NAME: &str = "LoadOut";

pub mod app;
pub mod chrome;
pub mod demo;
pub mod frontend;
pub mod gfx;
pub mod gui;
pub mod junctions;
pub mod keymap;
pub mod odometer;
pub mod page;
pub mod pages;
pub mod palette;
pub mod session;
pub mod settings;
#[cfg(unix)]
pub mod term;
#[cfg(test)]
mod testkit;
pub mod theme;
pub mod themes;
#[cfg(unix)]
pub mod tui;

/// Command-line arguments of the front ends.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    /// start page slug
    pub page: Option<String>,
    /// open the native window instead of the terminal UI
    pub gui: bool,
    /// `--demo[=still]`: made-up readings, default settings, nothing saved
    pub demo: Option<demo::Demo>,
    /// `--help` / `-h`
    pub help: bool,
    /// `--transparency <percent>`: the window's, set and saved
    pub transparency: Option<u32>,
    /// `--blur <0-10>`: of what shows through the window, set and saved
    pub blur: Option<u32>,
    /// `--theme <name>`: set and saved
    pub theme: Option<String>,
}

/// `--help` text.
pub const HELP: &str = "\
usage: loadout [--gui] [--page <slug>] [--theme <name>] [--demo[=still]] [--transparency <%>]
               [--blur <0-10>]
       loadout --dump [--demo]

  --gui            open the native window instead of the terminal UI (the default
                   without a terminal on stdin, and on Windows)
  --page <slug>    start page: summary, processes, performance, settings
  --theme <name>   phosphor, synthwave, glacier or a theme file's name (saved);
                   theme files: <config dir>/loadout/themes/<name>.toml
  --transparency <%>
                   window transparency in percent, 0 to 70 (GUI; saved)
  --blur <0-10>    blur of what shows through the window, 0 = none (GUI; saved)
  --demo           a made-up machine with lively readings (graphs prefilled);
                   default settings, the settings file is neither read nor written,
                   and process actions do nothing
  --demo=still     like --demo, held at its first frame: every run looks the same
  --dump           print one sample as text and exit (with --demo: the demo's frame)
  -h, --help       this help
";

impl Args {
    /// Recognises `--page`, `--theme`, `--transparency` and `--blur` (each `<flag> <value>` or `<flag>=<value>`),
    /// `--gui`, `--demo[=still]` and `--help`; the first item is the program name.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Self {
        let mut out = Args::default();
        let mut it = args.into_iter().skip(1);
        while let Some(a) = it.next() {
            if a == "--gui" {
                out.gui = true;
            } else if a == "--help" || a == "-h" {
                out.help = true;
            } else if let Some(mode) = demo::Demo::parse(&a) {
                out.demo = mode;
            } else if let Some(v) = value("--page", &a, &mut it) {
                out.page = Some(v);
            } else if let Some(v) = value("--theme", &a, &mut it) {
                out.theme = Some(v.to_lowercase());
            } else if let Some(v) = value("--transparency", &a, &mut it) {
                out.transparency = v.parse().ok();
            } else if let Some(v) = value("--blur", &a, &mut it) {
                out.blur = v.parse().ok();
            }
        }
        out
    }
}

/// The value of `flag` when `arg` is `flag=<value>`, or `flag` followed by `<value>`.
fn value(flag: &str, arg: &str, rest: &mut impl Iterator<Item = String>) -> Option<String> {
    if arg == flag {
        return rest.next();
    }
    arg.strip_prefix(flag)?.strip_prefix('=').map(str::to_string)
}

/// Runs the front end `args` ask for until the user quits: the window for `--gui`, always on Windows
/// (which has no terminal UI), and when stdin is no terminal (started from a menu, Spotlight or the
/// Dock); else the full-screen TUI.
pub fn run(args: Args) -> std::io::Result<()> {
    if args.help {
        print!("{HELP}");
        return Ok(());
    }
    demo::set(args.demo);
    #[cfg(unix)]
    if !args.gui && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return tui::run(args);
    }
    gui::run(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(v: &[&str]) -> Args {
        Args::parse(v.iter().map(|s| s.to_string()))
    }

    #[test]
    fn args() {
        assert_eq!(parse(&["loadout"]).page, None);
        assert_eq!(
            parse(&["loadout", "--page", "processes"]).page.as_deref(),
            Some("processes")
        );
        assert_eq!(parse(&["loadout", "--page=settings"]).page.as_deref(), Some("settings"));
        assert_eq!(parse(&["loadout", "--page"]).page, None);
        assert!(!parse(&["loadout"]).gui);
        let both = parse(&["loadout", "--gui", "--page=processes"]);
        assert!(both.gui);
        assert_eq!(both.page.as_deref(), Some("processes"));
        assert_eq!(both.demo, None);
        assert_eq!(parse(&["loadout", "--demo"]).demo, Some(demo::Demo::Live));
        assert_eq!(
            parse(&["loadout", "--gui", "--demo=still"]).demo,
            Some(demo::Demo::Still)
        );
        assert!(parse(&["loadout", "-h"]).help);
    }

    #[test]
    fn window_args() {
        let a = parse(&["loadout", "--gui", "--transparency", "37", "--blur=4"]);
        assert_eq!((a.transparency, a.blur), (Some(37), Some(4)));
        let a = parse(&["loadout", "--transparency=20", "--blur", "0"]);
        assert_eq!((a.transparency, a.blur), (Some(20), Some(0)));
        assert_eq!(
            parse(&["loadout", "--theme", "Glacier"]).theme.as_deref(),
            Some("glacier")
        );
        assert_eq!(
            parse(&["loadout", "--theme=synthwave"]).theme.as_deref(),
            Some("synthwave")
        );
        let a = parse(&["loadout", "--transparency", "lots", "--blur"]);
        assert_eq!((a.transparency, a.blur), (None, None));
    }
}
