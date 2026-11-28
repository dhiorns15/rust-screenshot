//! Scrolling capture on macOS (`rsnip --scroll`), as on Linux (gallery/scroll.rs) and Windows
//! (src/scroll.rs): the pointer is put over the part that was picked, `CGEvent` mouse-wheel events
//! scroll whatever is under it, frames of the part come from `screen`, and `stitch` joins them into
//! one tall image. Esc stops it early. Posting the wheel's events into another app needs the
//! Accessibility permission (see `allowed`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use image::math::Rect as Area;
use image::RgbaImage;
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGScrollEventUnit};

use super::screen::{Display, Source};
use crate::stitch::{Frame, Step, Stitcher};

const MAX_FRAMES: usize = 60;
const MAX_HEIGHT: usize = 30_000;
const MAX_NOTCHES: u32 = 8;

/// How far a notch of the wheel scrolls, in points: about what a notch of a mouse's wheel does.
const NOTCH: f64 = 40.0;

/// How long the picker's window has to go, and the screen to repaint what was under it, before the
/// first frame.
const FIRST_SETTLE: Duration = Duration::from_millis(500);
/// How long the page is left to scroll after each step before it's read.
const SETTLE: Duration = Duration::from_millis(60);
/// How long between reads while the page is still moving (smooth scrolling animates).
const POLL: Duration = Duration::from_millis(30);
/// How many reads, at most, wait for a page that keeps moving (a blinking caret, a video).
const MAX_READS: usize = 8;

/// What users are told to do when the Accessibility permission is missing.
pub const ALLOW: &str = "Allow RSnip, or the app it was started from, under System Settings > Privacy & Security > Accessibility.";

/// The address of that pane of System Settings.
const SETTINGS_PANE: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

/// Esc's virtual key code (`kVK_Escape`).
const ESCAPE: u16 = 0x35;

/// Whether RSnip may post the mouse wheel's events into other apps' windows.
pub fn allowed() -> bool {
    // SAFETY: no arguments.
    unsafe { objc2_application_services::AXIsProcessTrusted() }
}

/// Asks for the Accessibility permission: macOS shows its prompt, which opens System Settings, and
/// doesn't again for the same app. True if it's allowed already.
pub fn request() -> bool {
    use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};
    // SAFETY: an extern static macOS sets; a dictionary of the one key with a boolean, as the call takes.
    unsafe {
        let options = CFDictionary::<CFString, CFBoolean>::from_slices(&[objc2_application_services::kAXTrustedCheckOptionPrompt], &[CFBoolean::new(true)]);
        objc2_application_services::AXIsProcessTrustedWithOptions(Some(options.as_opaque()))
    }
}

/// What users are told when RSnip may not turn the wheel.
pub fn refused() -> String {
    format!("A scrolling capture turns the mouse wheel in another app's window, which macOS lets only apps allowed to control the computer do. {ALLOW}")
}

/// Opens the Accessibility pane of System Settings.
pub fn open_settings() {
    let _ = std::process::Command::new("open").arg(SETTINGS_PANE).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
}

/// Scrolls `area` (in `display`'s pixels) of `display` to the end, capturing as it goes. The
/// pointer goes back where it was, however it ends.
pub fn capture(display: &Display, area: Area) -> Result<RgbaImage, String> {
    if !allowed() {
        return Err(refused());
    }
    let mut screen = Screen::open(display)?;
    let out = capture_on(&mut screen, display, area)?;
    drop(screen);
    RgbaImage::from_raw(out.width as u32, out.height as u32, out.data).ok_or_else(|| "Couldn't stitch the frames together".into())
}

/// What a scrolling capture works with: the real screen, or a stand-in in tests.
trait Desk {
    /// Where the pointer is, in global points.
    fn pointer(&self) -> (f64, f64);
    /// Puts the pointer at `to`, in global points.
    fn move_pointer(&mut self, to: (f64, f64)) -> Result<(), String>;
    /// Turns the wheel to scroll what's under the pointer this many points towards the page's end.
    fn wheel(&mut self, points: i32) -> Result<(), String>;
    /// What `area` (in the display's pixels) shows now.
    fn read(&mut self, area: Area) -> Result<Frame, String>;
    /// Esc was pressed since the capture began.
    fn escape(&self) -> bool;
    /// Lets the screen get on with things for `time`.
    fn wait(&mut self, time: Duration);
}

