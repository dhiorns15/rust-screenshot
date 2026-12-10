//! Recording the screen on macOS: ScreenCaptureKit's `SCStream` of a display, an area of one, or
//! whatever was picked in macOS's own picker, with the pointer, into an MP4 (H.264 or H.265, through
//! `mac::encode`) or a GIF (through the shared `write_gif`). The Mac's sound comes from the same
//! stream, a microphone from `mac::audio`, mixed into the MP4's one AAC track.
//!
//! ScreenCaptureKit sends a frame only when the screen changes. The file has a constant frame rate
//! all the same, as on the other systems: a steady clock ticks at the frame rate and gives the
//! encoder, for each tick, the newest frame shown by then, or the last one again when there's
//! none. The ticks, the frames' times and the sound's are all on the host clock, which
//! ScreenCaptureKit stamps everything with, counted from the moment the recording starts.
//!
//! An MP4 can be paused (see `PauseSwitch`): the clock stops at a tick and carries on from it once
//! the recording does, counting from as much later as it was paused, and the sound from the pause
//! is left out, so the file plays straight through.
//!
//! Frames reach the recorder on a dispatch queue of its own: the latest few wait in a queue for
//! their tick (ScreenCaptureKit has a small pool of them, so no more are held), and sound waits in
//! a channel for the mixer. The stream itself, and what it says when it stops, are waited for on
//! channels with time limits.

use std::collections::VecDeque;
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCShareableContentStyle, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamErrorCode, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType,
};

use super::super::camera::Bubble;
use super::super::platform::SoundDevice;
use super::{write_gif, Area, Format, Recorded, GIF_FPS};
use crate::mac::audio::{self, Microphone, Mixer, Piece};
use crate::mac::encode::{self, Mp4, Pace};
use crate::mac::screen::{self, Display};

/// How long ScreenCaptureKit is waited for: to start, to stop, and for the first frame.
const WAIT: Duration = Duration::from_secs(10);
/// How many frames wait for their tick at most. ScreenCaptureKit sends no more than one a tick,
/// and a tick waits a frame or two for its frame (see `Steady::lag`), so this is plenty; the
/// oldest go first.
const KEEP: usize = 4;
/// ScreenCaptureKit's pool of frames: those waiting, the last one (which the encoder may be
/// asked to repeat), and those the encoder hasn't finished with. It's 3 unless asked; 8 at most.
const QUEUE_DEPTH: isize = 7;
/// A recording this far behind its ticks (the Mac was too busy to keep up) skips to the present,
/// rather than putting in every frame it missed (in nanoseconds: half a second).
const MAX_BEHIND: i64 = 500_000_000;
/// How long the sound's sources are waited for to send the last of it, once the picture's over.
const LAST_SOUND: Duration = Duration::from_secs(3);
/// What H.265 is called in Settings, and on the other systems.
const NO_HEVC: &str = "This Mac has no H.265 encoder";

/// What to record: a display (all of it, or an area given to `start`), or what was picked in
/// macOS's own picker (`SCContentSharingPicker`): a display, a window or an app.
pub struct Source {
    filter: Retained<SCContentFilter>,
    /// Pixels to a point in what's shared.
    scale: f64,
    /// Its size in pixels.
    size: (u32, u32),
    window: bool,
}

// For `rsnip --record` and `--record-screen` (see `background::record_mac`).
impl Source {
    /// All of `display`, with all of its windows (an area of it is given to `start`).
    pub fn display(display: &Display) -> Result<Source, String> {
        if !screen::allowed() {
            return Err(screen::refused());
        }
        let sc = screen::sc_display(display)?;
        // SAFETY: a display ScreenCaptureKit just listed, and an empty list of windows to leave out.
        let filter = unsafe { SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &sc, &NSArray::new()) };
        Ok(Source { filter, scale: display.scale, size: display.pixels, window: false })
    }

    /// What `SCContentSharingPicker` gave for a display, a window or an app, at its own size.
    pub fn picked(filter: Retained<SCContentFilter>) -> Source {
        // SAFETY: getters macOS 14 has, on a filter the picker made.
        let (rect, scale, style) = unsafe { (filter.contentRect(), filter.pointPixelScale() as f64, filter.style()) };
        let scale = if scale > 0.0 { scale } else { 1.0 };
        let size = ((rect.size.width * scale).round().max(1.0) as u32, (rect.size.height * scale).round().max(1.0) as u32);
        Source { filter, scale, size, window: style == SCShareableContentStyle::Window }
    }

    /// Its size in pixels, as `start` takes it.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Whether it's a window, which is recorded by itself, without what's on top of it (so a
    /// camera bubble wouldn't be in it).
    pub fn is_window(&self) -> bool {
        self.window
    }

    /// The display it is, for a display picked in macOS's picker (to put the camera's bubble on):
    /// the one the filter names (macOS 15.2 and later say), or else the one where its content is.
    /// `None` for a window, or a display that can't be told.
    pub fn picked_display(&self) -> Option<Display> {
        if self.window {
            return None;
        }
        let displays = screen::displays();
        // SAFETY: `includedDisplays` is only called where the filter has it (macOS 15.2), and the
        // display's id is a getter; `contentRect` is macOS 14's.
        unsafe {
            if self.filter.respondsToSelector(objc2::sel!(includedDisplays)) {
                let named = self.filter.includedDisplays();
                if let Some(id) = named.firstObject().map(|d| d.displayID()) {
                    return displays.iter().find(|d| d.id == id).copied();
                }
            }
            let rect = self.filter.contentRect();
            showing(&displays, (rect.origin.x, rect.origin.y, rect.size.width, rect.size.height))
        }
    }
}

/// The display among `displays` whose content is `rect` (left, top, width and height, in points):
/// the one at that place on the desktop, or, as the rectangle may be the display's own (from its
/// top left), the only one that size.
fn showing(displays: &[Display], (x, y, width, height): (f64, f64, f64, f64)) -> Option<Display> {
    let near = |a: f64, b: f64| (a - b).abs() < 0.5;
    let sized = |d: &&Display| near(d.frame.width, width) && near(d.frame.height, height);
    if let Some(there) = displays.iter().filter(sized).find(|d| near(d.frame.x, x) && near(d.frame.y, y)) {
        return Some(*there);
    }
    let mut that_size = displays.iter().filter(sized);
    match (that_size.next(), that_size.next()) {
        (Some(only), None) if near(x, 0.0) && near(y, 0.0) => Some(*only),
        _ => None,
    }
}

/// The size of the video: the area (or all of the frame), even, as encoders need, and no smaller
/// than 16, as the other systems make it.
fn output_size(frame: (u32, u32), area: Option<Area>) -> (u32, u32) {
    let (w, h) = area.map_or(frame, |a| (a.width, a.height));
    ((w & !1).max(16), (h & !1).max(16))
}

/// The part of a `frame` recorded for `area`, in its pixels: on the frame, and a pixel narrower or
/// shorter if that makes it the video's `size`, so it's recorded pixel for pixel. None for all of it.
fn recorded_area(frame: (u32, u32), area: Option<Area>, size: (u32, u32)) -> Option<Area> {
    let a = area?;
    let (x, y) = (a.x.min(frame.0.saturating_sub(1)), a.y.min(frame.1.saturating_sub(1)));
    let (width, height) = (a.width.min(frame.0 - x).max(1), a.height.min(frame.1 - y).max(1));
    let area = Area { x, y, width: width.min(size.0), height: height.min(size.1) };
    (area != Area { x: 0, y: 0, width: frame.0, height: frame.1 }).then_some(area)
}

/// `area` (in pixels, at `scale` pixels to a point) in points, which is how ScreenCaptureKit takes
/// the part of what's shared to record.
fn points(area: Area, scale: f64) -> CGRect {
    let at = |pixels: u32| f64::from(pixels) / scale;
    CGRect::new(CGPoint::new(at(area.x), at(area.y)), CGSize::new(at(area.width), at(area.height)))
}

/// Whether to record H.265 when it's asked for, and why not if it isn't.
fn codec(hevc: bool) -> (bool, Option<String>) {
    match (hevc, encode::hevc_available()) {
        (true, false) => (false, Some(format!("{NO_HEVC}, so it was recorded as H.264."))),
        (hevc, _) => (hevc, None),
    }
}

/// The steady clock: a tick a frame, at the frame rate, counted from the start (in nanoseconds).
#[derive(Clone, Copy, Debug)]
struct Steady {
    fps: u32,
    /// How long after a tick's time its frame is chosen: ScreenCaptureKit sends a frame a little
    /// after it's shown, so waiting a frame or two (20 to 60 ms) puts each where it was shown.
    lag: i64,
}

impl Steady {
    fn new(fps: u32) -> Steady {
        let fps = fps.max(1);
        Steady { fps, lag: (2_000_000_000 / fps as i64).clamp(20_000_000, 60_000_000) }
    }

    /// When tick `i` is shown, worked out afresh each time, so a long recording doesn't drift.
    fn tick(&self, i: u64) -> i64 {
        (i as i128 * 1_000_000_000 / self.fps as i128) as i64
    }

    /// When tick `i` is handled: once its frame has had time to come.
    fn due(&self, i: u64) -> i64 {
        self.tick(i) + self.lag
    }

    /// The tick to handle at `now`, when `i` is next: `i`, unless it's so far behind that it skips
    /// to the last one due.
    fn next(&self, i: u64, now: i64) -> u64 {
        if now - self.due(i) <= MAX_BEHIND {
            return i;
        }
        // Ticks are rounded down, so the one worked out may be one short.
        let mut last = ((now - self.lag) as i128 * self.fps as i128 / 1_000_000_000) as u64;
        while self.due(last + 1) <= now {
            last += 1;
        }
        last.max(i)
    }

    /// The first tick shown at or after `at`.
    fn at_or_after(&self, at: i64) -> u64 {
        // A tick's time is rounded down, so this is the first whose exact time isn't before `at`.
        (at.max(0) as u128 * self.fps as u128).div_ceil(1_000_000_000) as u64
    }
}

/// The frames that have come and wait for their tick, each with when it was shown, oldest first.
struct Frames<T> {
    queue: VecDeque<(i64, T)>,
}

impl<T> Frames<T> {
    fn new() -> Frames<T> {
        Frames { queue: VecDeque::new() }
    }

    /// A frame shown at `at`. One shown before the last that came is out of order and left out.
    fn push(&mut self, at: i64, frame: T) {
        if self.queue.back().is_some_and(|(last, _)| at < *last) {
            return;
        }
        if self.queue.len() >= KEEP {
            self.queue.pop_front();
        }
        self.queue.push_back((at, frame));
    }

    /// The newest frame shown by `tick`, if one has come since the last tick took one; it and
    /// those before it are done with. None means the picture hasn't changed.
    fn take(&mut self, tick: i64) -> Option<T> {
        let shown = self.queue.iter().take_while(|(at, _)| *at <= tick).count();
        self.queue.drain(..shown).last().map(|(_, frame)| frame)
    }

    fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

/// Pauses a recording and carries on with it, and says whether it's paused: shared by the
/// recording and its writer (see `run`), and kept by the menu-bar icon while the recording lasts
/// (see `Recording::pause_switch`).
#[derive(Debug, Default)]
pub struct PauseSwitch {
    asked: Mutex<Asked>,
}

/// What a recording was last asked: to be paused or not, and when (on the host clock, in
/// nanoseconds).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Asked {
    paused: bool,
    at: i64,
}

impl PauseSwitch {
    /// Pauses it from now, or carries on with it from now. Pausing what's paused, or carrying on
    /// with what isn't, changes nothing.
    pub fn set_paused(&self, paused: bool) {
        self.set_paused_at(paused, audio::host_now);
    }

    /// `set_paused`, from the time `now` gives, which is read while nothing else can read the
    /// switch (see `read`).
    fn set_paused_at(&self, paused: bool, now: impl FnOnce() -> i64) {
        let mut asked = self.asked.lock().unwrap();
        if asked.paused != paused {
            *asked = Asked { paused, at: now() };
        }
    }

    pub fn paused(&self) -> bool {
        self.read().0.paused
    }

    /// What it was last asked, and the time it was read at (on the host clock): it was asked
    /// nothing else before then, so whether the recording was paused is settled up to then.
    fn read(&self) -> (Asked, i64) {
        let asked = self.asked.lock().unwrap();
        (*asked, audio::host_now())
    }
}

/// The stretches the recorder left out while the recording was paused, on the host clock, so the
/// picture and the sound both close up around them.
#[derive(Debug, Default)]
struct Pauses {
    /// Finished pauses, from when each began to when it ended, in order.
    done: Vec<(i64, i64)>,
    /// When the pause under way began.
    since: Option<i64>,
}

