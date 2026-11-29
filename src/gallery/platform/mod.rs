//! What the library and editor need from the operating system.

pub mod gnome_keys;
#[cfg(not(any(windows, target_os = "macos")))]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(not(windows))]
mod unix;
#[cfg(windows)]
mod win;

#[cfg(not(any(windows, target_os = "macos")))]
pub use linux::*;
#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(not(windows))]
pub use unix::*;
#[cfg(windows)]
pub use win::*;

/// `text` with the keyboard shortcuts in it written as this system writes them: as they are
/// ("Ctrl+Shift+S") on Windows and Linux, and as a Mac writes them ("⇧⌘S") on macOS, where
/// RSnip's in-app shortcuts use Command.
pub fn keys(text: &str) -> String {
    #[cfg(target_os = "macos")]
    return mac::mac_keys(text);
    #[cfg(not(target_os = "macos"))]
    return text.to_owned();
}

/// Which of RSnip's windows a process opens (see `launch_options`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Library,
    Settings,
    CapturePanel,
    /// The area picker (`rsnip --pick-area`), which Windows doesn't have.
    #[cfg_attr(windows, allow(dead_code))]
    Picker,
    CameraBubble,
    /// A picture pinned to the screen (`rsnip --pin`), which is Windows' own window there.
    #[cfg(target_os = "macos")]
    Pin,
}

/// What this system adds to `options` before eframe opens a window for `role`: nothing on Windows
/// and Linux; on macOS how the app and its window behave (see `mac::app`).
pub fn launch_options(role: Role, options: &mut eframe::NativeOptions) {
    #[cfg(target_os = "macos")]
    crate::mac::app::launch_options(role, options);
    #[cfg(not(target_os = "macos"))]
    let _ = (role, options);
}