/// Scrolls `area` of `display` on `desk` to the end, stitching what it shows.
fn capture_on(desk: &mut impl Desk, display: &Display, area: Area) -> Result<Frame, String> {
    let area = on_display(area, display.pixels).ok_or("The part picked to scroll isn't on the display")?;
    let back = desk.pointer();
    let mut page = Scrolling { desk, area, scale: display.scale, back };
    page.desk.move_pointer(centre(display, area))?;
    page.desk.wait(FIRST_SETTLE);
    let notch = ((NOTCH * display.scale).round() as usize).max(1);
    scroll_through(&mut page, notch)
}

/// `area` cut to a display `size` pixels big; `None` if none of it is on it.
fn on_display(area: Area, size: (u32, u32)) -> Option<Area> {
    let (x, y) = (area.x.min(size.0), area.y.min(size.1));
    let width = area.width.min(size.0 - x);
    let height = area.height.min(size.1 - y);
    (width > 0 && height > 0).then_some(Area { x, y, width, height })
}

/// The middle of `area` (in `display`'s pixels), in global points, where the pointer goes.
fn centre(display: &Display, area: Area) -> (f64, f64) {
    let middle = |start: u32, length: u32| (f64::from(start) + f64::from(length) / 2.0) / display.scale;
    (display.frame.x + middle(area.x, area.width), display.frame.y + middle(area.y, area.height))
}

/// What is scrolled and read, as `scroll_through` sees it.
trait Page {
    /// Scrolls this many pixels of the frame further down.
    fn scroll(&mut self, pixels: usize) -> Result<(), String>;
    /// What the area shows, once it has stopped moving.
    fn grab(&mut self) -> Result<Frame, String>;
    /// Esc was pressed.
    fn stopped(&mut self) -> bool;
}

/// Scrolls `page` down until it stops moving (or `MAX_FRAMES`, `MAX_HEIGHT` or Esc), stitching what
/// it shows, a notch being `notch` pixels, as on Linux and Windows. A step is never more than half
/// the frame, so each frame has plenty in common with the one before.
fn scroll_through(page: &mut impl Page, notch: usize) -> Result<Frame, String> {
    let first = page.grab()?;
    let height = first.height;
    let mut stitcher = Stitcher::new(&first);
    let mut notches = 1;
    for _ in 0..MAX_FRAMES {
        if page.stopped() {
            break;
        }
        page.scroll((notches as usize * notch).min(height / 2).max(1))?;
        let Ok(frame) = page.grab() else { break };
        match stitcher.push(&frame) {
            // Scroll further per step while each step reveals little, keeping plenty of overlap.
            Step::Added(d) => {
                if d * 4 < height && notches < MAX_NOTCHES {
                    notches += 1;
                }
            }
            Step::End | Step::Lost => break,
        }
        if stitcher.height() > MAX_HEIGHT {
            break;
        }
    }
    Ok(stitcher.finish())
}

/// A capture under way on `desk`: when dropped, however it ended, the pointer goes back.
struct Scrolling<'a, D: Desk> {
    desk: &'a mut D,
    area: Area,
    /// Pixels to a point on the display.
    scale: f64,
    /// Where the pointer was.
    back: (f64, f64),
}

impl<D: Desk> Page for Scrolling<'_, D> {
    fn scroll(&mut self, pixels: usize) -> Result<(), String> {
        let points = (pixels as f64 / self.scale).round().max(1.0) as i32;
        self.desk.wheel(points)?;
        self.desk.wait(SETTLE);
        Ok(())
    }

    /// Read until two reads in a row are the same, as smooth scrolling takes a moment to end.
    fn grab(&mut self) -> Result<Frame, String> {
        let mut last = self.desk.read(self.area)?;
        for _ in 1..MAX_READS {
            self.desk.wait(POLL);
            let next = self.desk.read(self.area)?;
            if next.data == last.data {
                break;
            }
            last = next;
        }
        Ok(last)
    }

    fn stopped(&mut self) -> bool {
        self.desk.escape()
    }
}

