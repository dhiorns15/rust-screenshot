//! Recording on macOS, for the background icon: ScreenCaptureKit's picker or RSnip's area picker,
//! then the recorder (see `recorder::sck`). Not there yet, so asking to record says so. P10 fills
//! it in.

use super::super::recorder::Recording;

/// What a recording keeps open while it lasts: nothing yet.
pub(super) type Cast = ();

/// What to record, then the recording; `None` if the user cancelled.
pub(super) fn begin(_area: bool) -> Result<Option<(Recording, Cast)>, String> {
    Err("Recording isn't available on macOS yet".into())
}
