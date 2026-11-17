//! Platform providers. macOS and Linux have real providers; other platforms report `not_supported`.

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod health;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
pub use linux::LinuxProvider;
#[cfg(target_os = "macos")]
pub use macos::MacProvider;

use insider_core::provider::Provider;

/// The provider for the platform this was built for.
pub fn default_provider() -> Box<dyn Provider> {
    #[cfg(target_os = "macos")]
    {
        Box::new(MacProvider::new())
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(LinuxProvider::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Box::new(insider_core::provider::NullProvider)
    }
}
