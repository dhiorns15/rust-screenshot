//! Recording on macOS, for the background icon: RSnip's area picker on every display at once, or
//! macOS's own picker of a display or a window (see `mac::share_picker`), then the
//! recorder (see `recorder::sck`), with the camera's bubble on top if Settings has it. The
//! recording under way can be paused from the icon's menu (see `Pausing`).

use std::sync::{Mutex, Weak};
use std::time::Duration;

use super::super::camera::{self, Bubble};
use super::super::pick_area::Purpose;
use super::super::picking::Picked;
use super::super::platform;
use super::super::recorder::{self, Area, Format, PauseSwitch, Recording, Source};
use super::super::screenshot::pick_frozen;
use crate::mac::screen::{self, Display};
use crate::mac::{audio, share_picker};
use crate::options;

/// What a recording keeps open while it lasts: nothing on macOS (the recorder has its stream).
pub(super) type Cast = ();

/// How long a person has to answer macOS's microphone prompt before the recording starts without.
const MICROPHONE_WAIT: Duration = Duration::from_secs(60);

/// The pause switch of the recording under way, for the icon's menu (see `tray_mac`), which pauses
/// it without the background loop that holds the recording (see `background::run`). It's kept
/// weakly, so it's gone with the recording.
pub(super) struct Pausing(Mutex<Weak<PauseSwitch>>);

/// The one `record` keeps for the icon.
pub(super) static PAUSING: Pausing = Pausing::new();

impl Pausing {
    pub(super) const fn new() -> Pausing {
        Pausing(Mutex::new(Weak::new()))
    }

    /// Keeps the switch of the recording that's just started, in place of the last one's; `None`
    /// for one that can't be paused (a GIF).
    pub(super) fn hold(&self, switch: Option<Weak<PauseSwitch>>) {
        *self.0.lock().unwrap() = switch.unwrap_or_default();
    }

    /// Whether the recording under way is paused; `None` if there's none, or it can't be paused.
    pub(super) fn paused(&self) -> Option<bool> {
        self.0.lock().unwrap().upgrade().map(|switch| switch.paused())
    }

    /// Pauses the recording under way, or carries on with it; nothing if there's none.
    pub(super) fn set_paused(&self, paused: bool) {
        if let Some(switch) = self.0.lock().unwrap().upgrade() {
            switch.set_paused(paused);
        }
    }
}

/// What's recorded, once it's been picked.
pub(super) struct Chosen {
    source: Source,
    /// The part of it, in its pixels; all of it if `None`.
    area: Option<Area>,
    /// The display it's on, for the camera's bubble (`None` for a window, or a display that can't
    /// be told).
    display: Option<Display>,
}

/// RSnip's area picker if `area`, or else macOS's picker, then the recording; `None` if the user
/// cancelled.
pub(super) fn begin(area: bool) -> Result<Option<(Recording, Cast)>, String> {
    recorder::available()?;
    if !screen::allowed() {
        // macOS shows its prompt the first time; after that the note says where to allow it.
        screen::request();
        return Err(screen::refused());
    }
    let chosen = if area { an_area()? } else { picked()? };
    let Some(chosen) = chosen else { return Ok(None) };
    let format = format(platform::setting, platform::text_setting);
    if format.microphone.is_some() && !format.gif {
        // Refused or unanswered, it's left out, and the recording's note says why.
        audio::ask_for_microphone(MICROPHONE_WAIT);
    }
    record(chosen, format, &platform::screenshots_dir()).map(|recording| Some((recording, ())))
}

/// The display and the part of it picked in RSnip's area picker, shown on frames of every display
/// at once; `None` if that was cancelled. A window clicked there is that part of its display, with
/// whatever comes in front of it (recording a window by itself is macOS's picker's).
fn an_area() -> Result<Option<Chosen>, String> {
    let frozen = screen::freeze()?;
    let Some(picked) = pick_frozen(&frozen, Purpose::Record)? else { return Ok(None) };
    let displays: Vec<Display> = frozen.shots.iter().map(|(display, _)| *display).collect();
    let Some((display, area)) = recorded_part(&displays, picked) else { return Ok(None) };
    Ok(Some(Chosen { source: Source::display(&display)?, area, display: Some(display) }))
}

