//! Screenshots on Linux and macOS: `rsnip --full`, `--region`, `--text`, `--last` and (on X11 and
//! macOS) `--scroll`, as on Windows. On Linux the desktop's screenshot portal takes the screenshot
//! (see `portal::screenshot`; `grab` for when it won't), on macOS ScreenCaptureKit takes one of
//! every display at once (see `mac::screen::freeze`); RSnip's own picker (see `pick_area`) chooses
//! the part of it, on macOS on whichever display, and the result is copied, saved and opened in
//! the editor as Settings says. The background icon's process does it
//! all (see `background`): on Linux the clipboard only holds what was copied for as long as the
//! process that copied it lives.

use std::path::{Path, PathBuf};
#[cfg(not(any(windows, target_os = "macos")))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use image::RgbaImage;

#[cfg(not(target_os = "macos"))]
use super::background::pick_area;
use super::background::{notify, tell_library};
use super::env::ReadWords;
use super::pick_area::Purpose;
#[cfg(target_os = "macos")]
use super::picking::{self, Picked};
use super::platform;
#[cfg(not(any(windows, target_os = "macos")))]
use super::portal::{self, ScreenCast, Sources};
#[cfg(not(any(windows, target_os = "macos")))]
use super::recorder;
use super::recorder::Area;
use super::words;
use crate::{options, qr};

/// Where the area picked last is kept (a text setting), for `--last`: "x y width height", then the
/// size of the screenshot it was picked on, like "100 50 600 400 1920x1080".
const LAST_AREA: &str = "LastArea";

/// Which part of the screen to capture.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// All of it.
    Full,
    Region,
    /// A region, whose text is copied.
    Text,
    /// The region picked last time.
    Last,
    /// A region scrolled to its end, as one tall image (on X11 and macOS; see `scrolled`).
    Scroll,
}

impl Mode {
    const ALL: [Mode; 5] = [Mode::Full, Mode::Region, Mode::Text, Mode::Last, Mode::Scroll];

    fn name(self) -> &'static str {
        match self {
            Mode::Full => "full",
            Mode::Region => "region",
            Mode::Text => "text",
            Mode::Last => "last",
            Mode::Scroll => "scroll",
        }
    }
}

/// Whether this is an X11 session, where RSnip can read the screen and scroll windows itself (on
/// Wayland only the desktop can).
#[cfg(not(any(windows, target_os = "macos")))]
pub fn x11() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some()
}

/// Whether RSnip can scroll other apps' windows for a scrolling capture: on an X11 desktop (on
/// Wayland an app can't), and on macOS (with the Accessibility permission, asked for then).
pub fn scrolls() -> bool {
    #[cfg(not(target_os = "macos"))]
    return x11();
    #[cfg(target_os = "macos")]
    return true;
}

/// A screenshot to take, after `delay` seconds (0 for none).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Capture {
    pub mode: Mode,
    pub delay: u32,
}

impl Capture {
    /// As written to the background icon's request file: the mode, and the delay if there is one.
    pub fn name(self) -> String {
        match self.delay {
            0 => self.mode.name().into(),
            delay => format!("{} {delay}", self.mode.name()),
        }
    }

    pub fn parse(name: &str) -> Option<Capture> {
        let mut words = name.split_whitespace();
        let first = words.next()?;
        let mode = Mode::ALL.into_iter().find(|m| m.name() == first)?;
        let delay = words.next().map_or(Some(0), |d| d.parse().ok())?;
        words.next().is_none().then_some(Capture { mode, delay })
    }
}

/// Takes the screenshot and delivers it, saying so, or why not. True if it left something on the
/// clipboard, which the process has to stay for.
pub fn take(capture: Capture) -> bool {
    #[cfg(not(any(windows, target_os = "macos")))]
    if capture.mode == Mode::Scroll && !x11() {
        notify("Scrolling capture needs an X11 session", "On Wayland, apps can't scroll other apps' windows. Sign in to an X11 session to use it: on Ubuntu, Ubuntu on Xorg, under the gear on the sign-in screen.");
        return false;
    }
    std::thread::sleep(Duration::from_secs(capture.delay.into()));
    let hide = options::HIDE_WHILE_CAPTURING.read(platform::setting) && platform::instance_running("Gallery");
    if hide {
        tell_library("--hide");
        // It checks twice a second, then the desktop animates it away.
        std::thread::sleep(Duration::from_millis(900));
    }
    let image = shoot(capture.mode);
    if hide {
        tell_library("--show");
    }
    match image {
        // Text recognition (Tesseract, on Linux) is only needed for text: a QR code is read without it.
        Ok(Some(image)) if capture.mode == Mode::Text => copy_text(&image, platform::read_words().as_ref()),
        Ok(Some(image)) => deliver(&image),
        Ok(None) => false,
        Err(e) => {
            notify("Couldn't take the screenshot", &e);
            false
        }
    }
}

