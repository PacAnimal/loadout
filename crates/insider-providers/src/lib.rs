//! Platform providers. macOS has a real provider; other platforms report `not_supported`.

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
pub use macos::MacProvider;

use insider_core::provider::Provider;

/// The provider for the platform this was built for.
pub fn default_provider() -> Box<dyn Provider> {
    #[cfg(target_os = "macos")]
    {
        Box::new(MacProvider::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Box::new(insider_core::provider::NullProvider)
    }
}