impl Pauses {
    /// Pauses at `at`, unless it's paused already.
    fn pause(&mut self, at: i64) {
        self.since = self.since.or(Some(at));
    }

    /// Carries on at `at`, if it's paused.
    fn resume(&mut self, at: i64) {
        if let Some(since) = self.since.take() {
            self.done.push((since, at.max(since)));
        }
    }

    /// How long the finished pauses lasted in all: how much later than the recording's start the
    /// steady clock counts from, so its ticks carry on from where they stopped.
    fn removed(&self) -> i64 {
        self.done.iter().map(|&(from, to)| to - from).sum()
    }

    /// The parts of `count` frames of sound beginning at `at` (on the host clock) from outside the
    /// pauses, each as the frame it begins at on the recording's timeline (which starts at `zero`,
    /// and has the pauses taken out) and which of the piece's frames it is. The pause under way
    /// lasts until further notice. Each is cut at the frame nearest a pause's start and end, so
    /// the sound from before a pause and after it follow on from each other.
    fn keep(&self, zero: i64, at: i64, count: usize) -> Vec<(i64, Range<usize>)> {
        let frame = |t: i64| audio::frames(t - zero);
        let (start, end) = (frame(at), frame(at) + count as i64);
        let pauses = self.done.iter().map(|&(from, to)| (frame(from), frame(to))).chain(self.since.map(|since| (frame(since), i64::MAX)));
        let part = |from: i64, to: i64, removed: i64| (from - removed, (from - start) as usize..(to - start) as usize);
        let mut keep = Vec::new();
        let (mut at, mut removed) = (start, 0i64);
        for (from, to) in pauses {
            if at >= end {
                break;
            }
            if from > at {
                keep.push(part(at, from.min(end), removed));
            }
            at = at.max(to);
            removed = removed.saturating_add(to - from);
        }
        if at < end {
            keep.push(part(at, end, removed));
        }
        keep
    }
}

/// A frame from ScreenCaptureKit (or the test picture), held until it's encoded.
struct Held(CFRetained<CVPixelBuffer>);

// SAFETY: a pixel buffer's reference count may be changed from any thread, and nothing writes to
// these once they've come: the encoder and the GIF only read them.
unsafe impl Send for Held {}

/// What the stream (and the microphone) give the recorder, and what it's told.
struct Feed {
    frames: Mutex<Frames<Held>>,
    /// Told when a frame comes, or the stream stops.
    came: Condvar,
    /// Where the Mac's sound goes; None once there's no more to come from the stream.
    sound: Mutex<Option<Sender<Piece>>>,
    /// When the recording ends, on the host clock, in nanoseconds: `i64::MAX` until it's stopped,
    /// or stops by itself.
    stop_at: AtomicI64,
    /// Why the stream stopped by itself, if it did: the error, or None when the user stopped
    /// sharing from the menu bar.
    stopped: Mutex<Option<Option<String>>>,
    /// Pieces of the Mac's sound that couldn't be read.
    unreadable: AtomicU64,
}

impl Feed {
    fn new(sound: Option<Sender<Piece>>) -> Arc<Feed> {
        Arc::new(Feed {
            frames: Mutex::new(Frames::new()),
            came: Condvar::new(),
            sound: Mutex::new(sound),
            stop_at: AtomicI64::new(i64::MAX),
            stopped: Mutex::new(None),
            unreadable: AtomicU64::new(0),
        })
    }

    fn frame(&self, at: i64, buffer: CFRetained<CVPixelBuffer>) {
        self.frames.lock().unwrap().push(at, Held(buffer));
        self.came.notify_all();
    }

    /// Ends the recording at `at`, unless it's ended already.
    fn stop(&self, at: i64) {
        self.stop_at.fetch_min(at, Ordering::Relaxed);
        self.came.notify_all();
    }

    /// Waits for the first frame, for `WAIT` at most.
    fn first_frame(&self) -> Result<(), String> {
        let frames = self.frames.lock().unwrap();
        let (frames, _) = self.came.wait_timeout_while(frames, WAIT, |f| f.is_empty() && self.stopped.lock().unwrap().is_none()).unwrap();
        if !frames.is_empty() {
            return Ok(());
        }
        drop(frames);
        match self.stopped.lock().unwrap().clone() {
            Some(why) => Err(format!("macOS stopped the recording as it started{}", why.map_or(String::new(), |w| format!(" ({w})")))),
            // The display may be asleep, with nothing on it to send.
            None => Err(format!("The screen sent no picture within {} s", WAIT.as_secs())),
        }
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this has no Drop.
    #[unsafe(super(NSObject))]
    #[name = "RSnipStreamOutput"]
    #[ivars = Arc<Feed>]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        /// Each frame and piece of sound, on the stream's queues.
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            let feed = self.ivars();
            // SAFETY: getters on a sample buffer that's valid for the call; what's kept of it (the
            // pixel buffer, the sound's samples) is retained or copied.
            unsafe {
                let at = audio::nanos(sample.presentation_time_stamp()).unwrap_or_else(audio::host_now);
                if kind == SCStreamOutputType::Screen {
                    // Only complete frames have a picture: idle ones say nothing changed.
                    if status(sample) != Some(SCFrameStatus::Complete) {
                        return;
                    }
                    if let Some(buffer) = sample.image_buffer() {
                        feed.frame(at, buffer);
                    }
                } else if kind == SCStreamOutputType::Audio {
                    match audio::samples(sample) {
                        Ok(samples) => {
                            if let Some(sound) = &*feed.sound.lock().unwrap() {
                                let _ = sound.send(Piece { lane: audio::MAC, at, samples });
                            }
                        }
                        Err(_) => {
                            feed.unreadable.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        /// The stream stopped by itself: the display went, the user stopped sharing from the menu
        /// bar, or macOS took the permission back.
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _stream: &SCStream, error: &NSError) {
            let feed = self.ivars();
            let why = (error.code() != SCStreamErrorCode::UserStopped.0).then(|| reason(error));
            *feed.stopped.lock().unwrap() = Some(why);
            // No more of the Mac's sound comes.
            feed.sound.lock().unwrap().take();
            feed.stop(audio::host_now());
        }
    }
);

impl StreamOutput {
    fn new(feed: Arc<Feed>) -> Retained<StreamOutput> {
        // SAFETY: NSObject's init, on an object with its ivars set.
        unsafe { msg_send![super(StreamOutput::alloc().set_ivars(feed)), init] }
    }
}

/// What ScreenCaptureKit says of a frame: complete (with a picture), idle (the same as before),
/// blank and so on, from its attachments.
///
/// # Safety
/// `sample` has to be one of ScreenCaptureKit's frames.
unsafe fn status(sample: &CMSampleBuffer) -> Option<SCFrameStatus> {
    let attachments = unsafe { sample.sample_attachments_array(false) }?;
    // SAFETY: a CFArray of CFDictionaries is the same object as an NSArray of NSDictionaries, and
    // it lives as long as `attachments`.
    let attachments = unsafe { &*(CFRetained::as_ptr(&attachments).as_ptr() as *const NSArray<NSDictionary<NSString, AnyObject>>) };
    let first = attachments.firstObject()?;
    // SAFETY: ScreenCaptureKit's constant key.
    let value = first.objectForKey(unsafe { SCStreamFrameInfoStatus })?;
    Some(SCFrameStatus(value.downcast::<NSNumber>().ok()?.integerValue()))
}

/// What macOS said went wrong, as people read it.
fn reason(e: &NSError) -> String {
    let text = e.localizedDescription().to_string();
    match e.localizedFailureReason() {
        Some(why) => format!("{text} {why}"),
        None => text,
    }
}

/// What a stream that wouldn't start or stop says: that RSnip may not record the screen, if that's
/// it, else ScreenCaptureKit's reason.
fn failure(what: &str, error: Option<&NSError>) -> String {
    if !screen::allowed() || error.is_some_and(|e| e.code() == SCStreamErrorCode::UserDeclined.0) {
        return screen::refused();
    }
    match error {
        Some(e) => format!("ScreenCaptureKit couldn't {what}: {}", reason(e)),
        None => format!("ScreenCaptureKit couldn't {what}"),
    }
}

/// Waits up to `WAIT` for a completion handler that `start` hands the sender to.
fn wait(what: &str, start: impl FnOnce(Sender<Result<(), String>>)) -> Result<(), String> {
    let (tx, rx) = channel();
    start(tx);
    rx.recv_timeout(WAIT).unwrap_or_else(|_| Err(format!("ScreenCaptureKit didn't {what} within {} s", WAIT.as_secs())))
}

/// How the stream is made: the video's `size` from `area` (in points) of what's shared, `fps`
/// frames a second at most, with the pointer; BGRA for a GIF, else 4:2:0, which the encoder takes as
/// it is; and the Mac's sound if `sound`.
fn configuration(size: (u32, u32), area: Option<CGRect>, fps: u32, gif: bool, sound: bool) -> Retained<SCStreamConfiguration> {
    // SAFETY: setters on a configuration made here, with values in range.
    unsafe {
        let config = SCStreamConfiguration::new();
        config.setWidth(size.0 as usize);
        config.setHeight(size.1 as usize);
        config.setMinimumFrameInterval(CMTime::new(1, fps.max(1) as i32));
        config.setPixelFormat(if gif { kCVPixelFormatType_32BGRA } else { kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange });
        // As the other systems record it.
        config.setShowsCursor(true);
        config.setQueueDepth(QUEUE_DEPTH);
        // A window that's grown is made to fit, not cut off.
        config.setScalesToFit(true);
        // sRGB, and HD's colours (BT.709) for 4:2:0, as the encoder says it is (see `mac::encode`).
        config.setColorSpaceName(objc2_core_graphics::kCGColorSpaceSRGB);
        if !gif {
            config.setColorMatrix(objc2_core_graphics::kCGDisplayStreamYCbCrMatrix_ITU_R_709_2);
        }
        if let Some(area) = area {
            config.setSourceRect(area);
        }
        if sound {
            // Everything the Mac plays, RSnip's own player too, as on the other systems.
            config.setCapturesAudio(true);
            config.setSampleRate(encode::AUDIO_RATE as isize);
            config.setChannelCount(encode::AUDIO_CHANNELS as isize);
        }
        config
    }
}

/// A ScreenCaptureKit stream feeding the recorder.
struct Stream {
    stream: Retained<SCStream>,
    /// Its output and delegate: the stream keeps the output, but only a weak reference to the
    /// delegate, so it's kept here. It holds the feed, not the stream, so there's no cycle.
    _output: Retained<StreamOutput>,
    _queues: Vec<DispatchRetained<DispatchQueue>>,
}

// SAFETY: an SCStream may be started and stopped from any thread; its callbacks come on its own
// queues.
unsafe impl Send for Stream {}

impl Stream {
    /// Starts streaming `source` as `config` says into `feed`, with its sound if `sound`. It's
    /// running once this returns.
    fn start(source: &Source, config: &SCStreamConfiguration, sound: bool, feed: Arc<Feed>) -> Result<Stream, String> {
        let output = StreamOutput::new(feed);
        let queue = |what: &str| DispatchQueue::new(&format!("io.github.dhiorns15.RSnip.recording.{what}"), DispatchQueueAttr::SERIAL);
        let queues = if sound { vec![queue("picture"), queue("sound")] } else { vec![queue("picture")] };
        // SAFETY: the filter and configuration are ScreenCaptureKit's own; each output is added on
        // a serial queue of its own, and the output object implements both protocols.
        let stream = unsafe {
            let delegate = ProtocolObject::from_ref(&*output);
            let stream = SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &source.filter, config, Some(delegate));
            let add = |kind, queue: &DispatchQueue| stream.addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*output), kind, Some(queue));
            add(SCStreamOutputType::Screen, &queues[0]).map_err(|e| failure("record the screen", Some(&e)))?;
            if sound {
                add(SCStreamOutputType::Audio, &queues[1]).map_err(|e| failure("record the Mac's sound", Some(&e)))?;
            }
            stream
        };
        let started = Stream { stream, _output: output, _queues: queues };
        wait("start recording", |tx| {
            let handler = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: the error is null or valid for the call.
                let _ = tx.send(match unsafe { error.as_ref() } {
                    None => Ok(()),
                    Some(e) => Err(failure("start recording", Some(e))),
                });
            });
            // SAFETY: the handler takes the argument ScreenCaptureKit gives it.
            unsafe { started.stream.startCaptureWithCompletionHandler(Some(&handler)) };
        })?;
        Ok(started)
    }

    /// Stops it and waits until it has: no frames or sound come after that.
    fn stop(self) -> Result<(), String> {
        wait("stop recording", |tx| {
            let handler = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: the error is null or valid for the call.
                let _ = tx.send(match unsafe { error.as_ref() } {
                    None => Ok(()),
                    Some(e) => Err(failure("stop recording", Some(e))),
                });
            });
            // SAFETY: the handler takes the argument ScreenCaptureKit gives it.
            unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&handler)) };
        })
    }
}