/// The screenshot, and the part of it `mode` wants, picked if need be; `None` if the desktop
/// declined or the picker was cancelled.
#[cfg(not(target_os = "macos"))]
fn shoot(mode: Mode) -> Result<Option<RgbaImage>, String> {
    if mode == Mode::Scroll {
        return scrolled();
    }
    let Some(screen) = grab(mode)? else { return Ok(None) };
    let size = (screen.width(), screen.height());
    let last = if mode == Mode::Last { last_area(platform::text_setting(LAST_AREA).as_deref(), size) } else { None };
    let area = match (mode, last) {
        (Mode::Full, _) => return Ok(Some(screen)),
        (_, Some(area)) => area,
        // Nothing picked yet, or on another screen setup: pick one as usual.
        _ => {
            let purpose = if mode == Mode::Text { Purpose::Text } else { Purpose::Capture };
            let Some(area) = pick(&screen, purpose)?.filter(|a| inside(*a, size)) else { return Ok(None) };
            platform::set_text_setting(LAST_AREA, &format!("{} {} {} {} {}x{}", area.x, area.y, area.width, area.height, size.0, size.1));
            area
        }
    };
    Ok(Some(image::imageops::crop_imm(&screen, area.x, area.y, area.width, area.height).to_image()))
}

/// The screenshot on macOS, and the part of it `mode` wants: all the displays as one image for
/// `--full`; otherwise every display frozen at once and the part picked on whichever of them (the
/// last area, for `--last`, on the display under the pointer if it was picked on one that size).
/// `None` if the picker was cancelled.
#[cfg(target_os = "macos")]
fn shoot(mode: Mode) -> Result<Option<RgbaImage>, String> {
    use crate::mac::screen;
    if mode == Mode::Scroll {
        return scrolled();
    }
    may_record()?;
    if mode == Mode::Full {
        return screen::capture_all().map(Some);
    }
    let frozen = screen::freeze()?;
    let crop = |shot: &RgbaImage, area: Area| image::imageops::crop_imm(shot, area.x, area.y, area.width, area.height).to_image();
    let under_pointer = &frozen.shots[0].1;
    let size = under_pointer.dimensions();
    if mode == Mode::Last {
        if let Some(area) = last_area(platform::text_setting(LAST_AREA).as_deref(), size) {
            return Ok(Some(crop(under_pointer, area)));
        }
    }
    // Nothing picked yet, or on another screen setup: pick one as usual.
    let purpose = if mode == Mode::Text { Purpose::Text } else { Purpose::Capture };
    let Some(picked) = pick_frozen(&frozen, purpose)? else { return Ok(None) };
    let Some((_, shot, area)) = picked_on(&frozen.shots, picked) else { return Ok(None) };
    platform::set_text_setting(LAST_AREA, &format!("{} {} {} {} {}x{}", area.x, area.y, area.width, area.height, shot.width(), shot.height()));
    Ok(Some(crop(shot, area)))
}

/// The display among `shots` that `picked` was picked on, its screenshot, and the area of it; `None`
/// if it isn't one of them, or the area isn't on it.
#[cfg(target_os = "macos")]
fn picked_on(shots: &[(crate::mac::screen::Display, RgbaImage)], picked: Picked) -> Option<(&crate::mac::screen::Display, &RgbaImage, Area)> {
    let (display, shot) = shots.get(picked.frame)?;
    let a = picked.area;
    let area = Area { x: a.x, y: a.y, width: a.width, height: a.height };
    inside(area, shot.dimensions()).then_some((display, shot, area))
}