/// The display among `displays` that `picked` was picked on, and the part of it (`None` for all of
/// it); `None` if it isn't one of them, or the area isn't on it.
fn recorded_part(displays: &[Display], picked: Picked) -> Option<(Display, Option<Area>)> {
    let display = *displays.get(picked.frame)?;
    let a = picked.area;
    let (width, height) = display.pixels;
    let fits = a.width > 0 && a.height > 0 && a.x.checked_add(a.width).is_some_and(|r| r <= width) && a.y.checked_add(a.height).is_some_and(|b| b <= height);
    if !fits {
        return None;
    }
    let area = Area { x: a.x, y: a.y, width: a.width, height: a.height };
    Some((display, ((a.width, a.height) != display.pixels).then_some(area)))
}

/// What was picked in macOS's picker: a display or a window; `None` if it was cancelled.
fn picked() -> Result<Option<Chosen>, String> {
    let Some(filter) = share_picker::pick(share_picker::WAIT)? else { return Ok(None) };
    let source = Source::picked(filter);
    let display = source.picked_display();
    Ok(Some(Chosen { source, area: None, display }))
}

/// What Settings says recordings are made as. macOS records what the Mac plays without choosing
/// an output, so the sound is just on or off.
fn format(get: impl Fn(&str) -> Option<u32> + Copy, text: impl Fn(&str) -> Option<String>) -> Format {
    // The microphone and camera settings name a device, or are empty for the default one.
    Format {
        gif: options::RECORD_GIF.read(get),
        hevc: options::RECORD_HEVC.read(get),
        fps: options::RECORD_FPS.read(get),
        sound: options::RECORD_SOUND.read(get).then_some(None),
        microphone: options::RECORD_MICROPHONE.read(get).then(|| text(options::RECORD_MICROPHONE_DEVICE)),
        camera: options::RECORD_CAMERA.read(get).then(|| text(options::RECORD_CAMERA_DEVICE)),
    }
}

/// Records what's `chosen` as `format` says into `folder`, with the camera's bubble on top if
/// `format` has it, and its pause switch kept for the icon (see `PAUSING`).
pub(super) fn record(chosen: Chosen, format: Format, folder: &std::path::Path) -> Result<Recording, String> {
    let device = format.camera.clone();
    let recording = recorder::start(&chosen.source, chosen.source.size(), chosen.area, format, folder)?;
    PAUSING.hold(recording.pause_switch());
    Ok(recording.with_camera(device.map(|device| bubble(device, &chosen))))
}

/// The camera's bubble for a recording of what's `chosen`: by the bottom right of what's
/// recorded, or where it was last dragged to in it. A window is recorded by itself, without what's
/// on top of it, so there's no bubble for one.
fn bubble(device: Option<String>, chosen: &Chosen) -> Bubble {
    match chosen.display {
        _ if chosen.source.is_window() => Bubble::left_out(WINDOW.into()),
        Some(display) => Bubble::start(&camera::Launch::in_area(device, bounds(&display, chosen.area))),
        None => Bubble::left_out("macOS didn't say which display was picked, so the camera wasn't shown.".into()),
    }
}

/// Why there's no camera in a recording of a window (as Linux says).
const WINDOW: &str = "The camera is only recorded with a screen or an area, not a window, so it wasn't shown.";

