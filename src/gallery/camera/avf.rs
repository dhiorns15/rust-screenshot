//! The camera on macOS, through AVFoundation: the cameras `AVCaptureDeviceDiscoverySession`
//! finds (built in, plugged in, and an iPhone's Continuity Camera), and an `AVCaptureSession`'s
//! BGRA pictures, the middle square of each made `SIDE` pixels across as RGBA, once the Camera
//! permission is given. The session delivers them to a delegate on a dispatch queue of its own, so
//! nothing here needs an AppKit run loop; `capture` waits on the thread it's called on.

use std::ptr::NonNull;
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use eframe::egui::{Color32, ColorImage};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceDiscoverySession, AVCaptureDeviceFormat, AVCaptureDeviceInput, AVCaptureDevicePosition, AVCaptureDeviceType,
    AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeContinuityCamera, AVCaptureDeviceTypeExternal, AVCaptureDeviceWasDisconnectedNotification, AVCaptureOutput, AVCaptureSession,
    AVCaptureSessionErrorKey, AVCaptureSessionRuntimeErrorNotification, AVCaptureSessionWasInterruptedNotification, AVCaptureVideoDataOutput, AVCaptureVideoDataOutputSampleBufferDelegate, AVError,
    AVFoundationErrorDomain, AVMediaType, AVMediaTypeVideo,
};
use objc2_core_foundation::CFString;
use objc2_core_media::{CMClock, CMSampleBuffer, CMTime, CMTimeFlags, CMVideoFormatDescriptionGetDimensions};
use objc2_core_video::{
    kCVPixelBufferHeightKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelFormatType_32BGRA, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    CVPixelBufferIsPlanar, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNotification, NSNotificationCenter, NSNumber, NSString};

use super::{Sink, SIDE};
use crate::gallery::platform::SoundDevice;

/// How long the person has to answer macOS's question whether RSnip may use the camera.
const ASKING: Duration = Duration::from_secs(300);
/// How long a running camera may go without sending a picture before it's taken to have stopped
/// (the first one can take a second or two).
const STALLED: Duration = Duration::from_secs(10);
/// How often `show` looks for a failure while it waits for a picture.
const TICK: Duration = Duration::from_millis(100);
/// The slowest a camera's format may be and still be chosen for its size (see `smallest_big_enough`).
const MIN_RATE: f64 = 15.0;

/// Why the camera can't be used when the Camera permission was refused.
const REFUSED: &str = "macOS's privacy settings don't let RSnip use it: allow RSnip, or the app it was started from, under System Settings > Privacy & Security > Camera";
/// The same, when it's restricted on this Mac.
const RESTRICTED: &str = "it's restricted on this Mac (by Screen Time or a management profile): RSnip, or the app it was started from, has to be allowed under System Settings > Privacy & Security > Camera";
/// When there's no camera at all.
const NONE: &str = "no camera was found";
/// When the camera named isn't there, so the default one is shown (it's first in `cameras`).
const MISSING: &str = "The chosen camera isn't connected, so the first one was shown.";

/// The cameras there are, to choose from in Settings: the default one first. Listing them doesn't
/// ask for the permission.
pub fn cameras() -> Vec<SoundDevice> {
    devices().iter().map(|d| described(d)).collect()
}

/// A camera's id (which Settings keeps) and name.
fn described(device: &AVCaptureDevice) -> SoundDevice {
    // SAFETY: plain getters.
    unsafe { SoundDevice { id: device.uniqueID().to_string(), name: device.localizedName().to_string() } }
}

/// AVFoundation's media type for video.
fn video() -> &'static AVMediaType {
    // SAFETY: a constant AVFoundation always has.
    unsafe { AVMediaTypeVideo }.expect("AVFoundation has a video media type")
}

