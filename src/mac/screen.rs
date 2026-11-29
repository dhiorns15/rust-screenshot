//! The displays (id, frame in points, scale), the Screen Recording permission
//! (`CGPreflightScreenCaptureAccess`, `CGRequestScreenCaptureAccess`) and ScreenCaptureKit's
//! screenshots of a display or a part of one, as RGBA, without the pointer.
//!
//! ScreenCaptureKit answers on its own dispatch queues, so this works from a process with no AppKit
//! run loop (the one-shot `rsnip --full`): each call waits for its answer, for `WAIT` at most.

use std::ptr::NonNull;
use std::sync::mpsc::{channel, Sender};
use std::time::Duration;

use block2::RcBlock;
use image::RgbaImage;
use objc2::rc::Retained;
use objc2::AnyThread as _;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGBitmapInfo, CGDataProvider, CGDirectDisplayID, CGDisplayMode, CGEvent, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo, CGImageComponentInfo};
use objc2_foundation::{NSArray, NSError, NSProcessInfo};
use objc2_screen_capture_kit::{SCContentFilter, SCDisplay, SCScreenshotManager, SCShareableContent, SCStreamConfiguration};

use image::math::Rect as Area;

/// How long ScreenCaptureKit is waited for, for the displays and for each screenshot.
const WAIT: Duration = Duration::from_secs(10);

/// What users are told to do when the Screen Recording permission is missing. It writes itself out
/// (`{ALLOW}` in a `format!`) rather than being a fixed string, because the pane it names isn't
/// called the same on every macOS RSnip runs on: see `pane`.
pub const ALLOW: Allow = Allow;

/// The sentence `ALLOW` writes: where in System Settings RSnip is allowed to record the screen.
pub struct Allow;

impl std::fmt::Display for Allow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Allow RSnip, or the app it was started from, under System Settings > Privacy & Security > {}.", pane())
    }
}

/// The name of the Screen Recording pane of System Settings, as the macOS RSnip runs on has it.
pub fn pane() -> &'static str {
    pane_on(NSProcessInfo::processInfo().operatingSystemVersion().majorVersion)
}

/// The pane's name on macOS `major`: "Screen Recording" on macOS 14, "Screen & System Audio
/// Recording" from macOS 15, which put recording other apps' sound in the same pane.
fn pane_on(major: isize) -> &'static str {
    if major >= 15 {
        "Screen & System Audio Recording"
    } else {
        "Screen Recording"
    }
}

/// The address of that pane of System Settings.
const SETTINGS_PANE: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";

/// A rectangle in points, in global coordinates with the origin at the top left of the main display
/// (as CoreGraphics has them, and the pointer's position).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Frame {
    /// Whether `point` is in it (its left and top edges are, its right and bottom ones the next
    /// display's).
    fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
}

/// A display, as the Mac has it arranged.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Display {
    /// Its `CGDirectDisplayID`.
    pub id: u32,
    /// Where it is, in points.
    pub frame: Frame,
    /// Pixels to a point: 2 on a Retina display.
    pub scale: f64,
    /// Its size in pixels.
    pub pixels: (u32, u32),
}

impl Display {
    /// Its size in pixels at `scale` pixels to a point.
    fn pixels_at(&self, scale: f64) -> (u32, u32) {
        ((self.frame.width * scale).round() as u32, (self.frame.height * scale).round() as u32)
    }

    /// `area` (in this display's pixels) in points from its top left corner, which is how
    /// ScreenCaptureKit takes a part of it.
    fn points(&self, area: Area) -> CGRect {
        let at = |pixels: u32| f64::from(pixels) / self.scale;
        CGRect::new(CGPoint::new(at(area.x), at(area.y)), CGSize::new(at(area.width), at(area.height)))
    }
}

