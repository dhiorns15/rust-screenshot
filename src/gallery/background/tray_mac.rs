//! The background icon on macOS: none yet, so `rsnip --tray` has nothing to show and goes, and a
//! capture or recording asked for runs without one, as on a Linux desktop without a tray. P8 puts
//! an `NSStatusItem` here (see `mac::tray`).

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::Arc;

use super::Command;

/// Nothing more to say after why there's no icon.
pub(super) const HINT: &str = "";

/// The menu-bar icon, which isn't there yet.
pub(super) fn spawn(_tx: Sender<Command>, _shown: Arc<AtomicBool>, _scroll: bool) -> Result<Handle, String> {
    Err("the menu-bar icon isn't available on macOS yet".into())
}

/// The icon, while it's shown: there's never one yet.
pub(super) enum Handle {}

impl Handle {
    pub(super) fn is_closed(&self) -> bool {
        match *self {}
    }

    pub(super) fn set_recording(&self, _recording: bool) {
        match *self {}
    }

    pub(super) fn shutdown(self) {
        match self {}
    }
}