/// Shows every display of `frozen` in the picker at once (see `pick_area::Request`), with the
/// windows that were on them to click and the magnifier as Settings has it; what was picked, or
/// `None` if it was cancelled. Its files are in the runtime folder while it's open.
#[cfg(target_os = "macos")]
pub(super) fn pick_frozen(frozen: &crate::mac::screen::Frozen, purpose: Purpose) -> Result<Option<Picked>, String> {
    use crate::mac::screen;
    let dir = platform::runtime_dir();
    let stem = format!("area-{}", std::process::id());
    // Each named for its display, so the picker opens a window on it.
    let frames: Vec<PathBuf> = frozen.shots.iter().map(|(display, _)| dir.join(screen::frame_name(&stem, display))).collect();
    let windows = dir.join(format!("{stem}-windows.txt"));
    let on_each: Vec<Vec<picking::Area>> = frozen.shots.iter().map(|(display, _)| picking::on_display(&frozen.windows, &display.place())).collect();
    let request = super::pick_area::Request { frames, purpose, windows: Some(windows.clone()), magnifier: options::SHOW_MAGNIFIER.read(platform::setting) };
    let written = std::fs::write(&windows, picking::write_windows(&on_each)).map_err(|e| format!("Can't write {}: {e}", windows.display())).and_then(|()| {
        // Written side by side: there's one for each display, and someone is waiting.
        std::thread::scope(|s| {
            let writing: Vec<_> = frozen.shots.iter().zip(&request.frames).map(|((_, shot), file)| s.spawn(move || write_png(shot, file))).collect();
            writing.into_iter().try_for_each(|w| w.join().unwrap_or_else(|_| Err("Couldn't write the screenshot".into())))
        })
    });
    let picked = written.map(|()| super::background::pick(&request));
    for file in request.frames.iter().chain([&windows]) {
        let _ = std::fs::remove_file(file);
    }
    picked
}

/// A scrolling capture: the part that scrolls is picked on the screen as the X server has it, where
/// it's then scrolled and read (see `scroll`); `None` if the picker was cancelled.
#[cfg(not(any(windows, target_os = "macos")))]
fn scrolled() -> Result<Option<RgbaImage>, String> {
    let screen = from_x_server().map_err(|e| format!("RSnip {e}"))?;
    let size = (screen.width(), screen.height());
    let Some(area) = pick(&screen, Purpose::Scroll)?.filter(|a| inside(*a, size)) else { return Ok(None) };
    super::scroll::capture(area).map(Some)
}

/// A scrolling capture on macOS: the part that scrolls is picked on any display, where it's then
/// scrolled and read (see `mac::scroll`); `None` if the picker was cancelled. Turning another app's
/// wheel needs the Accessibility permission, asked for once, as `may_record` asks for Screen
/// Recording.
#[cfg(target_os = "macos")]
fn scrolled() -> Result<Option<RgbaImage>, String> {
    use crate::mac::scroll;
    if !scroll::allowed() {
        if platform::text_setting(ASKED_TO_SCROLL).is_some() {
            scroll::open_settings();
        } else {
            platform::set_text_setting(ASKED_TO_SCROLL, "1");
            scroll::request();
        }
        return Err(scroll::refused());
    }
    may_record()?;
    let frozen = crate::mac::screen::freeze()?;
    let Some(picked) = pick_frozen(&frozen, Purpose::Scroll)? else { return Ok(None) };
    let Some((display, _, area)) = picked_on(&frozen.shots, picked) else { return Ok(None) };
    scroll::capture(display, image::math::Rect { x: area.x, y: area.y, width: area.width, height: area.height }).map(Some)
}

/// Set once macOS has been asked to let RSnip turn the mouse wheel in other apps (see `scrolled`).
#[cfg(target_os = "macos")]
const ASKED_TO_SCROLL: &str = "AskedToControlComputer";

