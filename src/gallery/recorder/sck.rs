//! Recording the screen on macOS: ScreenCaptureKit's `SCStream` of a display or an area of one,
//! fed at a steady frame rate to an `AVAssetWriter` (see `mac::encode`), with the Mac's sound and a
//! microphone (see `mac::audio`); GIFs through the shared `write_gif`. Not there yet: everything
//! here says recording isn't available on macOS. P9 fills it in, and is free to change `Source`.

// Nothing starts a recording on macOS until P9 and P10; P9 removes this.
#![allow(dead_code)]

use std::path::Path;
use std::time::Instant;

use super::super::platform::SoundDevice;
use super::{Area, Format, Recorded};

const NOT_YET: &str = "Recording isn't available on macOS yet";

/// What to record: a display, or a window, as ScreenCaptureKit names them (P9 decides).
pub struct Source;

/// A recording under way.
pub struct Recording {
    pub started: Instant,
}

impl Recording {
    /// Stops it and finishes the file.
    pub fn stop(self) -> Result<Recorded, String> {
        Err(NOT_YET.into())
    }

    /// It ended by itself (the display went, say).
    pub fn ended(&mut self) -> bool {
        true
    }
}

/// Starts recording `source` (`frame` is its size in pixels, `area` the part of it) into `folder`.
pub fn start(_source: &Source, _frame: (u32, u32), _area: Option<Area>, _format: Format, _folder: &Path) -> Result<Recording, String> {
    Err(NOT_YET.into())
}

/// Whether recording can work here at all.
pub fn available() -> Result<(), String> {
    Err(NOT_YET.into())
}

/// What's missing for recording, if anything, for Settings.
pub fn problem(_hevc: bool) -> Option<String> {
    Some(NOT_YET.into())
}

/// Whether recordings can be H.265.
pub fn hevc_available() -> bool {
    false
}

/// `rsnip --check-recording`: records a moment and says what it came out as.
pub fn check(_hevc: bool) -> Result<String, String> {
    Err(NOT_YET.into())
}

/// The microphones to record from: none yet.
pub fn microphones() -> Vec<SoundDevice> {
    Vec::new()
}

/// The outputs whose sound can be recorded: none on macOS, which records what the Mac plays
/// without choosing an output.
pub fn outputs() -> Vec<SoundDevice> {
    Vec::new()
}