impl<D: Desk> Drop for Scrolling<'_, D> {
    fn drop(&mut self) {
        let _ = self.desk.move_pointer(self.back);
    }
}

/// The Mac's screen: the wheel's events posted where the pointer is, frames from ScreenCaptureKit,
/// and Esc watched for on a thread until dropped.
struct Screen {
    source: Source,
    /// Esc went down since the capture began.
    escape: Arc<AtomicBool>,
    /// Tells the thread watching Esc to stop.
    done: Arc<AtomicBool>,
}

/// How often the thread watching Esc looks at it: often enough to catch a quick press.
const ESCAPE_POLL: Duration = Duration::from_millis(8);

impl Screen {
    fn open(display: &Display) -> Result<Screen, String> {
        let source = Source::new(display)?;
        let (escape, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (pressed, finished) = (escape.clone(), done.clone());
        std::thread::Builder::new()
            .name("scroll-escape".into())
            .spawn(move || {
                // Only a press that starts now counts, not a key held from before.
                let mut was = true;
                while !finished.load(Ordering::Relaxed) {
                    let down = CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, ESCAPE);
                    if down && !was {
                        pressed.store(true, Ordering::Relaxed);
                    }
                    was = down;
                    std::thread::sleep(ESCAPE_POLL);
                }
            })
            .map_err(|e| format!("Couldn't watch for Esc: {e}"))?;
        Ok(Screen { source, escape, done })
    }
}

impl Desk for Screen {
    fn pointer(&self) -> (f64, f64) {
        let at = CGEvent::location(CGEvent::new(None).as_deref());
        (at.x, at.y)
    }

    fn move_pointer(&mut self, to: (f64, f64)) -> Result<(), String> {
        match objc2_core_graphics::CGWarpMouseCursorPosition(CGPoint::new(to.0, to.1)) {
            objc2_core_graphics::CGError::Success => Ok(()),
            e => Err(format!("macOS couldn't move the pointer (error {})", e.0)),
        }
    }