/// All of the screen (whatever `mode` wants), from the screenshot portal; `None` if it was declined. The portal can refuse
/// without asking (Ubuntu 24.04's GNOME does, for an app started from its menu, and can take a
/// minute to), so then it's read from the X server on an X11 desktop, or taken from a screen the
/// desktop's picker shares, as for recording. Once it has refused it isn't asked again.
#[cfg(not(any(windows, target_os = "macos")))]
fn grab(_mode: Mode) -> Result<Option<RgbaImage>, String> {
    let x11 = x11();
    let refused = if REFUSED.load(Ordering::Relaxed) {
        "it refused before".to_string()
    } else {
        match ask_portal(x11) {
            Ok(Some(file)) => return load(&file).map(Some),
            Ok(None) => return Ok(None),
            Err(e) => {
                REFUSED.store(true, Ordering::Relaxed);
                e
            }
        }
    };
    if x11 {
        return from_x_server().map(Some).map_err(|e| format!("The desktop didn't allow it ({refused}), and {e}"));
    }
    let Some(cast) = ScreenCast::start(Sources::Screen).map_err(|e| format!("The desktop didn't allow it ({refused}), nor sharing the screen: {e}"))? else {
        return Ok(None);
    };
    recorder::snapshot(&cast).map(Some)
}

/// Whether RSnip may record the screen on macOS (through ScreenCaptureKit, see `mac::screen`), or
/// why not.
#[cfg(target_os = "macos")]
fn may_record() -> Result<(), String> {
    use crate::mac::screen;
    if !screen::allowed() {
        // macOS asks the first time it's requested, and never again: after that its Settings pane
        // is opened instead.
        if platform::text_setting(ASKED_TO_RECORD).is_some() {
            screen::open_settings();
        } else {
            platform::set_text_setting(ASKED_TO_RECORD, "1");
            screen::request();
        }
        return Err(screen::refused());
    }
    Ok(())
}

/// Set once macOS has been asked to let RSnip record the screen (see `may_record`).
#[cfg(target_os = "macos")]
const ASKED_TO_RECORD: &str = "AskedToRecordScreen";

/// The portal refused a screenshot (or took too long to answer), so it isn't asked again.
#[cfg(not(any(windows, target_os = "macos")))]
static REFUSED: AtomicBool = AtomicBool::new(false);

/// How long the portal is waited for on an X11 desktop, where the screen can be read without it.
#[cfg(not(any(windows, target_os = "macos")))]
const PORTAL_WAIT: Duration = Duration::from_secs(3);

/// Asks the portal for a screenshot (see `portal::screenshot`). On an X11 desktop no answer within
/// `PORTAL_WAIT` counts as a refusal; a screenshot that comes after all is deleted.
#[cfg(not(any(windows, target_os = "macos")))]
fn ask_portal(x11: bool) -> Result<Option<PathBuf>, String> {
    if !x11 {
        return portal::screenshot();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Err(std::sync::mpsc::SendError(Ok(Some(file)))) = tx.send(portal::screenshot()) {
            let _ = std::fs::remove_file(file);
        }
    });
    rx.recv_timeout(PORTAL_WAIT).unwrap_or_else(|_| Err(format!("no answer in {} s", PORTAL_WAIT.as_secs())))
}

/// Forgets that the portal refused, as a new process would.
#[cfg(not(any(windows, target_os = "macos")))]
#[cfg(test)]
pub fn forget_refusal() {
    REFUSED.store(false, Ordering::Relaxed);
}

/// All of the screen, as the X server has it (only on an X11 desktop: on Wayland its windows
/// aren't there).
#[cfg(not(any(windows, target_os = "macos")))]
fn from_x_server() -> Result<RgbaImage, String> {
    use x11rb::connection::Connection as _;
    let failed = |e: &dyn std::fmt::Display| format!("couldn't read the screen: {e}");
    let (conn, number) = x11rb::connect(None).map_err(|e| failed(&e))?;
    let screen = &conn.setup().roots[number];
    read_x_area(&conn, screen.root, (0, 0), (screen.width_in_pixels, screen.height_in_pixels)).map_err(|e| failed(&e))
}