/// The cameras connected: built in, plugged in (and other apps' virtual ones) and Continuity
/// Camera, the default one first. (macOS 14's kinds; Desk View, a second view from an iPhone
/// pointing down at the desk, is left out.)
fn devices() -> Vec<Retained<AVCaptureDevice>> {
    // SAFETY: constants macOS 14 has, a media type the discovery session takes, and plain getters.
    unsafe {
        let kinds: [&AVCaptureDeviceType; 3] = [AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeExternal, AVCaptureDeviceTypeContinuityCamera];
        let found = AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(&NSArray::from_slice(&kinds), Some(video()), AVCaptureDevicePosition::Unspecified).devices();
        let mut devices: Vec<Retained<AVCaptureDevice>> = found.iter().collect();
        if let Some(default) = AVCaptureDevice::defaultDeviceWithMediaType(video()) {
            // Compared as Rust's strings: NSString's `isEqual:` on a Swift string answers in a type
            // objc2's checks don't expect.
            let id = default.uniqueID().to_string();
            devices.retain(|d| d.uniqueID().to_string() != id);
            devices.insert(0, default);
        }
        devices
    }
}

/// Which of the cameras `ids` (the default first) to show for `wanted`, and what to tell the user
/// if it isn't the one asked for.
fn choose(ids: &[String], wanted: Option<&str>) -> Result<(usize, Option<&'static str>), String> {
    if ids.is_empty() {
        return Err(NONE.into());
    }
    match wanted.map(|w| ids.iter().position(|id| id == w)) {
        Some(Some(at)) => Ok((at, None)),
        Some(None) => Ok((0, Some(MISSING))),
        None => Ok((0, None)),
    }
}

/// Whether macOS lets RSnip use the camera, asking the first time (macOS asks the person, and the
/// answer can take a while): why not, if it doesn't.
fn permission() -> Result<(), String> {
    // SAFETY: a plain query, for a media type it takes.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(video()) } {
        AVAuthorizationStatus::Authorized => Ok(()),
        AVAuthorizationStatus::NotDetermined => {
            let (tx, rx) = channel();
            let answered = RcBlock::new(move |allowed: Bool| {
                let _ = tx.send(allowed.as_bool());
            });
            // SAFETY: the handler takes what AVFoundation gives it, on a queue of its own.
            unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(video(), &answered) };
            match rx.recv_timeout(ASKING) {
                Ok(true) => Ok(()),
                Ok(false) => Err(REFUSED.into()),
                Err(_) => Err("macOS didn't say whether RSnip may use it".into()),
            }
        }
        status => Err(refused(status).into()),
    }
}

/// Why the camera can't be used, for a permission that isn't given.
fn refused(status: AVAuthorizationStatus) -> &'static str {
    if status == AVAuthorizationStatus::Restricted {
        RESTRICTED
    } else {
        REFUSED
    }
}

/// Why the camera can't be used, from AVFoundation's error, in a few words.
fn why(e: &NSError) -> String {
    // SAFETY: a constant AVFoundation has.
    let ours = unsafe { AVFoundationErrorDomain }.is_some_and(|domain| e.domain().to_string() == domain.to_string());
    match AVError(e.code()) {
        AVError::DeviceInUseByAnotherApplication | AVError::DeviceAlreadyUsedByAnotherSession if ours => "it's in use by another app".into(),
        AVError::DeviceWasDisconnected | AVError::DeviceNotConnected if ours => "it was disconnected".into(),
        AVError::ApplicationIsNotAuthorizedToUseDevice if ours => REFUSED.into(),
        _ => {
            let mut text = e.localizedDescription().to_string();
            if let Some(reason) = e.localizedFailureReason() {
                text = format!("{} ({})", text.trim().trim_end_matches('.'), reason.to_string().trim().trim_end_matches('.'));
            }
            lowered(text.trim().trim_end_matches('.'))
        }
    }
}

/// `text` with its first letter small, as the bubble's messages go on from "Couldn't use the camera:".
fn lowered(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_lowercase().chain(chars).collect())
}

/// A picture, and when the camera took it.
type Picture = (ColorImage, Instant);