/// The displays in use, the main one (with the menu bar) first.
pub fn displays() -> Vec<Display> {
    let mut ids = [0 as CGDirectDisplayID; 32];
    let mut count = 0u32;
    // SAFETY: the list has room for the 32 it's told, and the count is a valid place to write.
    let failed = unsafe { objc2_core_graphics::CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if failed != objc2_core_graphics::CGError::Success {
        return Vec::new();
    }
    let main = objc2_core_graphics::CGMainDisplayID();
    let mut found: Vec<Display> = ids[..count as usize].iter().filter_map(|&id| display(id)).collect();
    found.sort_by_key(|d| d.id != main);
    found
}

/// The display `id`, if it's in use and has a size.
fn display(id: CGDirectDisplayID) -> Option<Display> {
    let bounds = objc2_core_graphics::CGDisplayBounds(id);
    let mode = objc2_core_graphics::CGDisplayCopyDisplayMode(id)?;
    let (wide, high) = (CGDisplayMode::pixel_width(Some(&mode)) as f64, CGDisplayMode::pixel_height(Some(&mode)) as f64);
    let frame = Frame { x: bounds.origin.x, y: bounds.origin.y, width: bounds.size.width, height: bounds.size.height };
    if frame.width <= 0.0 || frame.height <= 0.0 || wide <= 0.0 {
        return None;
    }
    // The mode's pixels aren't turned with a rotated display, so the longer sides are compared.
    let scale = wide.max(high) / frame.width.max(frame.height);
    let mut display = Display { id, frame, scale, pixels: (0, 0) };
    display.pixels = display.pixels_at(scale);
    Some(display)
}

/// The display the mouse pointer is on (the main one if it's somehow on none); `None` if there's
/// no display at all.
pub fn display_under_pointer() -> Option<Display> {
    let all = displays();
    let event = CGEvent::new(None);
    let at = CGEvent::location(event.as_deref());
    containing(&all, (at.x, at.y)).or(all.first()).copied()
}

/// The display in `displays` that `point` is on.
fn containing(displays: &[Display], point: (f64, f64)) -> Option<&Display> {
    displays.iter().find(|d| d.frame.contains(point))
}

/// How high the main display is, in points: AppKit counts up from its bottom edge.
pub fn main_height() -> f64 {
    objc2_core_graphics::CGDisplayBounds(objc2_core_graphics::CGMainDisplayID()).size.height
}

/// What to name a file of a screenshot of `display` for the picker, starting `stem`, so the picker
/// opens on the display it came from (see `display_of_frame`).
pub fn frame_name(stem: &str, display: &Display) -> String {
    format!("{stem}-display-{}.png", display.id)
}

/// The display the screenshot in `file` came from, as its name says (see `frame_name`), or else
/// the one under the pointer.
pub fn display_of_frame(file: &std::path::Path) -> Option<Display> {
    let all = displays();
    named_id(file).and_then(|id| all.iter().find(|d| d.id == id).copied()).or_else(display_under_pointer)
}

/// The display id in a file's name made by `frame_name`.
fn named_id(file: &std::path::Path) -> Option<u32> {
    file.file_stem()?.to_str()?.rsplit_once("-display-")?.1.parse().ok()
}

/// Whether RSnip may record the screen. Without the permission ScreenCaptureKit gives only the
/// desktop's background, or fails.
pub fn allowed() -> bool {
    objc2_core_graphics::CGPreflightScreenCaptureAccess()
}

/// Asks for the Screen Recording permission: macOS shows its prompt the first time and does nothing
/// after that. True if it's allowed already.
pub fn request() -> bool {
    objc2_core_graphics::CGRequestScreenCaptureAccess()
}

/// What users are told when RSnip may not record the screen.
pub fn refused() -> String {
    format!("macOS didn't let RSnip see the screen. {ALLOW}")
}

/// Opens the Screen Recording pane of System Settings (named as `pane` says).
pub fn open_settings() {
    let _ = std::process::Command::new("open").arg(SETTINGS_PANE).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
}

/// A ScreenCaptureKit object handed from its queue to the thread waiting for it.
struct Handed<T>(T);

// SAFETY: ScreenCaptureKit's content, display and filter objects are immutable once made, and only
// the thread that waited for one uses it.
unsafe impl<T> Send for Handed<T> {}

/// Waits up to `WAIT` for what `start` sends, saying `what` timed out if nothing comes.
fn wait<T: Send + 'static>(what: &str, start: impl FnOnce(Sender<Result<T, String>>)) -> Result<T, String> {
    let (tx, rx) = channel();
    start(tx);
    rx.recv_timeout(WAIT).unwrap_or_else(|_| Err(format!("macOS didn't give RSnip {what} within {} s", WAIT.as_secs())))
}

/// What went wrong, from macOS's error, saying how to allow it when it's the permission.
fn failure(what: &str, error: Option<&NSError>) -> String {
    if !allowed() {
        return refused();
    }
    match error {
        Some(e) => format!("macOS couldn't give RSnip {what}: {}", e.localizedDescription()),
        None => format!("macOS couldn't give RSnip {what}"),
    }
}