/// The part of `window` (the root window, for the screen) at `at` of `size`, as the X server has it.
#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn read_x_area(conn: &impl x11rb::connection::Connection, window: u32, at: (i16, i16), size: (u16, u16)) -> Result<RgbaImage, String> {
    use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder};
    let (width, height) = size;
    let image = conn.get_image(ImageFormat::Z_PIXMAP, window, at.0, at.1, width, height, !0).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
    // As every desktop's X server has it: 24-bit colour, four bytes a pixel, blue first.
    let pixels = usize::from(width) * usize::from(height);
    if !matches!(image.depth, 24 | 32) || conn.setup().image_byte_order != ImageOrder::LSB_FIRST || image.data.len() != pixels * 4 {
        return Err(format!("{}-bit colour isn't supported", image.depth));
    }
    let mut rgba = image.data;
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    RgbaImage::from_raw(width.into(), height.into(), rgba).ok_or_else(|| "the wrong number of pixels".into())
}

/// The screenshot the portal saved. It's deleted: it was made for RSnip, and where the desktop
/// puts it can be the folder its own tool saves to, where `bring_in` would take it for a second
/// screenshot.
// macOS's screenshots come from ScreenCaptureKit, not a file.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn load(file: &Path) -> Result<RgbaImage, String> {
    let unreadable = |e: &dyn std::fmt::Display| format!("Couldn't read the screenshot: {e}");
    // Read and deleted at once, before `bring_in` (in the library's process too) finds it.
    let bytes = std::fs::read(file).map_err(|e| unreadable(&e))?;
    let _ = std::fs::remove_file(file);
    image::load_from_memory(&bytes).map(|i| i.to_rgba8()).map_err(|e| unreadable(&e))
}

/// Shows `screen` to pick an area on; `None` if that was cancelled.
#[cfg(not(target_os = "macos"))]
fn pick(screen: &RgbaImage, purpose: Purpose) -> Result<Option<Area>, String> {
    let file = platform::runtime_dir().join(format!("area-{}.png", std::process::id()));
    write_png(screen, &file)?;
    let area = pick_area(&file, purpose);
    let _ = std::fs::remove_file(&file);
    Ok(area)
}

/// The area kept in `saved` (see `LAST_AREA`), if it was picked on a screenshot of this size.
fn last_area(saved: Option<&str>, size: (u32, u32)) -> Option<Area> {
    let fields: Vec<&str> = saved?.split_whitespace().collect();
    let [x, y, width, height, picked_on] = fields[..] else { return None };
    let (picked_width, picked_height) = picked_on.split_once('x')?;
    let picked_size = (picked_width.parse().ok()?, picked_height.parse().ok()?);
    let area = Area { x: x.parse().ok()?, y: y.parse().ok()?, width: width.parse().ok()?, height: height.parse().ok()? };
    (picked_size == size && inside(area, size)).then_some(area)
}

/// Whether `area` has some size and is in a screenshot of `size`.
fn inside(area: Area, size: (u32, u32)) -> bool {
    let fits = |start: u32, length: u32, whole: u32| length > 0 && start.checked_add(length).is_some_and(|end| end <= whole);
    fits(area.x, area.width, size.0) && fits(area.y, area.height, size.1)
}

/// Copies the screenshot and saves it, or opens it in the editor, as Settings says; as on Windows,
/// the editor works on files, so opening it saves it too. True if it was copied.
fn deliver(image: &RgbaImage) -> bool {
    let get = platform::setting;
    let copied = match platform::copy_image(image) {
        Ok(()) => true,
        Err(e) => {
            notify("Couldn't copy screenshot", &e);
            false
        }
    };
    let (save, edit, tell) = (options::SAVE_TO_FOLDER.read(get), options::OPEN_EDITOR.read(get), options::NOTIFY.read(get));
    if !save && !edit {
        if copied && tell {
            notify("Screenshot copied", &platform::keys("Paste it anywhere with Ctrl+V."));
        }
        return copied;
    }
    let path = match save_png(image, &platform::screenshots_dir()) {
        Ok(path) => path,
        Err(e) => {
            notify("Couldn't save screenshot", &e);
            return copied;
        }
    };
    if edit {
        platform::spawn_self(&[&path.to_string_lossy()]);
    } else if tell {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let title = if copied { "Screenshot copied to clipboard" } else { "Screenshot saved" };
        notify(title, &format!("{name} is in your screenshots folder."));
    }
    copied
}

/// Saves `image` in `dir`, named as on Windows ("Screenshot 2026-10-24 091500.png").
fn save_png(image: &RgbaImage, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    let path = platform::new_path(dir, "Screenshot", "png");
    write_png(image, &path)?;
    Ok(path)
}

