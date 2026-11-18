//! The insider app: keymap, theme, settings, pixel graphics slots, pages and the engine session,
//! plus two front ends: the Kitty terminal UI (Unix only) and the native window (`--gui`, every OS;
//! the only one on Windows).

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
}

/// `--help` text.
pub const HELP: &str = "\
usage: insider [--gui] [--page <slug>] [--demo[=still]]
       insider --dump [--demo]

  --gui            open the native window instead of the terminal UI
  --page <slug>    start page: summary, processes, performance, settings
  --demo           a made-up machine with lively readings (graphs prefilled);
                   default settings, the settings file is neither read nor written,
                   and process actions do nothing
  --demo=still     like --demo, held at its first frame: every run looks the same
  --dump           print one sample as text and exit (with --demo: the demo's frame)
  -h, --help       this help
";

impl Args {
    /// Recognises `--page <slug>`, `--page=<slug>`, `--gui`, `--demo[=still]` and `--help`; the first
    /// item is the program name.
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
            } else if a == "--page" {
                out.page = it.next();
            } else if let Some(v) = a.strip_prefix("--page=") {
                out.page = Some(v.to_string());
            }
        }
        out
    }
}

/// Runs the front end `args` ask for until the user quits: the window for `--gui` and always on
/// Windows (which has no terminal UI), else the full-screen TUI.
pub fn run(args: Args) -> std::io::Result<()> {
    if args.help {
        print!("{HELP}");
        return Ok(());
    }
    demo::set(args.demo);
    #[cfg(unix)]
    if !args.gui {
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
        assert_eq!(parse(&["insider"]).page, None);
        assert_eq!(
            parse(&["insider", "--page", "processes"]).page.as_deref(),
            Some("processes")
        );
        assert_eq!(parse(&["insider", "--page=settings"]).page.as_deref(), Some("settings"));
        assert_eq!(parse(&["insider", "--page"]).page, None);
        assert!(!parse(&["insider"]).gui);
        let both = parse(&["insider", "--gui", "--page=processes"]);
        assert!(both.gui);
        assert_eq!(both.page.as_deref(), Some("processes"));
        assert_eq!(both.demo, None);
        assert_eq!(parse(&["insider", "--demo"]).demo, Some(demo::Demo::Live));
        assert_eq!(
            parse(&["insider", "--gui", "--demo=still"]).demo,
            Some(demo::Demo::Still)
        );
        assert!(parse(&["insider", "-h"]).help);
    }
}