/// What a `Frames` delegate holds: only this sender, which is `Send` and `Sync`, so the delegate may
/// be called on the capture queue's thread while `capture` waits on its own.
struct Ivars {
    /// To the thread in `capture`: a picture is dropped while it hasn't taken the two before.
    tx: SyncSender<Picture>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Frames` doesn't implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "RSnipCameraFrames"]
    #[ivars = Ivars]
    /// Takes the session's pictures on its dispatch queue, and sends them on as `Picture`s.
    struct Frames;

    unsafe impl NSObjectProtocol for Frames {}

    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for Frames {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn captured(&self, _output: &AVCaptureOutput, sample: &CMSampleBuffer, _connection: &AVCaptureConnection) {
            // SAFETY: the sample is valid for the call, and only read here; what's sent is a copy.
            let picture = unsafe { picture(sample) };
            if let Some(picture) = picture {
                // SAFETY: plain getters. The session stamps its pictures on the host's clock (its
                // synchronization clock, which a camera of its own may not use: see `taken`).
                let when = unsafe { taken(sample.presentation_time_stamp(), CMClock::host_time_clock().time()) }.unwrap_or_else(Instant::now);
                // Dropped if it's full (the bubble is behind) or nothing's waiting any more.
                let _ = self.ivars().tx.try_send((picture, when));
            }
        }
    }
);

impl Frames {
    fn new(tx: SyncSender<Picture>) -> Retained<Frames> {
        let this = Frames::alloc().set_ivars(Ivars { tx });
        // SAFETY: NSObject's plain init.
        unsafe { msg_send![super(this), init] }
    }
}

/// Seconds in a CMTime that has a numeric value.
fn seconds(t: CMTime) -> Option<f64> {
    let numeric = t.flags.contains(CMTimeFlags::Valid) && !t.flags.intersects(CMTimeFlags::ImpliedValueFlagsMask) && t.timescale > 0;
    numeric.then(|| t.value as f64 / t.timescale as f64)
}

/// When a picture stamped `at` was taken, when the clock it's stamped on says `now`. None for a
/// stamp that can't be right (more than a second old, or to come): a camera that stamps its own way.
fn taken(at: CMTime, now: CMTime) -> Option<Instant> {
    let age = seconds(now)? - seconds(at)?;
    (0.0..1.0).contains(&age).then(|| Instant::now() - Duration::from_secs_f64(age))
}

/// The middle square of the BGRA picture in `sample`, `SIDE` pixels across; none if it hasn't
/// a 32-bit BGRA one.
///
/// # Safety
/// `sample` is a valid sample buffer.
unsafe fn picture(sample: &CMSampleBuffer) -> Option<ColorImage> {
    let buffer = sample.image_buffer()?;
    if CVPixelBufferGetPixelFormatType(&buffer) != kCVPixelFormatType_32BGRA || CVPixelBufferIsPlanar(&buffer) || CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly) != 0 {
        return None;
    }
    let (width, height, stride) = (CVPixelBufferGetWidth(&buffer), CVPixelBufferGetHeight(&buffer), CVPixelBufferGetBytesPerRow(&buffer));
    let base = CVPixelBufferGetBaseAddress(&buffer) as *const u8;
    // SAFETY: locked, the buffer's rows are `stride` bytes apart, `height` of them, from `base`.
    let image = (!base.is_null() && stride >= width * 4).then(|| square(std::slice::from_raw_parts(base, stride * height), width, height, stride, SIDE));
    CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly);
    image
}

/// The square from the middle of a `width` × `height` BGRA picture (rows `stride` bytes apart),
/// as RGBA, `side` pixels across: each pixel the average of those it covers, so a bigger picture is
/// made smaller smoothly (a smaller one is made bigger by repeating its pixels).
fn square(bytes: &[u8], width: usize, height: usize, stride: usize, side: usize) -> ColorImage {
    let across = width.min(height);
    let (left, top) = ((width - across) / 2, (height - across) / 2);
    // For each pixel of the square, the picture's columns (and rows) it covers.
    let spans: Vec<(usize, usize)> = (0..side)
        .map(|o| {
            let from = o * across / side;
            (from, ((o + 1) * across / side).max(from + 1))
        })
        .collect();
    let mut pixels = Vec::with_capacity(side * side);
    for &(y0, y1) in &spans {
        // This row's rows of the picture, as far as the buffer has them.
        let rows: Vec<&[u8]> = (top + y0..top + y1).map(|y| bytes.get(y * stride..).map_or(&[][..], |rest| &rest[..rest.len().min(width * 4)])).collect();
        for &(x0, x1) in &spans {
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            for row in &rows {
                for x in left + x0..left + x1 {
                    if let Some(p) = row.get(x * 4..x * 4 + 3) {
                        // BGR.
                        (b, g, r) = (b + p[0] as u32, g + p[1] as u32, r + p[2] as u32);
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            pixels.push(Color32::from_rgb((r / n) as u8, (g / n) as u8, (b / n) as u8));
        }
    }
    ColorImage::new([side, side], pixels)
}

/// Of formats `(width, height, fastest frame rate)`, the smallest that's still big enough for the
/// bubble (`SIDE` both ways) at `MIN_RATE` or more: converting a bigger one takes more for nothing.
fn smallest_big_enough(formats: &[(u32, u32, f64)]) -> Option<usize> {
    let fits = |&(w, h, rate): &(u32, u32, f64)| w.min(h) as usize >= SIDE && rate >= MIN_RATE;
    formats.iter().enumerate().filter(|(_, f)| fits(f)).min_by_key(|(_, &(w, h, _))| w as u64 * h as u64).map(|(at, _)| at)
}

/// Has `device` send its smallest picture that's big enough (see `smallest_big_enough`), rather than
/// the session's default (often its biggest). It's left as it is if it can't be.
///
/// # Safety
/// `device` is in a session being configured.
unsafe fn smallest_format(device: &AVCaptureDevice) {
    let formats: Vec<Retained<AVCaptureDeviceFormat>> = device.formats().iter().collect();
    let sizes: Vec<(u32, u32, f64)> = formats
        .iter()
        .map(|f| {
            let size = CMVideoFormatDescriptionGetDimensions(&f.formatDescription());
            let rate = f.videoSupportedFrameRateRanges().iter().map(|r| r.maxFrameRate()).fold(0.0, f64::max);
            (size.width.max(0) as u32, size.height.max(0) as u32, rate)
        })
        .collect();
    if let Some(at) = smallest_big_enough(&sizes) {
        if device.lockForConfiguration().is_ok() {
            device.setActiveFormat(&formats[at]);
            device.unlockForConfiguration();
        }
    }
}

/// The smallest size with exactly the aspect of `width` × `height`, and no bigger, that's `SIDE` or
/// more both ways; as it is if there's none.
fn scaled(width: u32, height: u32) -> (u32, u32) {
    let gcd = |mut a: u32, mut b: u32| {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    };
    let g = gcd(width, height).max(1);
    let (w, h) = (width / g, height / g);
    let k = (SIDE as u32).div_ceil(w.min(h).max(1));
    if w * k <= width && h * k <= height {
        (w * k, h * k)
    } else {
        (width, height)
    }
}

/// The output's settings for BGRA pictures `width` × `height` pixels.
fn settings((width, height): (u32, u32)) -> Retained<NSDictionary<NSString, AnyObject>> {
    // SAFETY: CFStrings are toll-free bridged to NSStrings.
    let key = |key: &CFString| unsafe { &*(key as *const CFString as *const NSString) };
    // SAFETY: constants CoreVideo has.
    let keys = unsafe { [key(kCVPixelBufferPixelFormatTypeKey), key(kCVPixelBufferWidthKey), key(kCVPixelBufferHeightKey)] };
    let (format, width, height) = (NSNumber::new_u32(kCVPixelFormatType_32BGRA), NSNumber::new_u32(width), NSNumber::new_u32(height));
    NSDictionary::from_slices(&keys, &[format.as_ref() as &AnyObject, width.as_ref(), height.as_ref()])
}

/// Sends `device`'s pictures (the default camera's, if it's `None` or gone) to `sink` until
/// nothing's looking (`Ok`), or why it can't.
pub fn capture(device: Option<&str>, sink: &Sink) -> Result<(), String> {
    permission()?;
    let devices = devices();
    let ids: Vec<String> = devices.iter().map(|d| described(d).id).collect();
    let (at, note) = choose(&ids, device)?;
    if let Some(note) = note {
        sink.note(note);
    }
    // SAFETY: the session, its input and output, and the observers are made, used and let go of on
    // this thread; only the delegate and the observers' blocks run elsewhere, and they hold nothing
    // but a sender.
    unsafe { run(&devices[at], sink) }
}

/// A notification observer, removed when dropped.
struct Observer(Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl Drop for Observer {
    fn drop(&mut self) {
        // SAFETY: it was added to the default centre, which it's removed from once.
        unsafe { NSNotificationCenter::defaultCenter().removeObserver(self.0.as_ref()) };
    }
}

/// Sends `why(notification)` on `tx` when `name` is posted about `object`. The block runs on the
/// thread that posts it (there's no queue), holds only the sender, and never waits (the channel has
/// no limit), so it can't hold up AVFoundation, even while `run` is stopping the session.
///
/// # Safety
/// `name` is a notification name and `object` the object it's posted about.
unsafe fn observe(name: &NSString, object: &AnyObject, tx: &Sender<String>, why: fn(&NSNotification) -> String) -> Observer {
    let tx = tx.clone();
    let block = RcBlock::new(move |notification: NonNull<NSNotification>| {
        // SAFETY: valid for the call.
        let _ = tx.send(why(unsafe { notification.as_ref() }));
    });
    Observer(NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(Some(name), Some(object), None, &block))
}

/// Why a session stopped, from its runtime error notification.
fn runtime_error(notification: &NSNotification) -> String {
    // SAFETY: a constant AVFoundation has; the error is an NSError if it's there.
    let error = notification.userInfo().and_then(|info| info.objectForKey(unsafe { AVCaptureSessionErrorKey })).and_then(|e| e.downcast::<NSError>().ok());
    error.map_or_else(|| "it stopped".into(), |e| why(&e))
}

/// The session for `camera`, its pictures into `sink` until nothing's looking or it fails, and then
/// stopped, letting go of the camera (its light goes off).
///
/// # Safety
/// See `capture`.
unsafe fn run(camera: &AVCaptureDevice, sink: &Sink) -> Result<(), String> {
    let input = AVCaptureDeviceInput::deviceInputWithDevice_error(camera).map_err(|e| why(&e))?;
    let session = AVCaptureSession::new();
    let output = AVCaptureVideoDataOutput::new();
    let (pictures, taken) = sync_channel(2);
    let (failed, failures) = channel();
    let frames = Frames::new(pictures);
    // Serial, so pictures come in order, one at a time.
    let queue = DispatchQueue::new("io.github.dhiorns15.RSnip.camera", None);
    session.beginConfiguration();
    let configured = (|| {
        if !session.canAddInput(&input) {
            return Err("macOS couldn't open it".to_string());
        }
        session.addInput(&input);
        output.setAlwaysDiscardsLateVideoFrames(true);
        output.setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&*frames)), Some(&queue));
        if !session.canAddOutput(&output) {
            return Err("macOS couldn't take pictures from it".to_string());
        }
        session.addOutput(&output);
        // Once both are in the session, which would otherwise choose its own (its preset's).
        smallest_format(camera);
        // Made smaller by macOS (the output would otherwise send the preset's size, 1080p, whatever
        // the format), so there's less to do here.
        let active = CMVideoFormatDescriptionGetDimensions(&camera.activeFormat().formatDescription());
        output.setVideoSettings(Some(&settings(scaled(active.width.max(0) as u32, active.height.max(0) as u32))));
        // As the camera sees it: the bubble shows it mirrored itself.
        if let Some(connection) = output.connectionWithMediaType(video()) {
            if connection.isVideoMirroringSupported() {
                connection.setAutomaticallyAdjustsVideoMirroring(false);
                connection.setVideoMirrored(false);
            }
        }
        Ok(())
    })();
    session.commitConfiguration();
    let result = configured.and_then(|()| {
        let _observers = [
            observe(AVCaptureSessionRuntimeErrorNotification, &session, &failed, runtime_error),
            observe(AVCaptureSessionWasInterruptedNotification, &session, &failed, |_| "it was interrupted (another app may have taken it)".into()),
            observe(AVCaptureDeviceWasDisconnectedNotification, camera, &failed, |_| "it was disconnected".into()),
        ];
        session.startRunning();
        let shown = show(&taken, &failures, sink);
        session.stopRunning();
        shown
    });
    output.setSampleBufferDelegate_queue(None, None);
    // Any picture still being taken on the queue is done before its delegate goes.
    queue.exec_sync(|| {});
    drop(frames);
    result
}

/// Passes the pictures that come on `taken` to `sink` until nothing's looking (`Ok`), or why they
/// stopped: what comes on `failures`, or none for `STALLED`.
fn show(taken: &Receiver<Picture>, failures: &Receiver<String>, sink: &Sink) -> Result<(), String> {
    let mut last = Instant::now();
    loop {
        if let Ok(why) = failures.try_recv() {
            return Err(why);
        }
        match taken.recv_timeout(TICK) {
            Ok((image, when)) => {
                if !sink.picture_taken(image, when) {
                    return Ok(());
                }
                last = Instant::now();
            }
            Err(RecvTimeoutError::Timeout) if last.elapsed() < STALLED => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return Err("it stopped sending pictures".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Event;
    use super::*;

    /// A BGRA picture whose every pixel says where it is: blue x, green y; `pad` bytes after each row.
    fn picture(width: usize, height: usize, pad: usize) -> Vec<u8> {
        (0..height).flat_map(|y| (0..width).flat_map(move |x| [x as u8, y as u8, 200, 255]).chain(std::iter::repeat_n(7, pad))).collect()
    }

    #[test]
    fn takes_the_middle_square_as_rgba() {
        // 8 × 4: the middle 4 × 4 is x 2 to 5, as it is (not mirrored: the bubble does that).
        let wide = square(&picture(8, 4, 0), 8, 4, 32, 4);
        assert_eq!(wide.size, [4, 4]);
        assert_eq!(wide.pixels[0].to_array(), [200, 0, 2, 255], "red from the R, its y in green and x in blue");
        assert_eq!(wide.pixels[3].to_array(), [200, 0, 5, 255]);
        assert_eq!(wide.pixels[15].to_array(), [200, 3, 5, 255]);
        // 4 × 8: y 2 to 5.
        let tall = square(&picture(4, 8, 0), 4, 8, 16, 4);
        assert_eq!(tall.pixels[0].to_array(), [200, 2, 0, 255]);
        assert_eq!(tall.pixels[15].to_array(), [200, 5, 3, 255]);
        // Square, and rows with padding after them.
        let padded = square(&picture(4, 4, 12), 4, 4, 28, 4);
        assert_eq!(padded.pixels, square(&picture(4, 4, 0), 4, 4, 16, 4).pixels, "the padding isn't taken");
        assert_eq!(padded.pixels[5].to_array(), [200, 1, 1, 255]);
    }

    #[test]
    fn makes_it_side_pixels_across() {
        // 1280 × 720 (rows padded to 5184 bytes): the middle 720 square, x 280 on, to 480 by
        // averaging 1 or 2 pixels each way.
        let image = square(&picture(1280, 720, 64), 1280, 720, 1280 * 4 + 64, SIDE);
        assert_eq!(image.size, [SIDE, SIDE]);
        let [r, g, b, a] = image.pixels[0].to_array();
        assert_eq!((r, g, b, a), (200, 0, 24, 255), "x 280 (24, as a byte), y 0");
        let [_, g, b, _] = image.pixels[SIDE + 1].to_array();
        assert_eq!((g, b), (1, ((281 + 282) / 2 % 256) as u8), "x 281 and 282, y 1 and 2: {:?}", image.pixels[SIDE + 1]);
        // 640 × 480: exactly the middle 480, as it is.
        let exact = square(&picture(640, 480, 0), 640, 480, 640 * 4, SIDE);
        assert_eq!(exact.pixels[SIDE * 479 + 479].to_array(), [200, (479 % 256) as u8, ((80 + 479) % 256) as u8, 255]);
        // A small one is made bigger.
        let small = square(&picture(2, 2, 0), 2, 2, 8, 4);
        assert_eq!(small.pixels.iter().map(|p| p.b()).collect::<Vec<u8>>(), [0, 0, 1, 1].repeat(4), "x");
        assert_eq!(small.pixels.iter().map(|p| p.g()).collect::<Vec<u8>>(), [[0; 4], [0; 4], [1; 4], [1; 4]].concat(), "y");
        // A short buffer leaves black rather than reading past its end.
        let short = square(&picture(8, 4, 0)[..64], 8, 4, 32, 4);
        assert_eq!(short.pixels[15].to_array(), [0, 0, 0, 255]);
    }

    #[test]
    fn chooses_the_smallest_format_thats_big_enough() {
        let formats = [(1920, 1080, 30.0), (640, 480, 30.0), (1280, 720, 30.0), (320, 240, 30.0), (480, 480, 10.0)];
        assert_eq!(smallest_big_enough(&formats), Some(1));
        assert_eq!(smallest_big_enough(&formats[2..]), Some(0), "not too small, or too slow");
        assert_eq!(smallest_big_enough(&[(352, 288, 30.0)]), None);
        // What macOS is asked to make it: as small as it can be with the same shape.
        assert_eq!(scaled(1280, 720), (864, 486));
        assert_eq!(scaled(1920, 1440), (640, 480));
        assert_eq!(scaled(1552, 1552), (480, 480));
        assert_eq!(scaled(1760, 1328), (660, 498));
        assert_eq!(scaled(1081, 721), (1081, 721), "none smaller");
        assert_eq!(scaled(352, 288), (352, 288), "too small already");
    }

    #[test]
    fn a_picture_was_taken_when_the_camera_stamped_it() {
        let at = |seconds: f64| CMTime { value: (seconds * 1e9) as i64, timescale: 1_000_000_000, flags: CMTimeFlags::Valid, epoch: 0 };
        let when = taken(at(99.88), at(100.0)).expect("120 ms ago");
        assert!((115..=200).contains(&when.elapsed().as_millis()), "{:?}", when.elapsed());
        assert!(taken(at(100.01), at(100.0)).is_none(), "not to come");
        assert!(taken(at(98.0), at(100.0)).is_none(), "not 2 s ago");
        assert!(taken(CMTime { flags: CMTimeFlags::empty(), ..at(99.9) }, at(100.0)).is_none(), "no time");
    }

    #[test]
    fn chooses_the_camera_asked_for_or_else_the_default() {
        let ids = ["default".to_string(), "usb".to_string()];
        assert_eq!(choose(&ids, Some("usb")), Ok((1, None)));
        assert_eq!(choose(&ids, None), Ok((0, None)));
        assert_eq!(choose(&ids, Some("gone")), Ok((0, Some("The chosen camera isn't connected, so the first one was shown."))));
        assert_eq!(choose(&[], Some("gone")), Err("no camera was found".into()));
    }

    #[test]
    fn says_why_a_camera_cant_be_used() {
        assert_eq!(refused(AVAuthorizationStatus::Denied), "macOS's privacy settings don't let RSnip use it: allow RSnip, or the app it was started from, under System Settings > Privacy & Security > Camera");
        assert!(refused(AVAuthorizationStatus::Restricted).starts_with("it's restricted on this Mac"));
        assert!(refused(AVAuthorizationStatus::Restricted).ends_with("under System Settings > Privacy & Security > Camera"));
        let error = |code: AVError| NSError::new(code.0, unsafe { AVFoundationErrorDomain }.unwrap());
        assert_eq!(why(&error(AVError::DeviceInUseByAnotherApplication)), "it's in use by another app");
        assert_eq!(why(&error(AVError::DeviceWasDisconnected)), "it was disconnected");
        assert_eq!(why(&error(AVError::ApplicationIsNotAuthorizedToUseDevice)), REFUSED);
        assert_eq!(lowered("Cannot Record."), "cannot Record.");
    }

    #[test]
    fn passes_pictures_on_until_it_fails_or_nothings_looking() {
        let (pictures, taken) = sync_channel(2);
        let (failed, failures) = channel();
        let (tx, rx) = sync_channel(2);
        let sink = Sink { tx, ctx: None };
        // A picture, with when it was taken; then it's unplugged.
        let at = Instant::now() - Duration::from_millis(40);
        pictures.send((super::super::test_pattern(SIDE), at)).unwrap();
        let shown = std::thread::spawn(move || {
            let first = rx.recv().unwrap();
            failed.send("it was disconnected".to_string()).unwrap();
            (first, rx)
        });
        assert_eq!(show(&taken, &failures, &sink), Err("it was disconnected".into()));
        let (first, rx) = shown.join().unwrap();
        assert!(matches!(first, Event::Picture(image, when) if image.size == [SIDE, SIDE] && when == at), "with when it was taken");
        // Nothing's looking.
        drop(rx);
        pictures.send((super::super::test_pattern(SIDE), at)).unwrap();
        assert_eq!(show(&taken, &failures, &sink), Ok(()));
    }

    /// Whatever cameras this Mac has are listed with names and ids, once each (none, on CI's
    /// machines). Listing them doesn't ask for the permission.
    #[test]
    fn lists_the_cameras() {
        let cameras = cameras();
        for camera in &cameras {
            assert!(!camera.name.is_empty() && !camera.id.is_empty(), "{camera:?}");
            assert_eq!(cameras.iter().filter(|c| c.id == camera.id).count(), 1, "{cameras:?}");
        }
    }

    /// Asks for the camera (macOS asks the person the first time) and says what it answered.
    #[test]
    #[ignore = "uses the real camera"]
    fn may_use_the_camera() {
        assert_eq!(permission(), Ok(()));
    }

    /// This Mac's own camera is listed, first unless another is the default.
    #[test]
    #[ignore = "uses the real camera"]
    fn lists_the_built_in_camera() {
        let cameras = cameras();
        eprintln!("{cameras:?}");
        // SAFETY: plain getters.
        let built_in = devices().iter().any(|d| unsafe { d.deviceType().to_string() == AVCaptureDeviceTypeBuiltInWideAngleCamera.to_string() });
        assert!(built_in && !cameras[0].name.is_empty(), "{cameras:?}");
    }

    /// The first `count` events `capture` sends for `device` (and how old each picture was when it
    /// came), then nothing's looking, and what it returned.
    fn captured(device: Option<&str>, count: usize) -> (Vec<(Event, Duration)>, Result<(), String>) {
        let (tx, rx) = sync_channel(2);
        let device = device.map(String::from);
        let running = std::thread::spawn(move || capture(device.as_deref(), &Sink { tx, ctx: None }));
        let events = (0..count)
            .map(|_| match rx.recv_timeout(Duration::from_secs(20)).expect("something from the camera") {
                Event::Picture(image, taken) => (Event::Picture(image, taken), taken.elapsed()),
                other => (other, Duration::ZERO),
            })
            .collect();
        drop(rx);
        let started = Instant::now();
        let ended = running.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(3), "it stops soon once nothing's looking: {:?}", started.elapsed());
        (events, ended)
    }

    /// The camera's pictures, `SIDE` square, in order, taken moments ago, until nothing's looking;
    /// and of something (not one flat colour) once it's started. A camera that's just been switched
    /// on sends black pictures, then dim ones, while it sets its exposure, so the first `SETTLING`
    /// aren't asked to show anything (a dark room would fail this; it's for a lit one).
    #[test]
    #[ignore = "uses the real camera"]
    fn pictures_come_from_the_camera() {
        const SETTLING: usize = 10;
        let started = Instant::now();
        let (events, ended) = captured(None, 30);
        assert_eq!(ended, Ok(()), "it stops once nothing's looking");
        let (mut ages, mut ranges, mut before) = (Vec::new(), Vec::new(), started);
        for (at, (event, age)) in events.iter().enumerate() {
            let Event::Picture(image, taken) = event else { panic!("only pictures") };
            assert_eq!(image.size, [SIDE, SIDE]);
            assert!(*taken >= before, "taken after it started, each after the one before");
            assert!(*age < Duration::from_secs(1), "taken moments ago: {age:?}");
            before = *taken;
            let channels = image.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b()]);
            let range = (channels.clone().min().unwrap(), channels.max().unwrap());
            assert!(at < SETTLING || range.1 - range.0 > 24, "picture {at} isn't one flat colour: {range:?}");
            ages.push(age.as_millis());
            ranges.push(range);
        }
        eprintln!("30 pictures in {:?}; each this many ms old when it came: {ages:?}; darkest and brightest: {ranges:?}", started.elapsed());
    }

    /// A camera that isn't there: the default one, saying so.
    #[test]
    #[ignore = "uses the real camera"]
    fn a_camera_that_isnt_there_shows_the_default() {
        let (events, ended) = captured(Some("rsnip-no-such-camera"), 2);
        assert_eq!(ended, Ok(()));
        assert!(matches!(&events[0].0, Event::Note(note) if note == MISSING), "the note first");
        assert!(matches!(&events[1].0, Event::Picture(image, _) if image.size == [SIDE, SIDE]), "then pictures");
    }
}