/// Where the frames go: an MP4, or a GIF.
enum Out {
    Mp4(Mp4),
    Gif {
        /// Raw RGBA frames for `write_gif`, which reads them on its own thread.
        pipe: std::io::PipeWriter,
        writing: JoinHandle<Result<(), String>>,
        size: (u32, u32),
        /// The last frame, as it was sent.
        last: Option<Vec<u8>>,
    },
}

impl Out {
    /// A GIF of `size` at `path`.
    fn gif(path: &Path, size: (u32, u32)) -> Result<Out, String> {
        let file = std::fs::File::create(path).map_err(|e| format!("Couldn't create {}: {e}", path.display()))?;
        let (frames, pipe) = std::io::pipe().map_err(|e| format!("Couldn't start the GIF encoder: {e}"))?;
        let writing = std::thread::spawn(move || write_gif(frames, file, size));
        Ok(Out::Gif { pipe, writing, size, last: None })
    }

    /// A new frame, shown from `at`.
    fn frame(&mut self, buffer: &CVPixelBuffer, at: Duration) -> Result<(), String> {
        match self {
            Out::Mp4(mp4) => mp4.pixel_buffer(buffer, at),
            Out::Gif { pipe, size, last, .. } => {
                let rgba = rgba(buffer, *size)?;
                pipe.write_all(&rgba).map_err(|e| format!("Couldn't write the GIF: {e}"))?;
                *last = Some(rgba);
                Ok(())
            }
        }
    }

    /// The last frame again, from `at`. A GIF shows each frame as long as it lasted, so it needs
    /// nothing.
    fn repeat(&mut self, at: Duration) -> Result<(), String> {
        match self {
            Out::Mp4(mp4) => mp4.repeat(at),
            Out::Gif { .. } => Ok(()),
        }
    }

    fn audio(&mut self, pcm: &[i16], at: Duration) -> Result<(), String> {
        match self {
            Out::Mp4(mp4) => mp4.audio(pcm, at),
            Out::Gif { .. } => Ok(()),
        }
    }

    fn dropped(&self) -> u64 {
        match self {
            Out::Mp4(mp4) => mp4.dropped(),
            Out::Gif { .. } => 0,
        }
    }

    fn finish(self) -> Result<(), String> {
        match self {
            Out::Mp4(mp4) => mp4.finish(),
            Out::Gif { mut pipe, writing, last, .. } => {
                // The last frame again, so the one before lasts until the end, as it was shown.
                if let Some(last) = last {
                    let _ = pipe.write_all(&last);
                }
                drop(pipe);
                writing.join().unwrap_or_else(|_| Err("The GIF encoder stopped unexpectedly".into()))
            }
        }
    }
}

/// A BGRA `buffer` of `size` as RGBA without gaps between the rows, for a GIF.
fn rgba(buffer: &CVPixelBuffer, size: (u32, u32)) -> Result<Vec<u8>, String> {
    let (width, height) = (CVPixelBufferGetWidth(buffer), CVPixelBufferGetHeight(buffer));
    if (width, height) != (size.0 as usize, size.1 as usize) || CVPixelBufferGetPixelFormatType(buffer) != kCVPixelFormatType_32BGRA {
        return Err(format!("A frame of {width} × {height} isn't the GIF's size ({} × {})", size.0, size.1));
    }
    let read_only = CVPixelBufferLockFlags(1);
    // SAFETY: locked for reading while it's read, `height` rows of `stride` bytes, each with
    // `width` pixels of four bytes.
    unsafe {
        if CVPixelBufferLockBaseAddress(buffer, read_only) != 0 {
            return Err("Couldn't read a frame for the GIF".into());
        }
        let (base, stride) = (CVPixelBufferGetBaseAddress(buffer) as *const u8, CVPixelBufferGetBytesPerRow(buffer));
        let mut out = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            let row = std::slice::from_raw_parts(base.add(y * stride), width * 4);
            out.extend(row.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]));
        }
        CVPixelBufferUnlockBaseAddress(buffer, read_only);
        Ok(out)
    }
}

/// What the recorder did.
struct Written {
    /// Frames put in, one a tick (the tests check them).
    #[cfg_attr(not(test), allow(dead_code))]
    frames: u64,
    /// Ticks without a frame in the file: the encoder wasn't ready for it, there was no picture yet
    /// to repeat, or the recorder had to skip.
    #[cfg_attr(not(test), allow(dead_code))]
    dropped: u64,
    /// Ticks with a new frame, rather than the last one again.
    #[cfg_attr(not(test), allow(dead_code))]
    changed: u64,
    /// How long the recording was paused for and left out, but for a pause still under way when it
    /// was stopped.
    #[cfg_attr(not(test), allow(dead_code))]
    paused: Duration,
    notes: Vec<String>,
}