/// The left, top, right and bottom of `area` (in its pixels) of `display` (all of it, without
/// one), as the bubble takes them: in pixels at the display's scale, from the top left of the main
/// display (where AppKit's windows are placed in points, which the bubble's window multiplies by
/// its scale).
fn bounds(display: &Display, area: Option<Area>) -> [i32; 4] {
    let area = area.unwrap_or(Area { x: 0, y: 0, width: display.pixels.0, height: display.pixels.1 });
    let at = |points: f64| (points * display.scale).round() as i32;
    let (left, top) = (at(display.frame.x) + area.x as i32, at(display.frame.y) + area.y as i32);
    [left, top, left + area.width as i32, top + area.height as i32]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::screen::Frame;
    use std::collections::HashMap;

    /// A Retina display to the left of the main one, a little higher.
    fn left_of_main() -> Display {
        Display { id: 2, frame: Frame { x: -1512.0, y: -200.0, width: 1512.0, height: 982.0 }, scale: 2.0, pixels: (3024, 1964) }
    }

    #[test]
    fn the_camera_sits_by_the_corner_of_what_is_recorded() {
        let main = Display { id: 1, frame: Frame { x: 0.0, y: 0.0, width: 1440.0, height: 900.0 }, scale: 1.0, pixels: (1440, 900) };
        assert_eq!(bounds(&main, None), [0, 0, 1440, 900], "the whole of the main display");
        assert_eq!(bounds(&left_of_main(), None), [-3024, -400, 0, 1564], "in pixels at its scale");
        let area = Area { x: 100, y: 50, width: 400, height: 300 };
        assert_eq!(bounds(&left_of_main(), Some(area)), [-2924, -350, -2524, -50], "an area of it, from its top left");
    }

    #[test]
    fn records_on_the_display_the_area_was_picked_on() {
        let main = Display { id: 1, frame: Frame { x: 0.0, y: 0.0, width: 1440.0, height: 900.0 }, scale: 1.0, pixels: (1440, 900) };
        let displays = [main, left_of_main()];
        let area = super::super::super::picking::Area { x: 100, y: 50, width: 400, height: 300 };
        let (display, part) = recorded_part(&displays, Picked { frame: 1, area }).unwrap();
        assert_eq!((display, part), (left_of_main(), Some(Area { x: 100, y: 50, width: 400, height: 300 })), "the second display's area");
        assert_eq!(bounds(&display, part), [-2924, -350, -2524, -50], "the camera by that display's area");
        let whole = super::super::super::picking::Area { x: 0, y: 0, width: 3024, height: 1964 };
        assert_eq!(recorded_part(&displays, Picked { frame: 1, area: whole }), Some((left_of_main(), None)), "all of it");
        assert_eq!(bounds(&left_of_main(), None), [-3024, -400, 0, 1564]);
        assert_eq!(recorded_part(&displays, Picked { frame: 0, area }), Some((main, Some(Area { x: 100, y: 50, width: 400, height: 300 }))), "the main one");
        assert_eq!(recorded_part(&displays, Picked { frame: 2, area }), None, "no third display");
        let off = super::super::super::picking::Area { x: 1400, y: 0, width: 100, height: 10 };
        assert_eq!(recorded_part(&displays, Picked { frame: 0, area: off }), None, "off the edge of the main one");
    }

    #[test]
    fn reads_the_format_from_settings() {
        let settings = |pairs: &[(&str, u32)]| pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect::<HashMap<_, _>>();
        let texts: HashMap<&str, &str> = [(options::RECORD_MICROPHONE_DEVICE, "BuiltInMicrophoneDevice"), (options::RECORD_SOUND_DEVICE, "an output Linux would use")].into();
        let text = |name: &str| texts.get(name).map(|t| t.to_string());

        let on = settings(&[(options::RECORD_SOUND.name, 1), (options::RECORD_MICROPHONE.name, 1), (options::RECORD_CAMERA.name, 1), (options::RECORD_HEVC.name, 1), (options::RECORD_FPS.name, 60)]);
        let read = format(|name| on.get(name).copied(), text);
        assert_eq!(
            read,
            Format { gif: false, hevc: true, fps: 60, sound: Some(None), microphone: Some(Some("BuiltInMicrophoneDevice".into())), camera: Some(None) },
            "the Mac's sound without an output, the chosen microphone, the first camera"
        );

        let off = settings(&[(options::RECORD_SOUND.name, 0), (options::RECORD_MICROPHONE.name, 0), (options::RECORD_CAMERA.name, 0), (options::RECORD_GIF.name, 1)]);
        let read = format(|name| off.get(name).copied(), text);
        assert_eq!((read.gif, read.sound, read.microphone, read.camera), (true, None, None, None));
    }

    #[test]
    fn the_icon_pauses_the_recording_under_way_while_it_lasts() {
        let pausing = Pausing::new();
        assert_eq!(pausing.paused(), None, "no recording");
        pausing.set_paused(true);
        let switch = std::sync::Arc::new(PauseSwitch::default());
        pausing.hold(Some(std::sync::Arc::downgrade(&switch)));
        assert_eq!(pausing.paused(), Some(false), "a recording that isn't paused");
        pausing.set_paused(true);
        assert!(switch.paused());
        assert_eq!(pausing.paused(), Some(true));
        pausing.set_paused(false);
        assert!(!switch.paused());
        pausing.hold(None);
        assert_eq!(pausing.paused(), None, "a GIF, which can't be paused");
        pausing.hold(Some(std::sync::Arc::downgrade(&switch)));
        drop(switch);
        assert_eq!(pausing.paused(), None, "gone with the recording");
        pausing.set_paused(false);
    }

    #[test]
    fn a_window_has_no_camera() {
        assert_eq!(Bubble::left_out(WINDOW.into()).stop().as_deref(), Some("The camera is only recorded with a screen or an area, not a window, so it wasn't shown."));
    }

    #[test]
    fn says_where_to_allow_screen_recording() {
        // The pane as this macOS names it (see `screen::pane`).
        assert_eq!(
            screen::refused(),
            format!("macOS didn't let RSnip see the screen. Allow RSnip, or the app it was started from, under System Settings > Privacy & Security > {}.", screen::pane())
        );
    }

    /// The folder a test's recordings go in, made empty.
    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rsnip-record-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Records `seconds` of what's `chosen` as `format` says through `record`, as the icon does
    /// once it's picked, and checks the file has a picture of `size`, and sound if `sound`. What
    /// the recording's note said.
    fn records(chosen: Chosen, format: Format, seconds: u64, size: (u32, u32), sound: bool, name: &str) -> Option<String> {
        let dir = folder(name);
        let recording = record(chosen, format, &dir).unwrap();
        std::thread::sleep(Duration::from_secs(seconds));
        let recorded = recording.stop().unwrap();
        eprintln!("{}: note {:?}", recorded.path.display(), recorded.note);
        let movie = crate::mp4::Movie::open(&recorded.path).unwrap();
        assert_eq!((movie.width, movie.height), size);
        assert!(movie.frames() > 0, "a picture");
        assert_eq!(movie.has_sound(), sound);
        std::fs::remove_dir_all(&dir).unwrap();
        recorded.note
    }

    fn mp4(sound: bool, camera: bool) -> Format {
        Format { gif: false, hevc: false, fps: 30, sound: sound.then_some(None), microphone: None, camera: camera.then_some(None) }
    }

    #[test]
    #[ignore = "records the real screen"]
    fn records_an_area_of_the_display() {
        let display = screen::display_under_pointer().unwrap();
        let area = Area { x: 40, y: 40, width: 640, height: 360 };
        records(Chosen { source: Source::display(&display).unwrap(), area: Some(area), display: Some(display) }, mp4(false, false), 2, (640, 360), false, "area");
    }

    #[test]
    #[ignore = "records the real screen"]
    fn records_an_area_with_the_macs_sound() {
        let display = screen::display_under_pointer().unwrap();
        let area = Area { x: 40, y: 40, width: 640, height: 360 };
        records(Chosen { source: Source::display(&display).unwrap(), area: Some(area), display: Some(display) }, mp4(true, false), 2, (640, 360), true, "sound");
    }

    /// With the camera on: the bubble (this test binary standing in for RSnip, saying it's shown,
    /// see `camera::tests::bubble_child`) is closed when the recording stops, with nothing to say.
    #[test]
    #[ignore = "records the real screen"]
    fn records_an_area_with_the_camera() {
        std::env::set_var(camera::tests::FAKE, "shown");
        let display = screen::display_under_pointer().unwrap();
        let area = Area { x: 40, y: 40, width: 640, height: 360 };
        let note = records(Chosen { source: Source::display(&display).unwrap(), area: Some(area), display: Some(display) }, mp4(false, true), 2, (640, 360), false, "camera");
        assert_eq!(note, None);
    }

    /// Shows macOS's picker on this thread for a person to pick a display or a window, then records
    /// two seconds of it: run by hand.
    #[test]
    #[ignore = "shows macOS's picker, for a person"]
    fn records_what_is_picked() {
        // The tests have no AppKit on the main thread: macOS's picker is its own window anyway.
        let filter = share_picker::pick_here(Duration::from_secs(120)).unwrap().expect("something picked");
        let source = Source::picked(filter);
        let (size, display) = (source.size(), source.picked_display());
        eprintln!("picked a {} of {size:?} on {display:?}", if source.is_window() { "window" } else { "display" });
        records(Chosen { source, area: None, display }, mp4(true, false), 2, (size.0 & !1, size.1 & !1), true, "picked");
    }
}