/// What can be captured now: ScreenCaptureKit's displays, with no windows but those on screen.
fn shareable() -> Result<Retained<SCShareableContent>, String> {
    let what = "the list of displays";
    wait(what, |tx| {
        let handler = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: both are null or valid for the call; the content is kept by retaining it.
            let answer = match unsafe { Retained::retain(content) } {
                Some(content) => Ok(Handed(content)),
                None => Err(failure(what, unsafe { error.as_ref() })),
            };
            let _ = tx.send(answer);
        });
        // SAFETY: the handler takes the arguments ScreenCaptureKit gives it.
        unsafe { SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(false, true, &handler) };
    })
    .map(|handed| handed.0)
}

/// ScreenCaptureKit's display for `display`, in `content`.
fn find(content: &SCShareableContent, display: &Display) -> Result<Retained<SCDisplay>, String> {
    // SAFETY: plain getters.
    unsafe { content.displays() }.iter().find(|d| unsafe { d.displayID() } == display.id).ok_or_else(|| "That display isn't there any more".to_string())
}

/// ScreenCaptureKit's display for `display`, to make a stream of it (as the recorder does).
pub fn sc_display(display: &Display) -> Result<Retained<SCDisplay>, String> {
    let content = shareable()?;
    find(&content, display)
}

/// A display to take screenshots of, looked up once: finding it takes a ScreenCaptureKit round
/// trip, so a scrolling capture, which takes many, keeps one of these.
pub struct Source {
    display: Display,
    filter: Retained<SCContentFilter>,
}

impl Source {
    /// The display `display`, with all of its windows.
    pub fn new(display: &Display) -> Result<Source, String> {
        let content = shareable()?;
        Self::in_content(&content, display)
    }

    fn in_content(content: &SCShareableContent, display: &Display) -> Result<Source, String> {
        let sc = find(content, display)?;
        // SAFETY: an empty list of windows to leave out.
        let filter = unsafe { SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &sc, &NSArray::new()) };
        Ok(Source { display: *display, filter })
    }

    /// All of the display, at its own pixel size.
    pub fn capture(&self) -> Result<RgbaImage, String> {
        let (width, height) = self.display.pixels;
        self.shoot(None, (width, height))
    }

    /// The part `area` (in the display's pixels) of the display, pixel for pixel.
    pub fn capture_rect(&self, area: Area) -> Result<RgbaImage, String> {
        let (width, height) = self.display.pixels;
        if area.width == 0 || area.height == 0 || area.x.saturating_add(area.width) > width || area.y.saturating_add(area.height) > height {
            return Err(format!("{}×{} at {}, {} isn't on the {width}×{height} display", area.width, area.height, area.x, area.y));
        }
        self.shoot(Some(self.display.points(area)), (area.width, area.height))
    }

    /// The display at `scale` pixels to a point, for composing displays of different scales.
    fn capture_at(&self, scale: f64) -> Result<RgbaImage, String> {
        self.shoot(None, self.display.pixels_at(scale))
    }

    /// A screenshot of `part` of the display (in points; all of it if `None`) at `size` pixels.
    fn shoot(&self, part: Option<CGRect>, size: (u32, u32)) -> Result<RgbaImage, String> {
        let what = "the screenshot";
        // SAFETY: setters on a configuration made here, with values in range.
        let config = unsafe {
            let config = SCStreamConfiguration::new();
            config.setWidth(size.0 as usize);
            config.setHeight(size.1 as usize);
            // As on Windows and Linux, without the pointer.
            config.setShowsCursor(false);
            // Blue, green, red, alpha: 'BGRA'.
            config.setPixelFormat(u32::from_be_bytes(*b"BGRA"));
            // A PNG without a colour profile is taken to be sRGB, so the colours are made so.
            config.setColorSpaceName(objc2_core_graphics::kCGColorSpaceSRGB);
            if let Some(part) = part {
                config.setSourceRect(part);
            }
            config
        };
        wait(what, |tx| {
            let handler = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
                // SAFETY: the image is null or valid for the call, and is read before it returns.
                let answer = match NonNull::new(image) {
                    Some(image) => rgba(unsafe { image.as_ref() }),
                    None => Err(failure(what, unsafe { error.as_ref() })),
                };
                let _ = tx.send(answer);
            });
            // SAFETY: the handler takes the arguments ScreenCaptureKit gives it.
            unsafe { SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(&self.filter, &config, Some(&handler)) };
        })
    }
}

