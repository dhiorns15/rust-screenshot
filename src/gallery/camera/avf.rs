//! The camera on macOS, through AVFoundation: the cameras `AVCaptureDeviceDiscoverySession`
//! finds, and an `AVCaptureSession`'s pictures cropped to the bubble's square RGBA (see `Sink`),
//! once the Camera permission is given. Not there yet: P6 fills it in.

use super::Sink;
use crate::gallery::platform::SoundDevice;

/// The cameras there are, to choose from in Settings: none yet.
pub fn cameras() -> Vec<SoundDevice> {
    Vec::new()
}

/// Sends `device`'s pictures (the first camera's, without one) to `sink` until it's no longer
/// wanted.
pub fn capture(_device: Option<&str>, _sink: &Sink) -> Result<(), String> {
    Err("The camera isn't available on macOS yet".into())
}
