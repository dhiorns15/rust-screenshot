//! Recording on Linux, for the background icon: the screen-cast portal shares a screen or window,
//! then GStreamer records it (see `recorder`).

use super::super::pick_area::Purpose;
use super::super::platform;
use super::super::portal::{ScreenCast, Sources};
use super::super::recorder::{self, Format, Recording};
use super::pick_area;
use crate::options;

/// What a recording keeps open while it lasts: the portal's screen sharing.
pub(super) type Cast = ScreenCast;

/// The portal's picker, then RSnip's area picker if `area`, then the recording; `None` if the
/// user cancelled.
pub(super) fn begin(area: bool) -> Result<Option<(Recording, ScreenCast)>, String> {
    recorder::available()?;
    let sources = if area { Sources::Screen } else { Sources::ScreenOrWindow };
    let Some(cast) = ScreenCast::start(sources)? else { return Ok(None) };
    let frame = recorder::snapshot(&cast)?;
    let size = (frame.width(), frame.height());
    let crop = if area {
        let file = platform::runtime_dir().join(format!("area-{}.png", std::process::id()));
        frame.save(&file).map_err(|e| e.to_string())?;
        let picked = pick_area(&file, Purpose::Record);
        let _ = std::fs::remove_file(&file);
        match picked {
            Some(a) if (a.width, a.height) == size => None,
            Some(a) => Some(a),
            None => return Ok(None),
        }
    } else {
        None
    };
    let get = platform::setting;
    // The microphone setting names a device, or is empty for the default one.
    let microphone = options::RECORD_MICROPHONE.read(get).then(|| platform::text_setting(options::RECORD_MICROPHONE_DEVICE));
    let sound = options::RECORD_SOUND.read(get).then(|| platform::text_setting(options::RECORD_SOUND_DEVICE));
    let camera = options::RECORD_CAMERA.read(get).then(|| platform::text_setting(options::RECORD_CAMERA_DEVICE).filter(|d| !d.is_empty()));
    let format = Format {
        gif: options::RECORD_GIF.read(get),
        hevc: options::RECORD_HEVC.read(get),
        fps: options::RECORD_FPS.read(get),
        sound,
        microphone,
        camera,
    };
    let recording = recorder::start(&cast, size, crop, format, &platform::screenshots_dir())?;
    Ok(Some((recording, cast)))
}