/// Writes `image` as a PNG, fast rather than small: a screenshot is big, and someone is waiting.
fn write_png(image: &RgbaImage, path: &Path) -> Result<(), String> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::ImageEncoder;
    let file = std::fs::File::create(path).map_err(|e| format!("Can't write {}: {e}", path.display()))?;
    let rgb = image::DynamicImage::ImageRgba8(image.clone()).to_rgb8();
    PngEncoder::new_with_quality(std::io::BufWriter::new(file), CompressionType::Fast, FilterType::Sub)
        .write_image(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)
        .map_err(|e| format!("Can't encode PNG: {e}"))
}

/// The QR codes in `image`, or else the text `read` recognises in it (`None`: there's no text
/// recognition, which on Linux means Tesseract isn't installed).
fn read_area(image: &RgbaImage, read: Option<&ReadWords>) -> Result<qr::Found, String> {
    qr::code_or_text(qr::find_in_rgba(image), || match read {
        Some(read) => read(image).map(|found| words::text(&found)),
        None => Err(NO_TEXT_RECOGNITION.into()),
    })
}

/// Why text can't be read when there's nothing to read it.
#[cfg(not(target_os = "macos"))]
const NO_TEXT_RECOGNITION: &str = "Copying text needs Tesseract: install the tesseract-ocr package";
/// Why text can't be read when there's nothing to read it: not normally reached, as Vision is always there.
#[cfg(target_os = "macos")]
const NO_TEXT_RECOGNITION: &str = "Copying text needs text recognition, which isn't available here";

