//! The insider TUI: terminal lifecycle, keymap, theme, settings, pixel graphics slots and pages.

pub mod app;
pub mod chrome;
pub mod gfx;
pub mod keymap;
pub mod odometer;
pub mod page;
pub mod pages;
pub mod palette;
pub mod settings;
pub mod term;
pub mod theme;

/// Command-line arguments the TUI understands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    /// start page slug
    pub page: Option<String>,
}

impl Args {
    /// Recognises `--page <slug>` and `--page=<slug>`; the first item is the program name.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Self {
        let mut out = Args::default();
        let mut it = args.into_iter().skip(1);
        while let Some(a) = it.next() {
            if a == "--page" {
                out.page = it.next();
            } else if let Some(v) = a.strip_prefix("--page=") {
                out.page = Some(v.to_string());
            }
        }
        out
    }
}

/// Runs the full-screen TUI until the user quits.
pub fn run(args: Args) -> std::io::Result<()> {
    app::run(args)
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
    }
}
