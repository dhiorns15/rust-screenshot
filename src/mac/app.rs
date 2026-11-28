//! How each of RSnip's windows behaves as a macOS app: the activation policy for its role (only
//! the library has a Dock icon; the rest are accessory windows), and window helpers reached
//! through eframe's AppKit handle (level, collection behaviour, frame). Filled in by P2 (the
//! picker) and P8 (the capture panel and the camera's bubble).

use crate::gallery::Role;

/// Sets what a window of `role` needs before eframe opens it. Nothing yet: each role runs as
/// before, as a regular app with a Dock icon.
pub fn launch_options(_role: Role, _options: &mut eframe::NativeOptions) {}