    fn wheel(&mut self, points: i32) -> Result<(), String> {
        // Negative is down the page, with natural scrolling or without: macOS turns round only the
        // wheel's own events, not posted ones.
        let event = CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Pixel, 1, -points, 0, 0).ok_or("macOS couldn't make the mouse wheel's event")?;
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        Ok(())
    }

    fn read(&mut self, area: Area) -> Result<Frame, String> {
        let image = self.source.capture_rect(area)?;
        Ok(Frame { width: image.width() as usize, height: image.height() as usize, data: image.into_raw() })
    }

    fn escape(&self) -> bool {
        self.escape.load(Ordering::Relaxed)
    }

    fn wait(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::super::screen::Frame as Bounds;
    use super::*;

    /// A Retina display like this Mac's, or a plain one, placed at `x` points.
    fn display(scale: f64, x: f64) -> Display {
        let (width, height) = (1637.0, 1024.0);
        Display { id: 1, frame: Bounds { x, y: 0.0, width, height }, scale, pixels: ((width * scale) as u32, (height * scale) as u32) }
    }

    /// A tall page shown in the part picked, which the wheel scrolls until the page's end, as a
    /// browser would: optionally with a sticky header, and smooth scrolling that takes a few reads
    /// to arrive.
    struct FakeDesk {
        scale: f64,
        /// Every row of the page, each one different.
        rows: Vec<Vec<u8>>,
        /// Rows at the top of the window that don't scroll.
        header: usize,
        /// Where the page is scrolled to, and where it's heading.
        offset: usize,
        target: usize,
        /// Smooth scrolling: each read finds the page half way from where it was to where it's
        /// heading, instead of there.
        smooth: bool,
        pointer: (f64, f64),
        /// Every place the pointer was put.
        moves: Vec<(f64, f64)>,
        /// Every turn of the wheel, in points.
        wheels: Vec<i32>,
        reads: usize,
        /// How high the area read is, for the fake to know where the page ends.
        view: usize,
        /// Esc is pressed after this many turns.
        esc_after: Option<usize>,
        /// The wheel fails, or the frame can't be read, after this many turns.
        stuck_after: Option<usize>,
        unreadable_after: Option<usize>,
    }

    /// Where the pointer is before each capture.
    const POINTER: (f64, f64) = (321.5, 123.25);

    impl FakeDesk {
        fn new(height: usize, scale: f64) -> FakeDesk {
            let rows = (0..height).map(|y| (0..6).flat_map(|x| [y as u8, (y >> 8) as u8, (y >> 16) as u8 ^ x as u8, 255]).collect()).collect();
            FakeDesk { scale, rows, header: 0, offset: 0, target: 0, smooth: false, pointer: POINTER, moves: Vec::new(), wheels: Vec::new(), reads: 0, view: 0, esc_after: None, stuck_after: None, unreadable_after: None }
        }

        /// The page from the top, `height` rows of it, with the header once.
        fn top(&self, height: usize) -> Vec<u8> {
            (0..height).map(|y| self.row(y)).collect::<Vec<_>>().concat()
        }

        /// Row `y` of the window when the page is at the top.
        fn row(&self, y: usize) -> Vec<u8> {
            if y < self.header {
                (0..6).flat_map(|x| [200, y as u8, x as u8, 255]).collect()
            } else {
                self.rows[y].clone()
            }
        }
    }

    impl Desk for FakeDesk {
        fn pointer(&self) -> (f64, f64) {
            self.pointer
        }

        fn move_pointer(&mut self, to: (f64, f64)) -> Result<(), String> {
            self.pointer = to;
            self.moves.push(to);
            Ok(())
        }

        fn wheel(&mut self, points: i32) -> Result<(), String> {
            if self.stuck_after == Some(self.wheels.len()) {
                return Err("the wheel is stuck".into());
            }
            self.wheels.push(points);
            self.target = (self.target + (f64::from(points) * self.scale) as usize).min(self.rows.len() - self.view);
            if !self.smooth {
                self.offset = self.target;
            }
            Ok(())
        }

        fn read(&mut self, area: Area) -> Result<Frame, String> {
            assert_eq!(area.width, 6, "the fake page is as wide as the area");
            self.view = area.height as usize;
            self.reads += 1;
            if self.unreadable_after == Some(self.wheels.len()) {
                return Err("gone".into());
            }
            self.offset += (self.target - self.offset).div_ceil(2);
            let rows = (0..self.view).map(|y| if y < self.header { self.row(y) } else { self.rows[self.offset + y].clone() });
            Ok(Frame { width: 6, height: self.view, data: rows.collect::<Vec<_>>().concat() })
        }

        fn escape(&self) -> bool {
            self.esc_after.is_some_and(|n| self.wheels.len() >= n)
        }

        fn wait(&mut self, _time: Duration) {}
    }

    /// An area 6 pixels wide and `height` high, at 100, 40.
    fn area(height: u32) -> Area {
        Area { x: 100, y: 40, width: 6, height }
    }

    #[test]
    fn scrolls_to_the_end_and_stitches_the_whole_page() {
        let mut desk = FakeDesk::new(1000, 1.0);
        let out = capture_on(&mut desk, &display(1.0, 0.0), area(200)).unwrap();
        assert_eq!((out.width, out.height), (6, 1000));
        assert!(out.data == desk.top(1000), "the page, each row once");
        // A notch shows a fifth of the area, so it turns two at a time from then on (three after the
        // short step at the bottom, but never more than half the area); the last turn shows nothing
        // new, which is the end.
        assert_eq!(desk.wheels, [40, 80, 80, 80, 80, 80, 80, 80, 80, 80, 80, 100]);
        assert_eq!(desk.offset, 800);
    }

    #[test]
    fn turns_the_wheel_in_points_on_a_retina_display() {
        let mut desk = FakeDesk::new(3000, 2.0);
        let out = capture_on(&mut desk, &display(2.0, 0.0), area(800)).unwrap();
        assert!(out.data == desk.top(3000));
        // A notch is 40 points, 80 pixels.
        assert_eq!(desk.wheels[..4], [40, 80, 120, 120]);

        // A turn is never more than half the area: here 30 pixels, 15 points.
        let mut desk = FakeDesk::new(600, 2.0);
        let out = capture_on(&mut desk, &display(2.0, 0.0), area(60)).unwrap();
        assert!(out.data == desk.top(600));
        assert!(desk.wheels.iter().all(|&w| w == 15), "{:?}", desk.wheels);
    }

    #[test]
    fn waits_for_smooth_scrolling_to_stop() {
        let mut desk = FakeDesk::new(1500, 2.0);
        desk.smooth = true;
        let out = capture_on(&mut desk, &display(2.0, 0.0), area(300)).unwrap();
        assert!(out.data == desk.top(1500), "no frame was taken while it moved");
        assert!(desk.reads > 3 * desk.wheels.len(), "{} reads for {} turns", desk.reads, desk.wheels.len());
    }

    #[test]
    fn stops_after_so_many_frames_or_so_tall() {
        // Three notches show more than a quarter of the area, so it stays at three.
        let mut desk = FakeDesk::new(20_000, 1.0);
        let out = capture_on(&mut desk, &display(1.0, 0.0), area(400)).unwrap();
        assert_eq!(desk.wheels.len(), MAX_FRAMES);
        assert_eq!(out.height, 400 + 40 + 80 + (MAX_FRAMES - 2) * 120);
        assert!(out.data == desk.top(out.height));

        let mut desk = FakeDesk::new(40_000, 2.0);
        let out = capture_on(&mut desk, &display(2.0, 0.0), area(2400)).unwrap();
        assert!(desk.wheels.len() < MAX_FRAMES, "{} turns", desk.wheels.len());
        assert!(out.height > MAX_HEIGHT && out.height < MAX_HEIGHT + 2400, "{} pixels high", out.height);
        assert!(out.data == desk.top(out.height));
    }

    #[test]
    fn keeps_a_sticky_header_once() {
        let mut desk = FakeDesk::new(1200, 1.0);
        desk.header = 30;
        let out = capture_on(&mut desk, &display(1.0, 0.0), area(240)).unwrap();
        assert_eq!(out.height, 1200);
        assert!(out.data == desk.top(1200), "the header, then the page under it");
    }

    #[test]
    fn esc_stops_it_with_what_it_has_and_the_pointer_goes_back() {
        let mut desk = FakeDesk::new(1000, 1.0);
        desk.esc_after = Some(3);
        let out = capture_on(&mut desk, &display(1.0, 0.0), area(200)).unwrap();
        assert_eq!(desk.wheels, [40, 80, 80]);
        assert_eq!(out.height, 200 + 200);
        assert!(out.data == desk.top(out.height));
        assert_eq!(desk.moves.last(), Some(&POINTER));
    }

    #[test]
    fn puts_the_pointer_over_the_area_and_back() {
        let mut desk = FakeDesk::new(1000, 2.0);
        capture_on(&mut desk, &display(2.0, 300.0), area(200)).unwrap();
        // The middle of 100..106 by 40..240 pixels at 2×, on a display 300 points to the right.
        assert_eq!(desk.moves, [(300.0 + 51.5, 70.0), POINTER], "there, then exactly where it was");
    }

    #[test]
    fn the_pointer_goes_back_when_it_fails() {
        // The wheel stops working after two turns.
        let mut desk = FakeDesk::new(1000, 1.0);
        desk.stuck_after = Some(2);
        assert_eq!(capture_on(&mut desk, &display(1.0, 0.0), area(200)).err().as_deref(), Some("the wheel is stuck"));
        assert_eq!(desk.moves.last(), Some(&POINTER));

        // Nothing to start from.
        let mut desk = FakeDesk::new(1000, 1.0);
        desk.unreadable_after = Some(0);
        assert_eq!(capture_on(&mut desk, &display(1.0, 0.0), area(200)).err().as_deref(), Some("gone"));
        assert_eq!(desk.moves.len(), 2);
        assert_eq!(desk.moves.last(), Some(&POINTER));

        // A frame that can't be read later ends it with what came before.
        let mut desk = FakeDesk::new(1000, 1.0);
        desk.unreadable_after = Some(2);
        assert_eq!(capture_on(&mut desk, &display(1.0, 0.0), area(200)).unwrap().height, 200 + 40);
        assert_eq!(desk.moves.last(), Some(&POINTER));
    }

    #[test]
    fn keeps_to_the_display() {
        let retina = display(2.0, 0.0);
        assert_eq!(retina.pixels, (3274, 2048));
        let size = retina.pixels;
        assert_eq!(on_display(Area { x: 3000, y: 1900, width: 500, height: 500 }, size), Some(Area { x: 3000, y: 1900, width: 274, height: 148 }), "cut at the edge");
        assert_eq!(on_display(Area { x: 0, y: 0, width: 3274, height: 2048 }, size), Some(Area { x: 0, y: 0, width: 3274, height: 2048 }), "all of it");
        assert_eq!(on_display(Area { x: 3274, y: 0, width: 10, height: 10 }, size), None, "past it");
        assert_eq!(centre(&retina, Area { x: 0, y: 0, width: 3274, height: 2048 }), (818.5, 512.0));
        assert_eq!(centre(&display(1.0, -1637.0), Area { x: 10, y: 20, width: 100, height: 60 }), (-1637.0 + 60.0, 50.0), "on a display to the left, at 1×");

        let mut desk = FakeDesk::new(1000, 2.0);
        let off = Area { x: 4000, y: 0, width: 6, height: 200 };
        assert!(capture_on(&mut desk, &retina, off).err().unwrap().contains("isn't on the display"));
        assert!(desk.moves.is_empty(), "the pointer wasn't moved");
    }

    /// A window of the tests' own, with a long page of numbered lines ("Line 0001"), "TOPMARK",
    /// "MIDDLEMARK" and "BOTTOMMARK" on the first, middle and last; closed when dropped. It's a
    /// little AppKit program, built with `swiftc` the first time.
    struct TestWindow {
        child: std::process::Child,
        /// Its text's part of the screen, in global points.
        content: (f64, f64, f64, f64),
    }

    const PAGE_SWIFT: &str = r#"
import Cocoa
let lines = Int(CommandLine.arguments.dropFirst().first ?? "400") ?? 400
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let window = NSWindow(contentRect: NSRect(x: 200, y: 150, width: 640, height: 700), styleMask: [.titled], backing: .buffered, defer: false)
window.title = "RSnip scroll test"
let scroll = NSTextView.scrollableTextView()
let text = scroll.documentView as! NSTextView
text.isEditable = false
text.isSelectable = false
text.font = NSFont.monospacedSystemFont(ofSize: 20, weight: .regular)
text.string = (1...lines).map { i in String(format: "Line %04d%@", i, i == 1 ? " TOPMARK" : i == lines / 2 ? " MIDDLEMARK" : i == lines ? " BOTTOMMARK" : "") }.joined(separator: "\n")
window.contentView = scroll
window.makeKeyAndOrderFront(nil)
app.activate(ignoringOtherApps: true)
DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) {
  let r = window.convertToScreen(scroll.contentView.frame)
  print("content \(r.origin.x) \(NSScreen.screens[0].frame.height - r.origin.y - r.size.height) \(r.size.width) \(r.size.height)")
  fflush(stdout)
}
app.run()
"#;

    impl TestWindow {
        fn open(lines: usize) -> TestWindow {
            use std::io::BufRead as _;
            let dir = std::env::temp_dir().join("rsnip-scroll-test");
            std::fs::create_dir_all(&dir).unwrap();
            let (source, program) = (dir.join("page.swift"), dir.join("page"));
            if std::fs::read_to_string(&source).ok().as_deref() != Some(PAGE_SWIFT) || !program.exists() {
                std::fs::write(&source, PAGE_SWIFT).unwrap();
                let built = std::process::Command::new("swiftc").arg("-O").arg(&source).arg("-o").arg(&program).status().expect("swiftc, from the Xcode command line tools");
                assert!(built.success(), "couldn't build the test window");
            }
            let mut child = std::process::Command::new(&program).arg(lines.to_string()).stdout(std::process::Stdio::piped()).spawn().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
            let n: Vec<f64> = line.split_whitespace().skip(1).map(|n| n.parse().unwrap()).collect();
            // Let it come to the front and draw.
            std::thread::sleep(Duration::from_millis(500));
            TestWindow { child, content: (n[0], n[1], n[2], n[3]) }
        }

        /// Its text's part of `display`, in its pixels, a little inside the edges.
        fn area(&self, display: &Display) -> Area {
            let (x, y, w, h) = self.content;
            let px = |points: f64| (points * display.scale).round() as u32;
            Area { x: px(x - display.frame.x + 4.0), y: px(y - display.frame.y + 4.0), width: px(w - 24.0), height: px(h - 8.0) }
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Whether two places of the pointer are the same to the point: moving it puts it on a whole
    /// point, and a trackpad leaves it between them.
    fn near(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1.0 && (a.1 - b.1).abs() < 1.0
    }

    /// The display the test window is on (the main one).
    fn main_display() -> Display {
        *super::super::screen::displays().first().expect("a display")
    }

    /// Needs leave to record the screen, and moves the pointer, inside a window of its own.
    #[test]
    #[ignore = "moves the pointer over a window of its own"]
    fn the_pointer_isnt_in_the_frames() {
        let window = TestWindow::open(100);
        let display = main_display();
        let source = Source::new(&display).unwrap();
        let mut screen = Screen { source, escape: Arc::new(AtomicBool::new(false)), done: Arc::new(AtomicBool::new(true)) };
        let area = window.area(&display);
        let back = screen.pointer();
        let (x, y, w, h) = window.content;
        screen.move_pointer((x + w / 2.0, y + h / 2.0)).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let over = screen.read(area).unwrap();
        screen.move_pointer((x + w - 6.0, y + h / 2.0)).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let started = std::time::Instant::now();
        let aside = screen.read(area).unwrap();
        eprintln!("reading {}×{} pixels took {:?}", area.width, area.height, started.elapsed());
        screen.move_pointer(back).unwrap();
        let now = screen.pointer();
        eprintln!("the pointer was at {back:?}, is back at {now:?}");
        assert!(near(now, back), "back where it was, to the point");
        assert!(over.data == aside.data, "the same with the pointer in the middle of it or not");
    }

    /// Needs the Accessibility permission for the terminal it's run from, and leave to record the
    /// screen; scrolls a window of its own. Leaves the stitched image in the temporary folder
    /// (`RSNIP_SCROLL_SAMPLE` names another place).
    #[test]
    #[ignore = "scrolls a real window"]
    fn captures_a_long_page_whole() {
        assert!(allowed(), "{}", refused());
        let lines = 300;
        let window = TestWindow::open(lines);
        let display = main_display();
        let area = window.area(&display);
        let back = CGEvent::location(CGEvent::new(None).as_deref());
        let started = std::time::Instant::now();
        let image = capture(&display, area).unwrap();
        let took = started.elapsed();
        let now = CGEvent::location(CGEvent::new(None).as_deref());
        drop(window);
        assert!(near((now.x, now.y), (back.x, back.y)), "the pointer is back where it was: {back:?}, now {now:?}");
        let sample = std::env::var_os("RSNIP_SCROLL_SAMPLE").map_or_else(|| std::env::temp_dir().join("rsnip-scroll-sample.png"), std::path::PathBuf::from);
        image.save(&sample).unwrap();
        eprintln!("{}×{} from a {}×{} area in {took:?}, saved to {}", image.width(), image.height(), area.width, area.height, sample.display());
        assert_eq!(image.width(), area.width);
        assert!(image.height() > 4 * area.height, "{} pixels high", image.height());

        let words = super::super::ocr::read_words(&image).unwrap();
        let text = crate::gallery::words::text(&words);
        let at = |mark: &str| {
            assert_eq!(text.matches(mark).count(), 1, "{mark} once in:\n{text}");
            text.find(mark).unwrap()
        };
        assert!(at("TOPMARK") < at("MIDDLEMARK") && at("MIDDLEMARK") < at("BOTTOMMARK"), "in order");
        // Every line, once and in order: nothing lost or doubled where frames were joined.
        let numbers: Vec<usize> = words.iter().filter_map(|w| w.text.parse().ok()).collect();
        assert_eq!(numbers, (1..=lines).collect::<Vec<_>>(), "{text}");
    }

    #[test]
    fn says_how_to_allow_it() {
        let said = refused();
        assert!(said.starts_with("A scrolling capture turns the mouse wheel in another app's window,"), "{said}");
        assert!(said.ends_with("Allow RSnip, or the app it was started from, under System Settings > Privacy & Security > Accessibility."), "{said}");
        assert!(SETTINGS_PANE.ends_with("?Privacy_Accessibility"));
    }
}
