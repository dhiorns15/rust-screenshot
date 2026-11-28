//! What the library and editor need from the operating system.

pub mod gnome_keys;
#[cfg(not(any(windows, target_os = "macos")))]
mod linux;
#[cfg(not(windows))]
mod unix;
#[cfg(windows)]
mod win;

#[cfg(not(any(windows, target_os = "macos")))]
pub use linux::*;
#[cfg(not(windows))]
pub use unix::*;
#[cfg(windows)]
pub use win::*;
