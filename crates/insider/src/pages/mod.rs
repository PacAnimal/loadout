//! Page registry and shared helpers for page code.

pub mod performance;
pub mod processes;
pub mod settings;
pub mod summary;

use insider_core::Frame as EngineFrame;

use crate::page::Page;

/// Pages in sidebar order.
pub fn all() -> Vec<Box<dyn Page>> {
    vec![
        Box::new(summary::Summary::default()),
        Box::new(performance::Performance::default()),
        Box::new(processes::Processes::default()),
        Box::new(settings::SettingsPage::default()),
    ]
}

/// Page index for a `--page` slug or `defaultPage` value, with aliases
pub fn index_for_slug(slug: &str) -> Option<usize> {
    match slug.trim().to_ascii_lowercase().as_str() {
        "summary" => Some(0),
        "performance" => Some(1),
        "processes" | "details" => Some(2),
        "settings" => Some(3),
        _ => None,
    }
}

pub fn cpu_pct(frame: Option<&EngineFrame>) -> Option<f64> {
    frame.and_then(|f| f.derived.cpu.total.utilisation.shown())
}

pub fn mem_pct(frame: Option<&EngineFrame>) -> Option<f64> {
    frame.and_then(|f| f.derived.memory.used_pct.shown())
}

/// `42.5%` or `—`.
pub fn value_text(pct: Option<f64>) -> String {
    pct.map_or_else(
        || insider_render::format::MISSING.to_string(),
        insider_render::format::percent,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_aliases() {
        assert_eq!(index_for_slug("summary"), Some(0));
        assert_eq!(index_for_slug("Performance"), Some(1));
        assert_eq!(index_for_slug("details"), Some(2));
        assert_eq!(index_for_slug("settings"), Some(3));
        assert_eq!(index_for_slug("users"), None);
        let pages = all();
        for (i, p) in pages.iter().enumerate() {
            assert_eq!(index_for_slug(p.slug()), Some(i));
        }
    }
}
