//! Playing recordings on macOS, through AVFoundation: `AVAssetReader` decodes frames to RGBA with
//! real seeking, and `AVPlayer` plays the sound of the same file, kept to the player's clock. Not
//! there yet, so an MP4 says it can't be played on macOS; GIFs are RSnip's own, and play. P5 fills
//! it in.

use std::path::Path;
use std::time::{Duration, Instant};

use super::{Sink, Sound};

/// Decodes `path` from `from`, frames no bigger than `max`, into `sink`; why not, if it can't.
pub fn decode(_path: &Path, _from: Duration, _max: (u32, u32), _sink: &Sink) -> Result<(), String> {
    Err("Playing recordings isn't available on macOS yet".into())
}

/// Plays `path`'s sound from `from` (see `player::StartSound`): none yet.
pub fn sound(_path: &Path, _from: Duration, _due: Instant) -> Option<Sound> {
    None
}