/// All of `display`, at its own pixel size.
pub fn capture(display: &Display) -> Result<RgbaImage, String> {
    Source::new(display)?.capture()
}

/// The part `area` (in `display`'s pixels) of `display`. Each call looks the display up again; keep
/// a `Source` to take many.
#[cfg_attr(not(test), allow(dead_code))] // The scrolling capture keeps a `Source` instead.
pub fn capture_rect(display: &Display, area: Area) -> Result<RgbaImage, String> {
    Source::new(display)?.capture_rect(area)
}

/// All the displays, as one image laid out as they're arranged, at the largest scale among them.
pub fn capture_all() -> Result<RgbaImage, String> {
    let displays = displays();
    let Some(layout) = Layout::of(&displays) else { return Err("macOS says there's no display".into()) };
    let content = shareable()?;
    let mut whole = RgbaImage::from_pixel(layout.size.0, layout.size.1, image::Rgba([0, 0, 0, 255]));
    for (display, at) in displays.iter().zip(&layout.places) {
        let shot = Source::in_content(&content, display)?.capture_at(layout.scale)?;
        image::imageops::replace(&mut whole, &shot, at.0.into(), at.1.into());
    }
    Ok(whole)
}

/// Where displays go in one image of them all.
#[derive(PartialEq, Debug)]
struct Layout {
    /// Pixels to a point, the largest any display has.
    scale: f64,
    /// The image's size in pixels.
    size: (u32, u32),
    /// Each display's top left corner in it, in the order given.
    places: Vec<(u32, u32)>,
}

impl Layout {
    fn of(displays: &[Display]) -> Option<Layout> {
        let scale = displays.iter().map(|d| d.scale).reduce(f64::max)?;
        let left = displays.iter().map(|d| d.frame.x).reduce(f64::min)?;
        let top = displays.iter().map(|d| d.frame.y).reduce(f64::min)?;
        let places: Vec<(u32, u32)> = displays.iter().map(|d| (((d.frame.x - left) * scale).round() as u32, ((d.frame.y - top) * scale).round() as u32)).collect();
        let (mut width, mut height) = (0, 0);
        for (display, at) in displays.iter().zip(&places) {
            let (w, h) = display.pixels_at(scale);
            (width, height) = (width.max(at.0 + w), height.max(at.1 + h));
        }
        Some(Layout { scale, size: (width, height), places })
    }
}

/// `image` as RGBA, opaque: ScreenCaptureKit gives blue, green, red, alpha, alpha premultiplied,
/// with rows that can be longer than the pixels in them.
fn rgba(image: &CGImage) -> Result<RgbaImage, String> {
    let (width, height) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    let info = CGImage::bitmap_info(Some(image));
    let alpha = CGImage::alpha_info(Some(image));
    let little = info.0 & CGBitmapInfo::ByteOrderInfoMask.0 == CGImageByteOrderInfo::Order32Little.0;
    let alpha_first = matches!(alpha, CGImageAlphaInfo::PremultipliedFirst | CGImageAlphaInfo::First | CGImageAlphaInfo::NoneSkipFirst);
    let bits = CGImage::bits_per_pixel(Some(image));
    if bits != 32 || CGImage::bits_per_component(Some(image)) != 8 || info.0 & CGBitmapInfo::ComponentInfoMask.0 != CGImageComponentInfo::Integer.0 {
        return Err(format!("macOS gave the screenshot in a form RSnip doesn't read ({bits} bits a pixel)"));
    }
    let data = CGDataProvider::data(CGImage::data_provider(Some(image)).as_deref()).ok_or("macOS gave the screenshot without its pixels")?;
    let bytes = data.to_vec();
    to_rgba(&bytes, (width as u32, height as u32), CGImage::bytes_per_row(Some(image)), channels(alpha_first, little)).ok_or_else(|| "macOS gave the screenshot with too few pixels".into())
}

/// Where red, green and blue are in a pixel's four bytes: a 32-bit word of alpha then the colours
/// (`alpha_first`) or the colours then alpha, its bytes most significant first unless `little`.
fn channels(alpha_first: bool, little: bool) -> [usize; 3] {
    let big = if alpha_first { [1, 2, 3] } else { [0, 1, 2] };
    if little {
        big.map(|i| 3 - i)
    } else {
        big
    }
}