/// Copies the QR codes in `image`, or else its text. True if it was copied.
fn copy_text(image: &RgbaImage, read: Option<&ReadWords>) -> bool {
    let found = match read_area(image, read) {
        Ok(found) => found,
        Err(e) => {
            notify("Couldn't read the text", &e);
            return false;
        }
    };
    let Some((copy, title, text)) = found.message() else {
        notify("No text found", "Try selecting the text more closely.");
        return false;
    };
    if let Err(e) = platform::copy_text(&copy) {
        notify("Couldn't copy the text", &e);
        return false;
    }
    notify(&title, &text);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_area_for_a_screen_of_the_same_size() {
        let area = Area { x: 100, y: 50, width: 600, height: 400 };
        assert_eq!(last_area(Some("100 50 600 400 1920x1080"), (1920, 1080)), Some(area));
        assert_eq!(last_area(Some("100 50 600 400 1920x1080"), (2560, 1440)), None, "another screen");
        assert_eq!(last_area(Some("100 50 600 400 1920x1080"), (1080, 1920)), None, "turned round");
        assert_eq!(last_area(None, (1920, 1080)), None, "never picked");
    }

    #[test]
    fn ignores_what_is_damaged_or_not_on_the_screen() {
        for saved in [
            "",
            "100 50 600 400",
            "100 50 600 400 1920",
            "100 50 600 400 1920x",
            "100 50 600 400 1920x1080 1",
            "100 50 600 four 1920x1080",
            "-1 50 600 400 1920x1080",
            "100 50 0 400 1920x1080",
            "1500 50 600 400 1920x1080",
            "100 800 600 400 1920x1080",
            "4294967295 0 2 1 1920x1080",
        ] {
            assert_eq!(last_area(Some(saved), (1920, 1080)), None, "{saved:?}");
        }
        assert!(inside(Area { x: 1320, y: 680, width: 600, height: 400 }, (1920, 1080)), "up to the edge");
    }

    #[test]
    fn copies_a_qr_code_without_text_recognition() {
        let url = "https://example.com/from-linux";
        let found = read_area(&qr::example(url, 3, (20, 20), (300, 200)), None).unwrap();
        assert_eq!(found, qr::Found::Codes(vec![url.into()]));
        let plain = RgbaImage::from_pixel(300, 80, image::Rgba([255, 255, 255, 255]));
        #[cfg(not(target_os = "macos"))]
        assert!(read_area(&plain, None).unwrap_err().contains("Tesseract"), "no code, and nothing to read the text");
        #[cfg(target_os = "macos")]
        assert!(read_area(&plain, None).unwrap_err().contains("text recognition"), "no code, and nothing to read the text");
        let read: ReadWords = std::sync::Arc::new(|_| Ok(words::example(&["Hello there"])));
        assert_eq!(read_area(&plain, Some(&read)), Ok(qr::Found::Text("Hello there".into())));
    }

    #[test]
    fn saves_a_png_named_like_windows_captures() {
        let dir = super::super::tests::sandbox_dir("screenshot-save").join("RSnip");
        let image = RgbaImage::from_fn(40, 30, |x, y| image::Rgba([x as u8 * 6, y as u8 * 8, 99, 255]));
        let path = save_png(&image, &dir).unwrap();
        assert!(crate::options::saved_to_by_rsnip(&dir), "{} is named as RSnip names screenshots", path.display());
        assert_eq!(image::open(&path).unwrap().to_rgba8(), image, "as it was taken");
        assert_ne!(save_png(&image, &dir).unwrap(), path, "the next one is another file");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn says_how_to_allow_screen_recording_when_macos_refuses() {
        let said = crate::mac::screen::refused();
        let pane = crate::mac::screen::pane();
        assert!(said.contains(&format!("Allow RSnip, or the app it was started from, under System Settings > Privacy & Security > {pane}.")), "{said}");
    }

    /// Two displays as `mac::screen::freeze` gives them: a Retina laptop under the pointer, and a
    /// 1080p display to its left, each painted its own colour.
    #[cfg(target_os = "macos")]
    fn two_displays() -> Vec<(crate::mac::screen::Display, RgbaImage)> {
        use crate::mac::screen::{Display, Frame};
        let laptop = Display { id: 1, frame: Frame { x: 0.0, y: 0.0, width: 1512.0, height: 982.0 }, scale: 2.0, pixels: (3024, 1964) };
        let left = Display { id: 2, frame: Frame { x: -1920.0, y: -200.0, width: 1920.0, height: 1080.0 }, scale: 1.0, pixels: (1920, 1080) };
        vec![(laptop, RgbaImage::from_pixel(3024, 1964, image::Rgba([200, 0, 0, 255]))), (left, RgbaImage::from_fn(1920, 1080, |x, y| image::Rgba([0, (x % 256) as u8, (y % 256) as u8, 255])))]
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cuts_the_capture_from_the_display_it_was_picked_on() {
        let shots = two_displays();
        let picked = Picked { frame: 1, area: picking::Area { x: 300, y: 40, width: 100, height: 50 } };
        let (display, shot, area) = picked_on(&shots, picked).unwrap();
        assert_eq!(display.id, 2, "the second display");
        assert_eq!(area, Area { x: 300, y: 40, width: 100, height: 50 });
        let cut = image::imageops::crop_imm(shot, area.x, area.y, area.width, area.height).to_image();
        assert_eq!(*cut.get_pixel(0, 0), image::Rgba([0, (300 % 256) as u8, 40, 255]), "from the second's frame: green is x, blue y");
        let whole = Picked { frame: 0, area: picking::Area { x: 0, y: 0, width: 3024, height: 1964 } };
        assert_eq!(picked_on(&shots, whole).map(|(d, _, a)| (d.id, a.width)), Some((1, 3024)), "all of the first");
        assert!(picked_on(&shots, Picked { frame: 2, ..picked }).is_none(), "no third display");
        assert!(picked_on(&shots, Picked { frame: 1, area: picking::Area { x: 1900, y: 0, width: 100, height: 10 } }).is_none(), "off the second's edge");
    }

    #[test]
    fn deletes_the_portals_file_once_loaded() {
        let dir = super::super::tests::sandbox_dir("screenshot-load");
        let (file, junk) = (dir.join("Screenshot from 2026-10-24 09-15-00.png"), dir.join("junk.png"));
        let image = RgbaImage::from_pixel(8, 6, image::Rgba([1, 2, 3, 255]));
        write_png(&image, &file).unwrap();
        std::fs::write(&junk, b"not a picture").unwrap();
        assert_eq!(load(&file).unwrap(), image);
        assert!(!file.exists(), "it was only made for RSnip");
        assert!(load(&junk).unwrap_err().starts_with("Couldn't read the screenshot"));
        assert!(load(&file).is_err(), "nothing there now");
    }
}
