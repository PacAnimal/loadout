//! Platform providers: macOS, Linux and Windows; other platforms report `not_supported`. `demo` is
//! the OS-independent made-up machine of `--demo`.

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod health;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod identity;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix;

pub mod demo;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::LinuxProvider;
#[cfg(target_os = "macos")]
pub use macos::MacProvider;
#[cfg(windows)]
pub use windows::WindowsProvider;

pub use demo::DemoProvider;
use loadout_core::provider::Provider;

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
    #[cfg(windows)]
    {
        Box::new(WindowsProvider::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        Box::new(loadout_core::provider::NullProvider)
    }
}