/// `size` pixels of four bytes, `stride` bytes to a row, as opaque RGBA with red, green and blue
/// where `channels` says. `None` if there are too few bytes.
fn to_rgba(bytes: &[u8], size: (u32, u32), stride: usize, channels: [usize; 3]) -> Option<RgbaImage> {
    let (width, height) = (size.0 as usize, size.1 as usize);
    if stride < width * 4 || bytes.len() < stride * height.saturating_sub(1) + width * 4 {
        return None;
    }
    let mut out = Vec::with_capacity(width * height * 4);
    for row in bytes.chunks(stride).take(height) {
        for pixel in row[..width * 4].chunks_exact(4) {
            // What's on the screen is opaque: alpha below 255 is only ever over black.
            out.extend_from_slice(&[pixel[channels[0]], pixel[channels[1]], pixel[channels[2]], 255]);
        }
    }
    RgbaImage::from_raw(size.0, size.1, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(id: u32, x: f64, y: f64, width: f64, height: f64, scale: f64) -> Display {
        let mut d = Display { id, frame: Frame { x, y, width, height }, scale, pixels: (0, 0) };
        d.pixels = d.pixels_at(scale);
        d
    }

    #[test]
    fn lays_out_one_display_as_it_is() {
        let retina = display(1, 0.0, 0.0, 1204.0, 753.0, 2.0);
        assert_eq!(retina.pixels, (2408, 1506));
        assert_eq!(Layout::of(&[retina]), Some(Layout { scale: 2.0, size: (2408, 1506), places: vec![(0, 0)] }));
        assert_eq!(Layout::of(&[]), None);
    }

    #[test]
    fn lays_out_displays_as_arranged_at_the_largest_scale() {
        // A Retina laptop, with a 1080p display to its left and a little higher.
        let laptop = display(1, 0.0, 0.0, 1512.0, 982.0, 2.0);
        let left = display(2, -1920.0, -200.0, 1920.0, 1080.0, 1.0);
        let layout = Layout::of(&[laptop, left]).unwrap();
        assert_eq!(layout.scale, 2.0);
        assert_eq!(layout.places, vec![(3840, 400), (0, 0)]);
        assert_eq!(layout.size, (3840 + 3024, 400 + 1964), "the laptop reaches lowest");
        // One above the other, the lower at 1×.
        let below = display(3, 100.0, 982.0, 1280.0, 720.0, 1.0);
        let layout = Layout::of(&[laptop, below]).unwrap();
        assert_eq!(layout.places, vec![(0, 0), (200, 1964)]);
        assert_eq!(layout.size, (3024, 1964 + 1440));
    }

    #[test]
    fn finds_the_display_a_point_is_on() {
        let laptop = display(1, 0.0, 0.0, 1512.0, 982.0, 2.0);
        let left = display(2, -1920.0, -200.0, 1920.0, 1080.0, 1.0);
        let all = [laptop, left];
        assert_eq!(containing(&all, (10.0, 10.0)).map(|d| d.id), Some(1));
        assert_eq!(containing(&all, (-1.0, 500.0)).map(|d| d.id), Some(2));
        assert_eq!(containing(&all, (0.0, 0.0)).map(|d| d.id), Some(1), "the left and top edges are its own");
        assert_eq!(containing(&all, (1512.0, 10.0)).map(|d| d.id), None, "the right edge is past it");
        assert_eq!(containing(&all, (-100.0, -300.0)).map(|d| d.id), None, "above the one on the left");
    }

    #[test]
    fn names_the_display_a_frame_is_of() {
        let retina = display(69734208, 0.0, 0.0, 1204.0, 753.0, 2.0);
        let name = frame_name("area-123", &retina);
        assert_eq!(name, "area-123-display-69734208.png");
        assert_eq!(named_id(&std::path::Path::new("/tmp").join(name)), Some(69734208));
        assert_eq!(named_id(std::path::Path::new("/tmp/area-123.png")), None, "as other systems name it");
        assert_eq!(named_id(std::path::Path::new("/tmp/area-display-x.png")), None);
    }

    #[test]
    fn turns_pixels_into_points_on_the_display() {
        let retina = display(1, 300.0, 0.0, 1204.0, 753.0, 2.0);
        let r = retina.points(Area { x: 100, y: 51, width: 600, height: 401 });
        assert_eq!((r.origin.x, r.origin.y, r.size.width, r.size.height), (50.0, 25.5, 300.0, 200.5), "from its own corner, not the global one");
        let plain = display(2, 0.0, 0.0, 1920.0, 1080.0, 1.0);
        let r = plain.points(Area { x: 7, y: 9, width: 11, height: 13 });
        assert_eq!((r.origin.x, r.origin.y, r.size.width, r.size.height), (7.0, 9.0, 11.0, 13.0));
        assert_eq!(display(3, 0.0, 0.0, 1440.0, 900.0, 1.5).pixels, (2160, 1350), "a scaled mode");
    }

    #[test]
    fn reads_blue_green_red_alpha_with_padded_rows() {
        // Two pixels a row and 4 bytes of padding, alpha first in a little-endian word: B G R A.
        let bytes = [
            1, 2, 3, 255, 4, 5, 6, 255, 0, 0, 0, 0, //
            7, 8, 9, 128, 10, 11, 12, 0, 0, 0, 0, 0,
        ];
        let image = to_rgba(&bytes, (2, 2), 12, channels(true, true)).unwrap();
        assert_eq!(image.as_raw(), &[3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255], "red first, and opaque");
        assert_eq!(to_rgba(&bytes[..19], (2, 2), 12, channels(true, true)), None, "too short");
        assert_eq!(to_rgba(&bytes, (4, 2), 12, channels(true, true)), None, "rows shorter than the pixels");
        // The last row needn't be padded.
        assert!(to_rgba(&bytes[..20], (2, 2), 12, [0, 1, 2]).is_some());
    }

    #[test]
    fn knows_where_the_colours_are_in_each_byte_order() {
        assert_eq!(channels(true, true), [2, 1, 0], "BGRA");
        assert_eq!(channels(false, false), [0, 1, 2], "RGBA");
        assert_eq!(channels(true, false), [1, 2, 3], "ARGB");
        assert_eq!(channels(false, true), [3, 2, 1], "ABGR");
    }

    #[test]
    fn says_how_to_allow_screen_recording() {
        let said = refused();
        assert!(said.starts_with("macOS didn't let RSnip see the screen. Allow RSnip, or the app it was started from,"), "{said}");
        assert!(said.ends_with(&format!("under System Settings > Privacy & Security > {}.", pane())), "{said}");
        assert!(SETTINGS_PANE.ends_with("Privacy_ScreenCapture"));
    }

    #[test]
    fn names_the_pane_as_each_macos_has_it() {
        assert_eq!(pane_on(14), "Screen Recording");
        assert_eq!(pane_on(15), "Screen & System Audio Recording");
        assert_eq!(pane_on(26), "Screen & System Audio Recording", "and after");
        assert!(["Screen Recording", "Screen & System Audio Recording"].contains(&pane()), "this Mac's");
    }

    /// Needs a screen, and leave to record it.
    #[test]
    #[ignore = "takes a real screenshot"]
    fn takes_the_display_under_the_pointer() {
        let display = display_under_pointer().expect("a display");
        let started = std::time::Instant::now();
        let source = Source::new(&display).unwrap();
        let looked_up = started.elapsed();
        let shot = source.capture().unwrap();
        let first = started.elapsed() - looked_up;
        assert_eq!(shot.dimensions(), display.pixels, "pixel for pixel");
        let corner = *shot.get_pixel(0, 0);
        assert!(shot.pixels().any(|p| *p != corner), "not all one colour");
        assert!(shot.pixels().all(|p| p[3] == 255), "opaque");
        let again = std::time::Instant::now();
        let strip = source.capture_rect(Area { x: 10, y: 20, width: 300, height: 101 }).unwrap();
        assert_eq!(strip.dimensions(), (300, 101));
        let strip_took = again.elapsed();
        let again = std::time::Instant::now();
        let strip = capture_rect(&display, Area { x: 10, y: 20, width: 300, height: 101 }).unwrap();
        assert_eq!(strip.dimensions(), (300, 101));
        eprintln!("{display:?}: looking it up took {looked_up:?}, all of it {first:?}, a strip {strip_took:?}, a strip looked up afresh {:?}", again.elapsed());
        let all = capture_all().unwrap();
        assert!(all.width() >= display.pixels.0 && all.height() >= display.pixels.1);
    }
}