/// The recorder: from `zero` (on the host clock) until the feed says stop, gives `out` a frame each
/// tick at `fps`, and the sound from `sound` mixed. Then the sound to the end of the last frame,
/// and the file's finished.
///
/// While `pause` says so, it gives `out` nothing: the clock stops at the first tick at or after
/// when it was paused, and carries on from that tick once it isn't, counting from as much later
/// as it was paused (see `Pauses::removed`). The sound from the pause is left out, whenever it
/// comes, and the sound from either side of it is put together (see `Pauses::keep`). To know
/// which sound is from a pause, a pause is put down as soon as it's asked for, at the tick it'll
/// begin at, and sound goes into the mix only once the switch has been read since it ended (see
/// `settled`). Stopped while it's paused, the file ends where it was paused.
fn run(mut out: Out, feed: Arc<Feed>, sound: Option<Receiver<Piece>>, fps: u32, zero: i64, pause: Arc<PauseSwitch>) -> Result<Written, String> {
    let steady = Steady::new(fps);
    let mut mixer = Mixer::new(2);
    let mut sound = sound;
    let mut notes = Vec::new();
    let (mut i, mut skipped, mut changed) = (0u64, 0u64, 0u64);
    let mut pauses = Pauses::default();
    // The tick the pause under way begins at, from when it's asked for (it may be still to come).
    let mut paused_from: Option<u64> = None;
    // Sound that's come, but not yet been put in the mix, as it isn't settled whether it's from a
    // pause until the switch has been read since it ended (see `settled`).
    let mut waiting = Vec::new();
    // The sound is the thing that can go wrong without spoiling the picture: it goes on without.
    let lost = |e: String| format!("{}. The rest of the recording has no sound.", e.trim_end_matches('.'));
    loop {
        // What the steady clock counts from, on the host clock.
        let start = zero + pauses.removed();
        let paused = paused_from.is_some_and(|from| i >= from);
        let stop_at = feed.stop_at.load(Ordering::Relaxed);
        // At least one frame, so even a recording stopped at once is a file. One stopped while it's
        // paused ends where it was paused.
        if i > 0 && (steady.tick(i) >= stop_at - start || (paused && stop_at < i64::MAX)) {
            break;
        }
        let (asked, read) = pause.read();
        match paused_from {
            // Paused from the first tick at or after it was asked to be, and never before the first
            // frame. That's known from now, so the sound from then on is left out as it comes.
            None if asked.paused => {
                let from = steady.at_or_after(asked.at - start).max(i).max(1);
                paused_from = Some(from);
                pauses.pause(start + steady.tick(from));
            }
            // Carries on: the clock counts from as much later as it was paused.
            Some(_) if !asked.paused => {
                pauses.resume(asked.at);
                paused_from = None;
                continue;
            }
            _ => {}
        }
        if paused {
            // The sound still comes: what's from before the pause is mixed as it settles, the
            // recording's time standing at the tick it stopped at.
            if let Some(pieces) = &sound {
                let ready = settled(pieces, &mut waiting, read);
                if let Err(e) = mix(&mut out, &mut mixer, ready, &pauses, zero, steady.tick(i)) {
                    notes.push(lost(e));
                    sound = None;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let now = audio::host_now() - start;
        let due = steady.due(i);
        if now < due {
            // Not long at a time, so being stopped is seen soon.
            std::thread::sleep(Duration::from_nanos((due - now).min(20_000_000) as u64));
            continue;
        }
        // Skipping ahead stops where a pause begins.
        let next = steady.next(i, now).min(paused_from.unwrap_or(u64::MAX));
        skipped += next - i;
        i = next;
        if paused_from == Some(i) {
            continue;
        }
        if let Some(pieces) = &sound {
            let ready = settled(pieces, &mut waiting, read);
            if let Err(e) = mix(&mut out, &mut mixer, ready, &pauses, zero, now) {
                notes.push(lost(e));
                sound = None;
            }
        }
        let at = Duration::from_nanos(steady.tick(i) as u64);
        let frame = feed.frames.lock().unwrap().take(start + steady.tick(i));
        match frame {
            Some(frame) => {
                out.frame(&frame.0, at)?;
                changed += 1;
            }
            None => out.repeat(at)?,
        }
        i += 1;
    }
    // The picture ends when the last frame is over; the sound goes on to there, from what the
    // sources still send until they're stopped.
    let end = steady.tick(i);
    if let Some(pieces) = sound {
        // The switch isn't read again: whether it was paused is as it's known now.
        for piece in waiting {
            hear(&mut mixer, &pauses, zero, &piece);
        }
        let until = Instant::now() + LAST_SOUND;
        while let Ok(piece) = pieces.recv_timeout(until.saturating_duration_since(Instant::now())) {
            hear(&mut mixer, &pauses, zero, &piece);
        }
        if let Some((start, pcm)) = mixer.finish(audio::frames(end)) {
            if let Err(e) = out.audio(&pcm, sound_time(start)) {
                notes.push(lost(e));
            }
        }
    }
    if feed.unreadable.load(Ordering::Relaxed) > 0 {
        notes.push("Some of the Mac's sound came in a form RSnip couldn't read, so there's silence there.".into());
    }
    let dropped = out.dropped() + skipped;
    out.finish()?;
    Ok(Written { frames: i, dropped, changed, paused: Duration::from_nanos(pauses.removed() as u64), notes })
}

/// The sound that's come on `pieces` or was `waiting`, and ended by `read`, when the pause switch
/// was read: whether any of it is from a pause is settled. The rest waits for the switch to be read
/// again (a few milliseconds, which the mixer allows for: see `audio::SLACK`).
fn settled(pieces: &Receiver<Piece>, waiting: &mut Vec<Piece>, read: i64) -> Vec<Piece> {
    waiting.extend(pieces.try_iter());
    let lasts = |p: &Piece| (p.samples.len() / encode::AUDIO_CHANNELS as usize) as i64 * 1_000_000_000 / encode::AUDIO_RATE as i64;
    let (ready, later) = std::mem::take(waiting).into_iter().partition(|p| p.at + lasts(p) <= read);
    *waiting = later;
    ready
}

/// Puts `ready` into the mix, and gives `out` what's settled by `now` (on the recording's timeline,
/// in nanoseconds).
fn mix(out: &mut Out, mixer: &mut Mixer, ready: Vec<Piece>, pauses: &Pauses, zero: i64, now: i64) -> Result<(), String> {
    for piece in ready {
        hear(mixer, pauses, zero, &piece);
    }
    match mixer.take(audio::frames(now)) {
        Some((start, pcm)) => out.audio(&pcm, sound_time(start)),
        None => Ok(()),
    }
}

/// Puts `piece` into the mix where it goes on the recording's timeline, less any of it from while
/// the recording was paused.
fn hear(mixer: &mut Mixer, pauses: &Pauses, zero: i64, piece: &Piece) {
    let channels = encode::AUDIO_CHANNELS as usize;
    for (at, part) in pauses.keep(zero, piece.at, piece.samples.len() / channels) {
        mixer.push(piece.lane, at, &piece.samples[part.start * channels..part.end * channels]);
    }
}

/// When frame `frame` of the sound begins.
fn sound_time(frame: i64) -> Duration {
    Duration::from_nanos((frame.max(0) as u128 * 1_000_000_000 / encode::AUDIO_RATE as u128) as u64)
}

/// A recording under way.
pub struct Recording {
    pub started: Instant,
    /// None once it's stopped, or it stopped by itself.
    stream: Option<Stream>,
    microphone: Option<Microphone>,
    feed: Arc<Feed>,
    writer: Option<JoinHandle<Result<Written, String>>>,
    path: PathBuf,
    /// Where it's written until it's finished (see `working_path`).
    working: PathBuf,
    notes: Vec<String>,
    /// The camera's bubble, if it's shown (see `with_camera`).
    camera: Option<Bubble>,
    /// What pauses it; None for a GIF, which can't be paused (see `pause_switch`).
    pause: Option<Arc<PauseSwitch>>,
}

/// Starts recording `area` (in its pixels; all of it if None) of `source`, which is `frame` pixels
/// (`Source::size`), as `format` says, into a new file in `folder`. Sound that can't be had is left
/// out, and the recording's note says why; it fails only if the picture can't be recorded. The
/// camera (`format.camera`) isn't this's to show: the background icon starts its bubble and hands
/// it over (see `with_camera`), as it knows where what's recorded is on the screen.
pub fn start(source: &Source, frame: (u32, u32), area: Option<Area>, format: Format, folder: &Path) -> Result<Recording, String> {
    if !screen::allowed() {
        return Err(screen::refused());
    }
    std::fs::create_dir_all(folder).map_err(|e| format!("Couldn't create {}: {e}", folder.display()))?;
    let fps = if format.gif { GIF_FPS } else { format.fps.clamp(1, 60) };
    let size = output_size(frame, area);
    let part = recorded_area(frame, area, size).map(|a| points(a, source.scale));
    let (hevc, video_note) = codec(format.hevc);
    let mut notes: Vec<String> = video_note.into_iter().filter(|_| !format.gif).collect();
    let path = super::super::platform::new_path(folder, "Recording", if format.gif { "gif" } else { "mp4" });
    let working = super::super::working_path(&path)?;

    // A GIF has no sound. A chosen output can't be had on macOS (see `outputs`): what the Mac
    // plays is recorded whichever it is.
    let (pieces, sound) = channel();
    let mac_sound = !format.gif && format.sound.is_some();
    let feed = Feed::new(mac_sound.then(|| pieces.clone()));
    let config = |sound| configuration(size, part, fps, format.gif, sound);
    let (stream, mac_sound) = match Stream::start(source, &config(mac_sound), mac_sound, feed.clone()) {
        Ok(stream) => (stream, mac_sound),
        // Sound shouldn't stop a recording: it starts again without.
        Err(e) if mac_sound => {
            feed.sound.lock().unwrap().take();
            let stream = Stream::start(source, &config(false), false, feed.clone())?;
            notes.push(format!("The Mac's sound couldn't be recorded, so it was recorded without it. ({e})"));
            (stream, false)
        }
        Err(e) => return Err(e),
    };
    let microphone = match &format.microphone {
        Some(device) if !format.gif => match Microphone::start(device.as_deref(), pieces) {
            Ok(microphone) => Some(microphone),
            Err(problem) => {
                notes.push(problem.note());
                None
            }
        },
        _ => None,
    };
    let with_sound = mac_sound || microphone.is_some();
    let opened = feed.first_frame().and_then(|()| if format.gif { Out::gif(&working, size) } else { Mp4::new(&working, size.0, size.1, fps, hevc, with_sound, Pace::RealTime).map(Out::Mp4) });
    let out = match opened {
        Ok(out) => out,
        Err(e) => {
            let _ = stream.stop();
            if let Some(microphone) = microphone {
                microphone.stop();
            }
            let _ = std::fs::remove_file(&working);
            return Err(e);
        }
    };
    let zero = audio::host_now();
    let started = Instant::now();
    let switch = Arc::new(PauseSwitch::default());
    let writer = {
        let (feed, switch) = (feed.clone(), switch.clone());
        std::thread::spawn(move || run(out, feed, with_sound.then_some(sound), fps, zero, switch))
    };
    let pause = (!format.gif).then_some(switch);
    Ok(Recording { started, stream: Some(stream), microphone, feed, writer: Some(writer), path, working, notes, camera: None, pause })
}

impl Recording {
    /// With the camera's bubble shown for it, if there is one: it's closed when the recording
    /// stops, once the last frame is in, and what it has to say about the camera goes in the
    /// recording's note, as on Linux.
    pub fn with_camera(mut self, camera: Option<Bubble>) -> Recording {
        self.camera = camera;
        self
    }

    /// Pauses it, or carries on with it: what happens while it's paused is left out of the picture
    /// and the sound, and the file plays straight through. The camera's bubble stays meanwhile. A
    /// GIF can't be paused (see `pause_switch`), so this does nothing for one. The menu-bar icon
    /// pauses it through `pause_switch`; this is for the tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_paused(&self, paused: bool) {
        if let Some(pause) = &self.pause {
            pause.set_paused(paused);
        }
    }

    /// Whether it's paused.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn paused(&self) -> bool {
        self.pause.as_ref().is_some_and(|p| p.paused())
    }

    /// What pauses it, held weakly, so it's gone with the recording: for the menu-bar icon, which
    /// lasts longer. None for a GIF, which can't be paused: its encoder shows each frame for as long
    /// as it was on the screen, so the frame before a pause would be shown for all of it.
    pub fn pause_switch(&self) -> Option<Weak<PauseSwitch>> {
        self.pause.as_ref().map(Arc::downgrade)
    }

    /// Stops it and finishes the file; nothing is left in the working folder if that fails.
    pub fn stop(mut self) -> Result<Recorded, String> {
        self.finish().map(|(recorded, _)| recorded)
    }

    /// `stop`, and what the recorder did.
    fn finish(&mut self) -> Result<(Recorded, Written), String> {
        let written = self.wind_up();
        // Closed once the recording has stopped, so it's there to the end.
        let camera = self.camera.take().and_then(Bubble::stop);
        let written = match written {
            Ok(written) => written,
            Err(e) => {
                let _ = std::fs::remove_file(&self.working);
                return Err(e);
            }
        };
        let mut notes = std::mem::take(&mut self.notes);
        notes.extend(written.notes.iter().cloned());
        // Stopped by itself: the file's finished all the same, up to there.
        if let Some(Some(why)) = self.feed.stopped.lock().unwrap().clone() {
            notes.push(format!("macOS stopped the recording part way through ({why})."));
        }
        notes.extend(camera);
        if let Err(e) = super::super::move_into_place(&self.working, &self.path) {
            let _ = std::fs::remove_file(&self.working);
            return Err(e);
        }
        let note = (!notes.is_empty()).then(|| notes.join(" "));
        Ok((Recorded { path: self.path.clone(), note }, written))
    }

    /// Stops the stream and the microphone, then waits for the recorder to finish the file.
    fn wind_up(&mut self) -> Result<Written, String> {
        self.feed.stop(audio::host_now());
        if let Some(stream) = self.stream.take() {
            // One that stopped by itself has stopped already.
            if self.feed.stopped.lock().unwrap().is_none() {
                let _ = stream.stop();
            }
        }
        if let Some(microphone) = self.microphone.take() {
            microphone.stop();
        }
        // The last of the senders goes, so the recorder knows the sound is over.
        self.feed.sound.lock().unwrap().take();
        let writer = self.writer.take().ok_or("The recording was stopped already")?;
        writer.join().unwrap_or_else(|_| Err("The recorder stopped unexpectedly".into()))
    }

    /// It ended by itself: the stream stopped (the display went, the user stopped sharing from the
    /// menu bar, macOS took the permission back), or the encoder failed.
    pub fn ended(&mut self) -> bool {
        self.feed.stopped.lock().unwrap().is_some() || self.writer.as_ref().is_some_and(JoinHandle::is_finished)
    }
}

/// A recording dropped without being stopped leaves nothing behind.
impl Drop for Recording {
    fn drop(&mut self) {
        if self.writer.is_some() {
            let _ = self.wind_up();
            let _ = std::fs::remove_file(&self.working);
        }
    }
}

/// Recording needs nothing installed on macOS.
pub fn available() -> Result<(), String> {
    Ok(())
}

/// What's missing for recording as Settings has it (`hevc` for H.265), if anything: the Screen
/// Recording permission, or an H.265 encoder.
pub fn problem(hevc: bool) -> Option<String> {
    let mut problems = Vec::new();
    if !screen::allowed() {
        problems.push(screen::refused());
    }
    if hevc && !encode::hevc_available() {
        problems.push(format!("{NO_HEVC}, so MP4s will be H.264."));
    }
    (!problems.is_empty()).then(|| problems.join(" "))
}

/// Whether recordings can be H.265.
pub fn hevc_available() -> bool {
    encode::hevc_available()
}

/// Records a moment of a test picture with a tone through the recorder, as a recording would be
/// made now (`hevc` as in Settings), for `rsnip --check-recording`: what it came out as, whether
/// RSnip may record the screen, and the microphones; or why it couldn't be recorded. It needs no
/// screen, and asks the user nothing.
pub fn check(hevc: bool) -> Result<String, String> {
    let (hevc, note) = codec(hevc);
    let dir = super::super::platform::runtime_dir().join(format!("check-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let path = dir.join("check.mp4");
    let recorded = record_test_picture(&path, hevc, Duration::from_millis(1500));
    let sound = recorded.is_ok() && crate::mp4::Movie::open(&path).is_ok_and(|m| m.has_sound());
    // And plays back in the library, which needs a decoder as well.
    let played = recorded.is_ok().then(|| super::super::player::can_play(&path));
    let _ = std::fs::remove_dir_all(&dir);
    recorded?;
    let mut made = format!("Recording works: {} MP4 with AVFoundation", if hevc { "H.265" } else { "H.264" });
    made.push_str(if sound { " and AAC sound." } else { ", but without sound." });
    if let Some(note) = note {
        made = format!("{made}\n{note}");
    }
    made.push_str(&if screen::allowed() { "\nRSnip may record the screen.".to_string() } else { format!("\nRSnip may not record the screen yet. {}", screen::ALLOW) });
    let names: Vec<String> = microphones().into_iter().map(|m| m.name).collect();
    if names.is_empty() {
        made.push_str("\nNo microphone was found.");
    } else {
        let may = match audio::microphone_permission() {
            audio::Permission::Allowed => "RSnip may use them.".to_string(),
            audio::Permission::Refused => "macOS doesn't let RSnip use them: allow RSnip, or the app it was started from, under System Settings > Privacy & Security > Microphone.".to_string(),
            audio::Permission::Restricted => "This Mac's restrictions don't let RSnip use them.".to_string(),
            audio::Permission::NotAsked => "RSnip hasn't asked to use them yet.".to_string(),
        };
        made.push_str(&format!("\nMicrophones: {}. {may}", names.join(", ")));
    }
    match played {
        Some(Err(e)) => made.push_str(&format!("\nPlayback doesn't work: {e}")),
        _ => made.push_str("\nPlayback works."),
    }
    Ok(made)
}

/// Records about `length` of a moving test picture with a 440 Hz tone to `path`, through the
/// recorder a recording uses (`run`), fed as ScreenCaptureKit feeds it: frames as pixel buffers when
/// the picture changes, and sound in pieces stamped with the host clock.
fn record_test_picture(path: &Path, hevc: bool, length: Duration) -> Result<Written, String> {
    record_test_picture_doing(path, hevc, 1, |_| std::thread::sleep(length))
}

/// `record_test_picture`, with its sound sent `burst` pieces at a time (late, as a busy Mac may
/// send it), doing `meanwhile` with the recording's pause switch, and stopped once that's done.
fn record_test_picture_doing(path: &Path, hevc: bool, burst: usize, meanwhile: impl FnOnce(&PauseSwitch)) -> Result<Written, String> {
    let fps = 30;
    // An odd area, as an area picked by hand often is.
    let size = output_size((320, 240), Some(Area { x: 8, y: 6, width: 201, height: 151 }));
    let (pieces, sound) = channel();
    let feed = Feed::new(Some(pieces.clone()));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let switch = Arc::new(PauseSwitch::default());
    let source = {
        let (feed, stop, switch) = (feed.clone(), stop.clone(), switch.clone());
        std::thread::spawn(move || test_source(&feed, pieces, size, &stop, burst, &switch))
    };
    let opened = feed.first_frame().and_then(|()| Mp4::new(path, size.0, size.1, fps, hevc, true, Pace::RealTime));
    let mp4 = match opened {
        Ok(mp4) => mp4,
        Err(e) => {
            stop.store(true, Ordering::Relaxed);
            let _ = source.join();
            return Err(e);
        }
    };
    let zero = audio::host_now();
    let writer = {
        let (feed, switch) = (feed.clone(), switch.clone());
        std::thread::spawn(move || run(Out::Mp4(mp4), feed, Some(sound), fps, zero, switch))
    };
    meanwhile(&switch);
    feed.stop(audio::host_now());
    stop.store(true, Ordering::Relaxed);
    let made = source.join();
    feed.sound.lock().unwrap().take();
    let written = writer.join().unwrap_or_else(|_| Err("The recorder stopped unexpectedly".into()))?;
    made.unwrap_or_else(|_| Err("The test picture stopped unexpectedly".into()))?;
    Ok(written)
}

/// The test picture's source until `stop`: a bar moving across a gradient, changing about 25
/// times a second, and a tone in 10 ms pieces, sent `burst` at a time. The tone is silent while
/// `pause` says so, from a frame after it was paused (by when the recorder has paused), so any of
/// a pause's sound left in a recording shows as silence.
fn test_source(feed: &Feed, sound: Sender<Piece>, size: (u32, u32), stop: &std::sync::atomic::AtomicBool, burst: usize, pause: &PauseSwitch) -> Result<(), String> {
    let piece = (encode::AUDIO_RATE / 100) as usize;
    let start = audio::host_now();
    let mut held = Vec::new();
    for n in 0.. {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let at = start + n as i64 * 10_000_000;
        if n % 4 == 0 {
            feed.frame(at, test_frame(size, n / 4)?);
        }
        let (asked, _) = pause.read();
        let level = if asked.paused && at >= asked.at + 34_000_000 { 0.0 } else { 0.3 };
        let tone = |i: usize| level * ((n as usize * piece + i) as f32 * 440.0 * std::f32::consts::TAU / encode::AUDIO_RATE as f32).sin();
        held.push(Piece { lane: audio::MAC, at, samples: (0..piece).flat_map(|i| [tone(i), tone(i)]).collect() });
        if held.len() >= burst {
            for piece in held.drain(..) {
                let _ = sound.send(piece);
            }
        }
        // The next piece when its time comes, as a microphone sends it.
        std::thread::sleep(Duration::from_nanos((at + 10_000_000 - audio::host_now()).max(0) as u64));
    }
    for piece in held {
        let _ = sound.send(piece);
    }
    Ok(())
}

/// Frame `i` of the test picture, in a BGRA pixel buffer on an IOSurface as ScreenCaptureKit's are.
fn test_frame((width, height): (u32, u32), i: u64) -> Result<CFRetained<CVPixelBuffer>, String> {
    let (width, height) = (width as usize, height as usize);
    let bar = (i as usize * 8) % width;
    // SAFETY: a buffer made here, locked while it's written, `height` rows of `stride` bytes.
    unsafe {
        let surface = NSDictionary::<NSString, AnyObject>::new();
        let key = &*(objc2_core_video::kCVPixelBufferIOSurfacePropertiesKey as *const objc2_core_foundation::CFString as *const NSString);
        let attributes = NSDictionary::from_slices(&[key], &[surface.as_ref() as &AnyObject]);
        let attributes = &*(Retained::as_ptr(&attributes) as *const objc2_core_foundation::CFDictionary);
        let mut buffer: *mut CVPixelBuffer = std::ptr::null_mut();
        let status = objc2_core_video::CVPixelBufferCreate(None, width, height, kCVPixelFormatType_32BGRA, Some(attributes), NonNull::from(&mut buffer));
        let buffer = NonNull::new(buffer).filter(|_| status == 0).map(|b| CFRetained::from_raw(b)).ok_or_else(|| format!("Couldn't make the test picture ({status})"))?;
        CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
        let (base, stride) = (CVPixelBufferGetBaseAddress(&buffer) as *mut u8, CVPixelBufferGetBytesPerRow(&buffer));
        for y in 0..height {
            let row = std::slice::from_raw_parts_mut(base.add(y * stride), width * 4);
            for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
                let on_bar = x.abs_diff(bar) < 6;
                pixel.copy_from_slice(&if on_bar { [255, 255, 255, 255] } else { [(y * 255 / height) as u8, 96, (x * 255 / width) as u8, 255] });
            }
        }
        CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
        Ok(buffer)
    }
}

/// The microphones to record from, by their unique ids. Listing them asks the user nothing.
pub fn microphones() -> Vec<SoundDevice> {
    audio::microphones().into_iter().map(|(id, name)| SoundDevice { id, name }).collect()
}

/// The outputs whose sound can be recorded: none on macOS, which records what the Mac plays
/// without choosing an output (so Settings shows only the switch for it).
pub fn outputs() -> Vec<SoundDevice> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp4::Movie;

    const MS: i64 = 1_000_000;

    #[test]
    fn tells_which_display_was_picked() {
        let display = |id, x, width, height| Display { id, frame: screen::Frame { x, y: 0.0, width, height }, scale: 2.0, pixels: ((width * 2.0) as u32, (height * 2.0) as u32) };
        let (built_in, beside) = (display(1, 0.0, 1512.0, 982.0), display(2, 1512.0, 1920.0, 1080.0));
        let both = [built_in, beside];
        assert_eq!(showing(&both, (1512.0, 0.0, 1920.0, 1080.0)), Some(beside), "where it is on the desktop");
        assert_eq!(showing(&both, (0.0, 0.0, 1920.0, 1080.0)), Some(beside), "from its own top left, the only one that size");
        let twins = [beside, display(3, -1920.0, 1920.0, 1080.0)];
        assert_eq!(showing(&twins, (-1920.0, 0.0, 1920.0, 1080.0)).map(|d| d.id), Some(3));
        assert_eq!(showing(&twins, (0.0, 0.0, 1920.0, 1080.0)), None, "two that size: it can't be told");
        assert_eq!(showing(&both, (40.0, 60.0, 800.0, 600.0)), None, "no display's");
    }

    #[test]
    fn evens_the_area_and_records_it_pixel_for_pixel() {
        let area = Area { x: 10, y: 20, width: 301, height: 199 };
        let size = output_size((3274, 2048), Some(area));
        assert_eq!(size, (300, 198));
        assert_eq!(recorded_area((3274, 2048), Some(area), size), Some(Area { x: 10, y: 20, width: 300, height: 198 }), "a pixel narrower and shorter");
        assert_eq!(output_size((1366, 767), None), (1366, 766));
        assert_eq!(recorded_area((1366, 767), None, (1366, 766)), None, "all of it");
        // Too small is made 16, from what there is.
        let tiny = Area { x: 0, y: 0, width: 9, height: 40 };
        let size = output_size((3274, 2048), Some(tiny));
        assert_eq!(size, (16, 40));
        assert_eq!(recorded_area((3274, 2048), Some(tiny), size), Some(tiny));
        // Kept on the frame.
        let over = Area { x: 3000, y: 2000, width: 500, height: 100 };
        assert_eq!(recorded_area((3274, 2048), Some(over), output_size((3274, 2048), Some(over))), Some(Area { x: 3000, y: 2000, width: 274, height: 48 }));
        let all = Area { x: 0, y: 0, width: 3274, height: 2048 };
        assert_eq!(recorded_area((3274, 2048), Some(all), (3274, 2048)), None);
        // In points, at the display's scale.
        let r = points(Area { x: 101, y: 50, width: 300, height: 198 }, 2.0);
        assert_eq!((r.origin.x, r.origin.y, r.size.width, r.size.height), (50.5, 25.0, 150.0, 99.0));
    }

    #[test]
    fn the_steady_clock_never_drifts() {
        for fps in [1, 7, 10, 12, 15, 24, 25, 30, 50, 60] {
            let steady = Steady::new(fps);
            assert_eq!(steady.tick(0), 0);
            assert_eq!(steady.tick(fps as u64 * 3600), 3_600_000_000_000, "an hour at {fps} is an hour");
            let interval = 1_000_000_000 / fps as i64;
            assert!((0..1000).all(|i| (steady.tick(i + 1) - steady.tick(i)).abs_diff(interval) <= 1), "{fps}");
            assert!((20 * MS..=60 * MS).contains(&steady.lag), "{fps}: {}", steady.lag);
            assert_eq!(steady.due(3) - steady.tick(3), steady.lag);
        }
        assert_eq!(Steady::new(60).lag, 33_333_333, "two frames at 60");
        assert_eq!(Steady::new(30).lag, 60 * MS, "no more than 60 ms");
    }

    #[test]
    fn a_recording_far_behind_skips_ahead() {
        let steady = Steady::new(30);
        assert_eq!(steady.next(10, steady.due(10)), 10);
        assert_eq!(steady.next(10, steady.due(10) + 400 * MS), 10, "a little behind catches up frame by frame");
        // Two seconds behind: on to the last tick due.
        let now = steady.due(10) + 2000 * MS;
        let next = steady.next(10, now);
        assert_eq!(next, 70);
        assert!(steady.due(next) <= now && steady.due(next + 1) > now);
    }

    #[test]
    fn each_tick_takes_the_newest_frame_shown_by_then() {
        let mut frames = Frames::new();
        assert_eq!(frames.take(0), None, "none yet");
        frames.push(-5, 'a');
        assert_eq!(frames.take(0), Some('a'), "one shown before the start is the first");
        assert_eq!(frames.take(33), None, "nothing changed: a repeat");
        // Faster than the rate: only the newest by the tick.
        frames.push(40, 'b');
        frames.push(50, 'c');
        frames.push(70, 'd');
        assert_eq!(frames.take(66), Some('c'));
        assert_eq!(frames.take(100), Some('d'), "the one after waits for its tick");
        // Out of order is left out; past `KEEP`, the oldest go.
        frames.push(120, 'e');
        frames.push(110, 'x');
        assert_eq!(frames.take(133), Some('e'));
        for (i, f) in ['f', 'g', 'h', 'i', 'j'].into_iter().enumerate() {
            frames.push(140 + i as i64, f);
        }
        assert_eq!(frames.queue.len(), KEEP);
        assert_eq!(frames.take(1000), Some('j'));
        assert!(frames.is_empty());
    }

    /// Ten minutes at 30 frames a second of a screen that changes at odd times (some seconds
    /// about as fast as the rate, some slower, some not at all), each frame coming 5 to 25 ms after
    /// it was shown: every tick has a frame, which is the newest shown by then.
    #[test]
    fn a_steady_rate_from_frames_that_come_when_they_like() {
        let steady = Steady::new(30);
        let mut shown = Vec::new();
        let (mut t, mut seed) = (0i64, 7i64);
        while t < 600_000 * MS {
            seed = (seed * 1_103_515_245 + 12_345) % 2_147_483_648;
            // No faster than the rate, which ScreenCaptureKit is asked for.
            let gap = match t / 1_000_000_000 % 4 {
                0 => 34 * MS + seed % (4 * MS),
                1 => 50 * MS + seed % (100 * MS),
                2 => 3000 * MS,
                _ => 40 * MS + seed % (8 * MS),
            };
            // They come in the order they were shown.
            let came = shown.last().map_or(0, |&(_, came)| came).max(t + 5 * MS + seed % (20 * MS));
            shown.push((t, came));
            t += gap;
        }
        let mut frames = Frames::new();
        let (mut next, mut picture) = (0, None);
        let ticks = 30 * 600;
        let (mut new, mut repeats) = (0, 0);
        for i in 0..ticks {
            let due = steady.due(i);
            while next < shown.len() && shown[next].1 <= due {
                frames.push(shown[next].0, next);
                next += 1;
            }
            match frames.take(steady.tick(i)) {
                Some(f) => {
                    picture = Some(f);
                    new += 1;
                }
                None => repeats += 1,
            }
            let newest = shown.iter().rposition(|&(at, came)| at <= steady.tick(i) && came <= due);
            assert_eq!(picture, newest, "tick {i}");
        }
        assert_eq!(new + repeats, ticks, "a frame a tick");
        assert!(repeats > 1000 && new > 1000, "both new frames and repeats: {new} new, {repeats} repeated");
    }

    #[test]
    fn says_when_its_not_h265() {
        let (hevc, note) = codec(true);
        if hevc {
            assert_eq!(note, None);
        } else {
            assert_eq!(note.as_deref(), Some("This Mac has no H.265 encoder, so it was recorded as H.264."));
        }
        assert_eq!(codec(false), (false, None));
        assert!(outputs().is_empty(), "macOS can't choose an output");
        assert_eq!(available(), Ok(()));
    }

    /// The recorder, fed a test picture and a tone as ScreenCaptureKit feeds it: a constant frame
    /// rate, the sound as long as the picture, and nothing in between missing.
    #[test]
    fn records_a_test_picture_at_a_steady_rate() {
        let dir = std::env::temp_dir().join(format!("rsnip-sck-test-picture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("check.mp4");
        let written = match record_test_picture(&path, false, Duration::from_millis(2000)) {
            Ok(written) => written,
            // A Mac without an H.264 encoder (a hosted one may have none).
            Err(e) if e.contains("encoder") => {
                let _ = std::fs::remove_dir_all(&dir);
                return crate::testing::skipped(e);
            }
            Err(e) => panic!("{e}"),
        };
        let movie = Movie::open(&path).unwrap();
        assert_eq!((movie.width, movie.height), (200, 150));
        // About two seconds, however busy the Mac (it's stopped two seconds after it started).
        assert!((55..=75).contains(&written.frames), "{} frames", written.frames);
        let shown = movie.shown();
        // Should a frame be neither in the file nor counted, where: after which frames the next
        // comes more than a frame later (which is right where one was dropped).
        let gaps: Vec<(usize, f64)> = shown[0].windows(2).enumerate().filter(|(_, w)| w[1] - w[0] > 0.04).map(|(i, w)| (i, w[1] - w[0])).collect();
        assert_eq!(
            movie.frames() as u64 + written.dropped,
            written.frames,
            "a frame a tick, but those dropped: {} in the file from {:?} s to {:?} s, {} dropped, {} of the ticks' frames new, gaps {gaps:?}",
            movie.frames(),
            shown[0].first(),
            shown[0].last(),
            written.dropped,
            written.changed
        );
        let length = movie.duration();
        assert!(length.abs_diff(Duration::from_nanos(Steady::new(30).tick(written.frames) as u64)) <= Duration::from_millis(34), "{length:?} for {} frames", written.frames);
        assert!(movie.has_sound());
        let sound_end = shown[1].last().unwrap() + 1024.0 / encode::AUDIO_RATE as f64;
        assert!((sound_end - length.as_secs_f64()).abs() < 0.05, "the sound lasts until {sound_end} s, the picture {length:?}");
        assert!(movie.keyframes().iter().any(|k| k.abs_diff(Duration::from_secs(1)) < Duration::from_millis(40)), "a keyframe at 1 s: {:?}", movie.keyframes());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pausing_what_is_paused_or_resuming_what_isnt_changes_nothing() {
        let switch = PauseSwitch::default();
        switch.set_paused_at(false, || 5 * MS);
        assert_eq!(switch.read().0, Asked { paused: false, at: 0 }, "carrying on with what isn't paused");
        switch.set_paused_at(true, || 10 * MS);
        switch.set_paused_at(true, || 20 * MS);
        assert_eq!(switch.read().0, Asked { paused: true, at: 10 * MS }, "paused twice, it's paused from the first");
        assert!(switch.paused());
        switch.set_paused_at(false, || 30 * MS);
        switch.set_paused_at(false, || 40 * MS);
        assert_eq!(switch.read().0, Asked { paused: false, at: 30 * MS });
        assert!(!switch.paused());
        // What it's asked from now is asked after it was read.
        let (_, read) = switch.read();
        switch.set_paused(true);
        assert!(switch.read().0.at >= read);
    }

    #[test]
    fn finds_the_first_tick_at_or_after_a_time() {
        for fps in [1, 7, 24, 30, 60] {
            let steady = Steady::new(fps);
            for t in (0..3_000_000_000i64).step_by(7_777_777).chain([0, steady.tick(5), steady.tick(5) + 1, steady.tick(5) - 1]) {
                let first = steady.at_or_after(t);
                assert!(steady.tick(first) >= t && (first == 0 || steady.tick(first - 1) < t), "{fps}: {t} ns gives tick {first}");
            }
        }
        assert_eq!(Steady::new(30).at_or_after(-5), 0, "before the start");
    }

    #[test]
    fn a_pause_moves_the_clock_on_by_how_long_it_lasted() {
        let mut pauses = Pauses::default();
        assert_eq!(pauses.removed(), 0);
        pauses.resume(50 * MS);
        assert!(pauses.done.is_empty() && pauses.since.is_none(), "carrying on with what isn't paused");
        pauses.pause(100 * MS);
        pauses.pause(150 * MS);
        assert_eq!(pauses.since, Some(100 * MS), "paused twice, it's paused from the first");
        assert_eq!(pauses.removed(), 0, "the pause under way isn't taken out of the clock yet");
        pauses.resume(400 * MS);
        assert_eq!((pauses.done.as_slice(), pauses.removed()), (&[(100 * MS, 400 * MS)][..], 300 * MS));
        pauses.pause(1000 * MS);
        pauses.resume(1200 * MS);
        assert_eq!(pauses.removed(), 500 * MS, "two pauses");

        // At 30 a second from `zero`, paused at tick 10 for 700 ms: tick 10 comes when it's resumed,
        // and those after it a frame apart, as before.
        let (steady, zero) = (Steady::new(30), 5_000_000 * MS);
        let mut pauses = Pauses::default();
        let paused = zero + steady.tick(10);
        pauses.pause(paused);
        pauses.resume(paused + 700 * MS);
        let start = zero + pauses.removed();
        assert_eq!(start + steady.tick(10), paused + 700 * MS);
        assert_eq!(steady.tick(11) - steady.tick(10), steady.tick(1));
    }

    #[test]
    fn sound_from_a_pause_is_left_out_and_the_rest_closes_up() {
        // 48 frames a millisecond; paused from 100 ms to 300 ms after `zero`, which takes out 9600.
        let zero = 1_000_000 * MS;
        let mut pauses = Pauses::default();
        pauses.pause(zero + 100 * MS);
        pauses.resume(zero + 300 * MS);
        let keep = |pauses: &Pauses, at: i64, count: usize| pauses.keep(zero, zero + at * MS, count);
        assert_eq!(keep(&pauses, 0, 2400), [(0, 0..2400)], "before");
        assert_eq!(keep(&pauses, 80, 1920), [(3840, 0..960)], "into the pause: up to where it began");
        assert!(keep(&pauses, 150, 480).is_empty(), "from the pause, however late it comes");
        assert_eq!(keep(&pauses, 290, 960), [(4800, 480..960)], "out of the pause: from where it ended, closed up");
        assert_eq!(keep(&pauses, 90, 12_000), [(4320, 0..480), (4800, 10_080..12_000)], "across all of it");
        assert_eq!(keep(&pauses, 400, 100), [(9600, 0..100)], "after");
        // The parts from either side follow on from each other.
        let (before, after) = (keep(&pauses, 80, 1920), keep(&pauses, 290, 960));
        assert_eq!(before[0].0 + before[0].1.len() as i64, after[0].0);

        // A pause under way lasts until further notice.
        pauses.pause(zero + 500 * MS);
        assert_eq!(keep(&pauses, 490, 960), [(23_520 - 9600, 0..480)]);
        assert!(keep(&pauses, 600, 480).is_empty(), "from the pause under way");
        assert_eq!(keep(&pauses, 400, 100), [(9600, 0..100)], "a piece that comes late, from before it");
        // Without a pause, a piece goes where it was stamped, as it always has.
        assert_eq!(Pauses::default().keep(zero, zero + 21 * MS, 1024), [(audio::frames(21 * MS), 0..1024)]);
    }

    #[test]
    fn sound_waits_until_its_known_whether_it_was_paused() {
        let (pieces, sound) = channel();
        // 10 ms each.
        let piece = |at: i64| Piece { lane: audio::MAC, at, samples: vec![0.0; 2 * 480] };
        let mut waiting = Vec::new();
        for at in [0, 10 * MS, 20 * MS] {
            pieces.send(piece(at)).unwrap();
        }
        let at = |ready: Vec<Piece>| ready.iter().map(|p| p.at).collect::<Vec<_>>();
        assert_eq!(at(settled(&sound, &mut waiting, 25 * MS)), [0, 10 * MS], "those over by when the switch was read");
        assert_eq!(waiting.len(), 1, "the one still going then waits");
        pieces.send(piece(30 * MS)).unwrap();
        assert_eq!(at(settled(&sound, &mut waiting, 30 * MS)), [20 * MS]);
        assert!(settled(&sound, &mut waiting, 39 * MS).is_empty(), "not quite over");
        assert_eq!(at(settled(&sound, &mut waiting, 40 * MS)), [30 * MS]);
        assert!(waiting.is_empty());
    }

    /// What the recorder made of the test picture while doing `meanwhile` with its pause switch,
    /// with the sound sent `burst` pieces at a time: one, as soon as each begins, so sound from
    /// after a pause begins comes before the recorder reaches that tick; or five (50 ms late, at
    /// most), so some from before a pause comes after it began, and some from the pause after it
    /// ended. And where. None if this Mac has no H.264 encoder.
    fn record_test_picture_pausing(name: &str, burst: usize, meanwhile: impl FnOnce(&PauseSwitch)) -> Option<(PathBuf, Written)> {
        let dir = std::env::temp_dir().join(format!("rsnip-sck-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("paused.mp4");
        match record_test_picture_doing(&path, false, burst, meanwhile) {
            Ok(written) => Some((path, written)),
            Err(e) if e.contains("encoder") => {
                let _ = std::fs::remove_dir_all(&dir);
                crate::testing::skipped(e);
                None
            }
            Err(e) => panic!("{e}"),
        }
    }

    /// The test picture's file, as it should be however it was paused: a frame a tick but those
    /// dropped, the picture and the sound as long as each other, and neither with a hole in it:
    /// no frame further from the one before than a frame, unless one was dropped there, no gap
    /// between the sound's AAC frames, and no silence where a pause was, but for a hundredth of a
    /// second at most after each of the `resumed` pauses: the test tone's piece it was resumed in
    /// the middle of was made while it was paused, so it's silent.
    fn closed_up(path: &Path, written: &Written, resumed: usize) -> Movie {
        let movie = Movie::open(path).unwrap();
        assert_eq!(movie.frames() as u64 + written.dropped, written.frames, "a frame a tick, but those dropped");
        let length = movie.duration();
        assert!(length.abs_diff(Duration::from_nanos(Steady::new(30).tick(written.frames) as u64)) <= Duration::from_millis(34), "{length:?} for {} frames", written.frames);
        let shown = movie.shown();
        let gaps: Vec<(usize, f64)> = shown[0].windows(2).enumerate().filter(|(_, w)| w[1] - w[0] > 0.05).map(|(i, w)| (i, w[1] - w[0])).collect();
        assert!(gaps.len() as u64 <= written.dropped, "the picture has holes after frames {gaps:?}, with {} dropped", written.dropped);
        assert!(movie.has_sound());
        let sound_end = shown[1].last().unwrap() + 1024.0 / encode::AUDIO_RATE as f64;
        assert!((sound_end - length.as_secs_f64()).abs() < 0.05, "the sound lasts until {sound_end} s, the picture {length:?}");
        assert!(shown[1].windows(2).all(|w| (w[1] - w[0] - 1024.0 / 48_000.0).abs() < 1e-6), "the sound's frames follow on");
        let quiet = quiet(path, length.as_secs_f64());
        assert!(quiet.len() <= resumed, "silence in the sound at {quiet:?} s");
        movie
    }

    /// Where the test picture's tone is silent in `path`, a recording `length` seconds long: the
    /// start of each hundredth of a second, but for the first and last tenth, whose root mean
    /// square is under a quarter of the tone's, as macOS's own `afconvert` decodes it.
    fn quiet(path: &Path, length: f64) -> Vec<f64> {
        let wav = path.with_extension("wav");
        let status = std::process::Command::new("afconvert").args(["-f", "WAVE", "-d", "LEI16@48000"]).arg(path).arg(&wav).status().unwrap();
        assert!(status.success());
        let data = std::fs::read(&wav).unwrap();
        std::fs::remove_file(&wav).unwrap();
        let at = data.windows(4).position(|w| w == b"data").unwrap() + 8;
        // Interleaved stereo: 960 samples a hundredth.
        let samples: Vec<f64> = data[at..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f64 / 32768.0).collect();
        let level = |c: &[f64]| (c.iter().map(|s| s * s).sum::<f64>() / c.len() as f64).sqrt();
        let tone = 0.3 / 2f64.sqrt();
        samples.chunks_exact(960).enumerate().map(|(n, c)| (n as f64 / 100.0, level(c))).filter(|&(t, l)| t >= 0.1 && t + 0.11 <= length && l < tone / 4.0).map(|(t, _)| t).collect()
    }

    /// The test picture, paused in the middle for 700 ms: the file is shorter by the pause, and
    /// plays straight through.
    #[test]
    fn a_pause_is_left_out_of_the_recording() {
        let (mut begun, mut paused, mut resumed, mut ended) = (0, 0, 0, 0);
        let Some((path, written)) = record_test_picture_pausing("paused", 1, |switch| {
            begun = audio::host_now();
            std::thread::sleep(Duration::from_millis(600));
            paused = audio::host_now();
            switch.set_paused(true);
            std::thread::sleep(Duration::from_millis(700));
            resumed = audio::host_now();
            switch.set_paused(false);
            std::thread::sleep(Duration::from_millis(700));
            ended = audio::host_now();
        }) else {
            return;
        };
        let frame = Steady::new(30).tick(1);
        let left_out = written.paused.as_nanos() as i64;
        // From the first tick at or after it was paused, to when it was resumed.
        assert!(left_out <= resumed - paused + MS && left_out >= resumed - paused - frame - MS, "{:?} left out of a pause of {} ms", written.paused, (resumed - paused) / MS);
        // The rest is in it: from the start to the first tick at or after it was stopped.
        let length = Steady::new(30).tick(written.frames);
        assert!((ended - begun - MS..=ended - begun + 2 * frame).contains(&(length + left_out)), "{} ms with {} ms left out, in {} ms", length / MS, left_out / MS, (ended - begun) / MS);
        closed_up(&path, &written, 1);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Two pauses, then a third still under way when it's stopped, which ends the file where it
    /// was paused; pausing again while it's paused, and resuming while it isn't, change nothing.
    #[test]
    fn pauses_twice_then_stops_while_paused() {
        let (mut begun, mut lengths, mut last) = (0, Vec::new(), 0);
        let Some((path, written)) = record_test_picture_pausing("paused-twice", 5, |switch| {
            let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
            begun = audio::host_now();
            switch.set_paused(false);
            wait(400);
            for _ in 0..2 {
                let paused = audio::host_now();
                switch.set_paused(true);
                wait(200);
                switch.set_paused(true);
                wait(200);
                lengths.push(audio::host_now() - paused);
                switch.set_paused(false);
                wait(400);
            }
            last = audio::host_now();
            switch.set_paused(true);
            wait(400);
        }) else {
            return;
        };
        let frame = Steady::new(30).tick(1);
        let (asked, left_out) = (lengths.iter().sum::<i64>(), written.paused.as_nanos() as i64);
        assert!(left_out <= asked + 2 * MS && left_out >= asked - 2 * frame - 2 * MS, "{:?} left out of pauses of {lengths:?}", written.paused);
        let length = Steady::new(30).tick(written.frames);
        assert!((last - begun - MS..=last - begun + 2 * frame).contains(&(length + left_out)), "ends where it was last paused: {} ms with {} ms left out, paused {} ms in", length / MS, left_out / MS, (last - begun) / MS);
        closed_up(&path, &written, 2);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn checks_recording_without_the_screen() {
        let made = match check(false) {
            Ok(made) => made,
            Err(e) if e.contains("encoder") => return crate::testing::skipped(e),
            Err(e) => panic!("{e}"),
        };
        let lines: Vec<&str> = made.lines().collect();
        assert_eq!(lines[0], "Recording works: H.264 MP4 with AVFoundation and AAC sound.", "{made}");
        assert!(lines[1].starts_with("RSnip may"), "{made}");
        assert!(lines[2].starts_with("Microphones: ") || lines[2] == "No microphone was found.", "{made}");
        assert!(lines[3].starts_with("Playback"), "{made}");
        assert!(!super::super::super::platform::runtime_dir().join(format!("check-{}", std::process::id())).exists(), "nothing left behind");
    }

    /// The delegate being told the stream stopped (as when the display goes, or the user stops
    /// sharing from the menu bar): the recording knows, and its note says why unless the user
    /// stopped it.
    #[test]
    fn a_stream_that_stops_by_itself_says_so() {
        for (code, said) in [(SCStreamErrorCode::SystemStoppedStream.0, true), (SCStreamErrorCode::UserStopped.0, false)] {
            let (pieces, _sound) = channel();
            let feed = Feed::new(Some(pieces));
            let output = StreamOutput::new(feed.clone());
            // SAFETY: an error made here, passed as ScreenCaptureKit would pass one; the stream
            // argument isn't looked at.
            unsafe {
                let error = NSError::errorWithDomain_code_userInfo(&NSString::from_str("com.apple.ScreenCaptureKit.SCStreamErrorDomain"), code, None);
                let stream = SCStream::new();
                let () = msg_send![&*output, stream: &*stream, didStopWithError: &*error];
            }
            assert!(feed.stop_at.load(Ordering::Relaxed) <= audio::host_now());
            assert!(feed.sound.lock().unwrap().is_none(), "no more of the Mac's sound");
            assert_eq!(feed.stopped.lock().unwrap().as_ref().map(Option::is_some), Some(said));
            assert!(feed.first_frame().unwrap_err().starts_with("macOS stopped the recording as it started"));
        }
    }

    // What follows records the real screen: it needs the Screen Recording permission and a display
    // that's awake. Run with `cargo test --release sck::tests -- --ignored --nocapture --test-threads 1`.

    /// The folder a test's recordings go in, made empty.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rsnip-sck-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn format(gif: bool, hevc: bool, fps: u32, sound: bool) -> Format {
        Format { gif, hevc, fps, sound: sound.then_some(None), microphone: None, camera: None }
    }

    /// Plays the system's Ping over and over while it's held.
    struct Pinging(Arc<std::sync::atomic::AtomicBool>, Option<JoinHandle<()>>);

    fn ping() -> Pinging {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let playing = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let _ = std::process::Command::new("afplay").args(["-v", "0.5", "/System/Library/Sounds/Ping.aiff"]).status();
                }
            })
        };
        Pinging(stop, Some(playing))
    }

    impl Drop for Pinging {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
            if let Some(playing) = self.1.take() {
                let _ = playing.join();
            }
        }
    }

    /// With `RSNIP_MOVE_POINTER` set (for measuring on a Mac nobody is using), moves the pointer
    /// round in a circle on the display under it while it's held, so the screen changes (the
    /// pointer is in the recording), and puts it back after. Otherwise it does nothing.
    struct Moving(Arc<std::sync::atomic::AtomicBool>, Option<JoinHandle<()>>);

    fn move_pointer() -> Moving {
        use objc2_core_graphics::{CGEvent, CGWarpMouseCursorPosition};
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        if std::env::var_os("RSNIP_MOVE_POINTER").is_none() {
            return Moving(stop, None);
        }
        let display = screen::display_under_pointer().unwrap();
        let was = CGEvent::location(CGEvent::new(None).as_deref());
        let moving = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let (x, y) = (display.frame.x + display.frame.width / 2.0, display.frame.y + display.frame.height / 2.0);
                let mut angle = 0f64;
                while !stop.load(Ordering::Relaxed) {
                    angle += 0.05;
                    CGWarpMouseCursorPosition(CGPoint::new(x + 300.0 * angle.cos(), y + 200.0 * angle.sin()));
                    std::thread::sleep(Duration::from_millis(8));
                }
                CGWarpMouseCursorPosition(was);
            })
        };
        Moving(stop, Some(moving))
    }

    impl Drop for Moving {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
            if let Some(moving) = self.1.take() {
                let _ = moving.join();
            }
        }
    }

    /// Records `seconds` of `area` of the display under the pointer as `format` says, and what came
    /// of it.
    fn record(area: Option<Area>, format: Format, seconds: f64, dir: &Path) -> (Recorded, Written) {
        let display = screen::display_under_pointer().expect("a display");
        let source = Source::display(&display).unwrap();
        assert_eq!(source.size(), display.pixels);
        let started = Instant::now();
        let mut recording = start(&source, source.size(), area, format, dir).unwrap();
        let took = started.elapsed();
        std::thread::sleep(Duration::from_secs_f64(seconds));
        assert!(!recording.ended());
        let stopping = Instant::now();
        let (recorded, written) = recording.finish().unwrap();
        eprintln!(
            "{}: started in {took:?}, stopped in {:?}, {} frames ({} new), {} dropped, note {:?}",
            recorded.path.display(),
            stopping.elapsed(),
            written.frames,
            written.changed,
            written.dropped,
            recorded.note
        );
        assert!(recorded.path.exists() && recorded.path.starts_with(dir));
        assert!(std::fs::read_dir(dir.join(".rsnip")).unwrap().next().is_none(), "nothing left in the working folder");
        (recorded, written)
    }

    /// The level of an MP4's sound, its loudest tenth of a second's root mean square from 0 to 1,
    /// as macOS's own `afconvert` decodes it.
    fn loudness(path: &Path) -> f64 {
        let wav = path.with_extension("wav");
        let status = std::process::Command::new("afconvert").args(["-f", "WAVE", "-d", "LEI16@48000"]).arg(path).arg(&wav).status().unwrap();
        assert!(status.success());
        let data = std::fs::read(&wav).unwrap();
        std::fs::remove_file(&wav).unwrap();
        let at = data.windows(4).position(|w| w == b"data").unwrap() + 8;
        let samples: Vec<f64> = data[at..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f64 / 32768.0).collect();
        samples.chunks(9600).map(|c| (c.iter().map(|s| s * s).sum::<f64>() / c.len() as f64).sqrt()).fold(0.0, f64::max)
    }

    /// What `Movie` should say of an MP4 of `seconds` at `fps` and `size`, made as `written` says.
    fn check_mp4(path: &Path, size: (u32, u32), fps: u32, seconds: f64, written: &Written, sound: bool) -> Movie {
        let movie = Movie::open(path).unwrap();
        assert_eq!((movie.width, movie.height), size);
        let expected = seconds * fps as f64;
        // The frames from start to stop, a tick each (it takes a moment to stop).
        assert!((written.frames as f64 - expected).abs() <= fps as f64 / 5.0 + 1.0, "{} frames for {expected}", written.frames);
        assert_eq!(movie.frames() as u64 + written.dropped, written.frames, "a constant frame rate, but for those dropped");
        let length = movie.duration();
        assert!(length.abs_diff(Duration::from_nanos(Steady::new(fps).tick(written.frames) as u64)) <= Duration::from_secs(1) / fps, "{length:?}");
        let keyframes = movie.keyframes();
        for second in 0..seconds as u64 {
            assert!(keyframes.iter().any(|k| k.abs_diff(Duration::from_secs(second)) <= Duration::from_secs(1) / fps), "a keyframe at {second} s: {keyframes:?}");
        }
        assert!(!movie.reorders());
        assert_eq!(movie.has_sound(), sound);
        super::super::super::player::can_play(path).unwrap();
        movie
    }

    #[test]
    #[ignore = "records the real screen"]
    fn records_the_display_with_its_sound() {
        let dir = folder("display");
        let display = screen::display_under_pointer().unwrap();
        let (pinging, moving) = (ping(), move_pointer());
        let (recorded, written) = record(None, format(false, false, 30, true), 3.0, &dir);
        drop((pinging, moving));
        let size = (display.pixels.0 & !1, display.pixels.1 & !1);
        let movie = check_mp4(&recorded.path, size, 30, 3.0, &written, true);
        let shown = movie.shown();
        let sound_end = shown[1].last().unwrap() + 1024.0 / encode::AUDIO_RATE as f64;
        assert!((sound_end - movie.duration().as_secs_f64()).abs() < 0.05, "sound to {sound_end}, picture {:?}", movie.duration());
        let level = loudness(&recorded.path);
        eprintln!("loudest {level:.3}");
        assert!(level > 0.01, "the pings are heard: {level}");
        let cut = dir.join("cut.mp4");
        let (from, to) = movie.cut(&recorded.path, &cut, Duration::from_secs(1), Duration::from_secs(2)).unwrap();
        assert!(from.abs_diff(Duration::from_secs(1)) <= Duration::from_millis(34) && to.abs_diff(Duration::from_secs(2)) <= Duration::from_millis(34), "{from:?} to {to:?}");
        let part = Movie::open(&cut).unwrap();
        assert!(part.has_sound() && part.duration().abs_diff(Duration::from_secs(1)) <= Duration::from_millis(67), "{:?}", part.duration());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "records the real screen"]
    fn records_an_area_pixel_for_pixel() {
        let dir = folder("area");
        let area = Area { x: 101, y: 77, width: 641, height: 359 };
        let (recorded, written) = record(Some(area), format(false, false, 30, false), 3.0, &dir);
        check_mp4(&recorded.path, (640, 358), 30, 3.0, &written, false);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "records the real screen"]
    fn records_hevc() {
        let dir = folder("hevc");
        let area = Area { x: 0, y: 0, width: 1920, height: 1080 };
        let (recorded, written) = record(Some(area), format(false, true, 30, true), 3.0, &dir);
        check_mp4(&recorded.path, (1920, 1080), 30, 3.0, &written, true);
        assert!(std::fs::read(&recorded.path).unwrap().windows(4).any(|w| w == b"hvc1"), "HEVC");
        eprintln!("loudest {:.4} with nothing playing", loudness(&recorded.path));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "records the real screen"]
    fn records_a_gif() {
        let dir = folder("gif");
        let area = Area { x: 200, y: 150, width: 481, height: 271 };
        let (recorded, _) = record(Some(area), format(true, false, 30, true), 3.0, &dir);
        assert!(recorded.path.extension().is_some_and(|e| e == "gif"));
        let mut decoder = gif::DecodeOptions::new().read_info(std::fs::File::open(&recorded.path).unwrap()).unwrap();
        assert_eq!((decoder.width(), decoder.height()), (480, 270));
        let (mut frames, mut length) = (0, 0u32);
        while let Some(frame) = decoder.read_next_frame().unwrap() {
            frames += 1;
            length += frame.delay as u32;
        }
        eprintln!("{frames} frames, {length} hundredths of a second");
        assert!(frames >= 1 && length.abs_diff(300) <= 40, "{frames} frames over {length} hundredths");
        keep_sample(&recorded.path);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "records the real screen"]
    fn a_recording_stopped_at_once_is_a_file() {
        let dir = folder("at-once");
        let (recorded, written) = record(None, format(false, false, 30, true), 0.0, &dir);
        assert!(written.frames >= 1);
        assert!(Movie::open(&recorded.path).unwrap().frames() >= 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The display with its sound, paused for a second in the middle of three: two seconds in the
    /// file, which play straight through, the camera's bubble (if there were one) left alone.
    #[test]
    #[ignore = "records the real screen"]
    fn pauses_a_recording_of_the_display() {
        let dir = folder("paused");
        let display = screen::display_under_pointer().unwrap();
        let source = Source::display(&display).unwrap();
        let (pinging, moving) = (ping(), move_pointer());
        let mut recording = start(&source, source.size(), None, format(false, false, 30, true), &dir).unwrap();
        let switch = recording.pause_switch().expect("an MP4 can be paused");
        std::thread::sleep(Duration::from_secs(1));
        assert!(!recording.paused());
        recording.set_paused(true);
        assert!(recording.paused() && switch.upgrade().is_some_and(|s| s.paused()), "the icon sees it paused");
        std::thread::sleep(Duration::from_secs(1));
        recording.set_paused(false);
        std::thread::sleep(Duration::from_secs(1));
        assert!(!recording.ended());
        let (recorded, written) = recording.finish().unwrap();
        drop((pinging, moving, recording));
        assert!(switch.upgrade().is_none(), "the switch is gone with the recording");
        eprintln!("{}: {} frames ({} new), {} dropped, {:?} left out, note {:?}", recorded.path.display(), written.frames, written.changed, written.dropped, written.paused, recorded.note);
        assert!(written.paused.abs_diff(Duration::from_millis(1000)) <= Duration::from_millis(40), "{:?} left out", written.paused);
        let size = (display.pixels.0 & !1, display.pixels.1 & !1);
        let movie = check_mp4(&recorded.path, size, 30, 2.0, &written, true);
        let shown = movie.shown();
        let sound_end = shown[1].last().unwrap() + 1024.0 / encode::AUDIO_RATE as f64;
        assert!((sound_end - movie.duration().as_secs_f64()).abs() < 0.05, "sound to {sound_end}, picture {:?}", movie.duration());
        assert!(shown[1].windows(2).all(|w| (w[1] - w[0] - 1024.0 / 48_000.0).abs() < 1e-6), "continuous");
        keep_sample(&recorded.path);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A GIF has no pause switch, and asking it to pause does nothing.
    #[test]
    #[ignore = "records the real screen"]
    fn a_gif_cant_be_paused() {
        let dir = folder("gif-paused");
        let display = screen::display_under_pointer().unwrap();
        let source = Source::display(&display).unwrap();
        let area = Area { x: 0, y: 0, width: 320, height: 240 };
        let recording = start(&source, source.size(), Some(area), format(true, false, 30, false), &dir).unwrap();
        assert!(recording.pause_switch().is_none());
        recording.set_paused(true);
        assert!(!recording.paused());
        std::thread::sleep(Duration::from_millis(500));
        recording.stop().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A small area of a screen that's still (the lock screen, or a desktop nobody uses), where
    /// ScreenCaptureKit sends hardly any frames: the file has a frame a tick all the same.
    #[test]
    #[ignore = "records the real screen"]
    fn a_still_screen_is_recorded_at_the_frame_rate() {
        let dir = folder("still");
        let display = screen::display_under_pointer().unwrap();
        let area = Area { x: display.pixels.0 / 2 - 100, y: display.pixels.1 - 200, width: 200, height: 100 };
        let (recorded, written) = record(Some(area), format(false, false, 24, false), 3.0, &dir);
        check_mp4(&recorded.path, (200, 100), 24, 3.0, &written, false);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "records the real screen"]
    fn records_the_whole_display_at_60() {
        let dir = folder("sixty");
        let display = screen::display_under_pointer().unwrap();
        let moving = move_pointer();
        let (recorded, written) = record(None, format(false, false, 60, true), 3.0, &dir);
        drop(moving);
        let size = (display.pixels.0 & !1, display.pixels.1 & !1);
        let movie = Movie::open(&recorded.path).unwrap();
        assert_eq!((movie.width, movie.height), size);
        assert_eq!(movie.frames() as u64 + written.dropped, written.frames);
        eprintln!("60 fps at {size:?}: {} of {} frames dropped", written.dropped, written.frames);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The microphone (`RSNIP_MICROPHONE` names one; the default otherwise), with the Mac's sound
    /// if `mac`: one sound track, as long as the picture, with something in it. Needs the
    /// Microphone permission given already (see `mac::audio`'s `asks_for_the_microphone`).
    fn record_the_microphone(mac: bool) {
        if audio::microphone_permission() != audio::Permission::Allowed {
            return crate::testing::skipped(format!("the Microphone permission is {:?}", audio::microphone_permission()));
        }
        let dir = folder(if mac { "microphone-and-mac" } else { "microphone" });
        let microphone = Some(std::env::var("RSNIP_MICROPHONE").ok());
        let pinging = mac.then(ping);
        let (recorded, written) = record(None, Format { microphone, ..format(false, false, 30, mac) }, 5.0, &dir);
        drop(pinging);
        assert_eq!(recorded.note, None, "the microphone was used");
        let display = screen::display_under_pointer().unwrap();
        let movie = check_mp4(&recorded.path, (display.pixels.0 & !1, display.pixels.1 & !1), 30, 5.0, &written, true);
        let shown = movie.shown();
        let sound_end = shown[1].last().unwrap() + 1024.0 / encode::AUDIO_RATE as f64;
        assert!((sound_end - movie.duration().as_secs_f64()).abs() < 0.05, "sound to {sound_end}, picture {:?}", movie.duration());
        assert!(shown[1].windows(2).all(|w| (w[1] - w[0] - 1024.0 / 48_000.0).abs() < 1e-6), "continuous");
        let level = loudness(&recorded.path);
        eprintln!("loudest {level:.4}");
        assert!(level > 0.0005, "the room, at least, is heard: {level}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "records the real screen and the microphone"]
    fn records_the_microphone() {
        record_the_microphone(false);
    }

    #[test]
    #[ignore = "records the real screen and the microphone"]
    fn mixes_the_microphone_with_the_macs_sound() {
        record_the_microphone(true);
    }

    /// A microphone chosen in Settings that isn't connected: recorded without it, and the note says
    /// so. Nothing is opened, so it needs no permission.
    #[test]
    #[ignore = "records the real screen"]
    fn a_microphone_that_isnt_there_is_left_out() {
        let dir = folder("no-microphone");
        let (recorded, written) = record(None, Format { microphone: Some(Some("no-such-microphone".into())), ..format(false, false, 30, false) }, 2.0, &dir);
        assert_eq!(recorded.note.as_deref(), Some("The chosen microphone isn't connected, so it was recorded without one."));
        let display = screen::display_under_pointer().unwrap();
        check_mp4(&recorded.path, (display.pixels.0 & !1, display.pixels.1 & !1), 30, 2.0, &written, false);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The default microphone while macOS hasn't been asked for it (or refused it): recorded
    /// without it, with the note, and nothing is opened, so nothing prompts.
    #[test]
    #[ignore = "records the real screen"]
    fn a_microphone_not_allowed_is_left_out() {
        let note = match audio::microphone_permission() {
            audio::Permission::NotAsked => "macOS hasn't been asked to let RSnip use the microphone, so it was recorded without it.",
            audio::Permission::Refused => "macOS didn't let RSnip use the microphone, so it was recorded without it. Allow RSnip, or the app it was started from, under System Settings > Privacy & Security > Microphone.",
            other => return crate::testing::skipped(format!("the Microphone permission is {other:?}")),
        };
        if audio::microphones().is_empty() {
            return crate::testing::skipped("no microphone");
        }
        let dir = folder("microphone-not-allowed");
        let (recorded, _) = record(None, Format { microphone: Some(None), ..format(false, false, 30, true) }, 1.0, &dir);
        assert_eq!(recorded.note.as_deref(), Some(note));
        assert!(Movie::open(&recorded.path).unwrap().has_sound(), "the Mac's sound all the same");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// For measuring: `RSNIP_RECORD_SECONDS` (10) at `RSNIP_RECORD_FPS` (30) of all of the display,
    /// or of a 1920 × 1080 area if `RSNIP_RECORD_AREA` is set, with the pointer moving and the
    /// Mac's sound, saying how many frames were new and how many were dropped.
    #[test]
    #[ignore = "records the real screen, for measuring"]
    fn for_measuring() {
        let var = |name: &str, default: f64| std::env::var(name).ok().and_then(|s| s.parse().ok()).unwrap_or(default);
        let (seconds, fps) = (var("RSNIP_RECORD_SECONDS", 10.0), var("RSNIP_RECORD_FPS", 30.0) as u32);
        let area = std::env::var_os("RSNIP_RECORD_AREA").map(|_| Area { x: 0, y: 0, width: 1920, height: 1080 });
        let dir = folder("measuring");
        let moving = move_pointer();
        let (recorded, written) = record(area, format(false, false, fps, true), seconds, &dir);
        drop(moving);
        let movie = Movie::open(&recorded.path).unwrap();
        assert_eq!(movie.frames() as u64 + written.dropped, written.frames);
        eprintln!("{fps} fps at {} × {}: {} frames, {} new, {} dropped", movie.width, movie.height, written.frames, written.changed, written.dropped);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A minute (`RSNIP_RECORD_SECONDS` to say otherwise) with the pings, for drift: the sound as
    /// long as the picture at the end, and continuous.
    #[test]
    #[ignore = "records the real screen for a minute"]
    fn a_minute_stays_in_step() {
        let dir = folder("minute");
        let seconds: f64 = std::env::var("RSNIP_RECORD_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(60.0);
        let (pinging, moving) = (ping(), move_pointer());
        let area = Area { x: 0, y: 0, width: 1920, height: 1080 };
        let (recorded, written) = record(Some(area), format(false, false, 30, true), seconds, &dir);
        drop((pinging, moving));
        let movie = check_mp4(&recorded.path, (1920, 1080), 30, seconds, &written, true);
        let shown = movie.shown();
        let sound_end = shown[1].last().unwrap() + 1024.0 / encode::AUDIO_RATE as f64;
        let picture = movie.duration().as_secs_f64();
        eprintln!("picture {picture:.4} s, sound {sound_end:.4} s, {} sound frames", shown[1].len());
        assert!((sound_end - picture).abs() < 2.0 / 30.0, "within two frames");
        // AAC frames of 1024 samples follow on, none missing.
        assert!(shown[1].windows(2).all(|w| (w[1] - w[0] - 1024.0 / 48_000.0).abs() < 1e-6), "continuous");
        if seconds <= 6.0 {
            keep_sample(&recorded.path);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Copies `path` to the folder `RSNIP_SAMPLES` names, if it's set, for a person to look at.
    fn keep_sample(path: &Path) {
        if let Some(dir) = std::env::var_os("RSNIP_SAMPLES") {
            std::fs::copy(path, Path::new(&dir).join(path.file_name().unwrap())).unwrap();
        }
    }
}
