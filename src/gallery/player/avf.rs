//! Playing recordings on macOS through AVFoundation, from any thread and without a run loop. An
//! `AVAssetReader` decodes the picture to BGRA at the size it's shown at (the decoder scales it,
//! as Media Foundation's does on Windows), from the keyframe before where it's asked to start.
//! The sound is decoded by a reader of its own and played through `AVAudioEngine` from a moment
//! set ahead, so it starts in step with the picture. (`AVPlayer` would play the file itself, but
//! AVFoundation has it on the main thread only, which the library's decoders and the tests aren't
//! on.) WebMs, which RSnip records on Linux, AVFoundation can't read. QuickTime movies (macOS's
//! own screen recordings) it reads as it does MP4s, and it's also what says how long one is, how
//! big, and whether it has sound (`info`), where for an MP4 RSnip's own reader does.

use std::collections::VecDeque;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use eframe::egui::{Color32, ColorImage};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::AllocAnyThread;
use objc2_av_foundation::{AVAssetReader, AVAssetReaderStatus, AVAssetReaderTrackOutput, AVAssetTrack, AVMediaType, AVMediaTypeAudio, AVMediaTypeVideo, AVURLAsset};
use objc2_avf_audio::{
    AVAudioEngine, AVAudioFormat, AVAudioPCMBuffer, AVAudioPlayerNode, AVAudioTime, AVFormatIDKey, AVLinearPCMBitDepthKey, AVLinearPCMIsBigEndianKey, AVLinearPCMIsFloatKey, AVLinearPCMIsNonInterleaved,
    AVNumberOfChannelsKey, AVSampleRateKey,
};
use objc2_core_audio_types::kAudioFormatLinearPCM;
use objc2_core_foundation::CFString;
use objc2_core_media::{kCMTimePositiveInfinity, CMClock, CMSampleBuffer, CMTime, CMTimeFlags, CMTimeRange};
use objc2_core_video::{
    kCVPixelBufferHeightKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelFormatType_32BGRA, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString, NSURL};

use super::{fit, Frame, Info, Kind, Sink, Sound};
use crate::mp4::Movie;

/// Why a WebM doesn't play: AVFoundation has no decoder for them.
pub const WEBM: &str = "WebM recordings can't be played on macOS";

/// How long AVFoundation is given to open a file.
const OPENING: Duration = Duration::from_secs(10);

/// Decodes `path` from `from`, frames no bigger than `max`, into `sink`; why not, if it can't
/// (and what AVFoundation threw, if it did, rather than ending RSnip: see `caught`).
pub fn decode(path: &Path, from: Duration, max: (u32, u32), sink: &Sink) -> Result<(), String> {
    if Kind::of(path) == Some(Kind::WebM) {
        return Err(WEBM.into());
    }
    caught(|| unsafe { read(path, from, max, sink) }).map_err(|e| format!("Couldn't play it: {e}"))
}

/// What AVFoundation says of a QuickTime movie (see `Kind::Mov`): how long its picture lasts, its
/// size, and whether it has a sound track. Nothing is known of one it can't open.
pub fn info(path: &Path) -> Info {
    caught(|| unsafe { movie_info(path) }).unwrap_or_default()
}

unsafe fn movie_info(path: &Path) -> Result<Info, String> {
    let (asset, video) = open(path, AVMediaTypeVideo)?;
    let video = video.ok_or("it has no picture")?;
    let natural = video.naturalSize();
    let size = (natural.width.abs().round() as u32, natural.height.abs().round() as u32);
    // Where the picture ends, which is when the player stops (a sound track may go on longer).
    let range = video.timeRange();
    let duration = time(range.start).zip(time(range.duration)).map(|(start, length)| start + length);
    let sound = track(&asset, AVMediaTypeAudio)?.is_some();
    Ok(Info { duration: duration.filter(|d| !d.is_zero()), size: Some(size).filter(|&(w, h)| w > 0 && h > 0), sound })
}

unsafe fn read(path: &Path, from: Duration, max: (u32, u32), sink: &Sink) -> Result<(), String> {
    let (asset, video) = open(path, AVMediaTypeVideo)?;
    let video = video.ok_or("it has no picture")?;
    let natural = video.naturalSize();
    let (width, height) = fit((natural.width.round() as u32, natural.height.round() as u32), max);
    let output = picture_output(&video, (width, height));
    let reader = reader(&asset, &output, from)?;
    // The reader starts with the frame on screen at `from`, timed `from`. Were it to start with
    // ones before, each up to `from` is kept until the next shows it isn't the one on screen.
    let mut held: Option<(Duration, Retained<CMSampleBuffer>)> = None;
    let send = |at: Duration, sample: &CMSampleBuffer| match picture(sample) {
        Some(image) => sink.send(Frame { at, image }),
        None => true,
    };
    loop {
        if sink.stopped() {
            reader.cancelReading();
            return Ok(());
        }
        let Some(sample) = output.copyNextSampleBuffer() else { break };
        let Some(at) = time(sample.presentation_time_stamp()) else { continue };
        if sample.num_samples() == 0 {
            continue;
        }
        if at <= from {
            held = Some((at, sample));
            continue;
        }
        let sent = match held.take() {
            Some((then, before)) => send(then, &before) && send(at, &sample),
            None => send(at, &sample),
        };
        if !sent {
            reader.cancelReading();
            return Ok(());
        }
    }
    match reader.status() {
        AVAssetReaderStatus::Failed => Err(failure(&reader)),
        _ => {
            // Played from within its last frame, that frame is the one on screen.
            if let Some((at, sample)) = held {
                send(at, &sample);
            }
            Ok(())
        }
    }
}

/// What reads `video` as BGRA frames, scaled by the decoder to `width` × `height`.
unsafe fn picture_output(video: &AVAssetTrack, (width, height): (u32, u32)) -> Retained<AVAssetReaderTrackOutput> {
    let (format, w, h) = (NSNumber::new_u32(kCVPixelFormatType_32BGRA), NSNumber::new_u32(width), NSNumber::new_u32(height));
    let settings = dict(&[(cf(kCVPixelBufferPixelFormatTypeKey), any(&*format)), (cf(kCVPixelBufferWidthKey), any(&*w)), (cf(kCVPixelBufferHeightKey), any(&*h))]);
    let output = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(video, Some(&settings));
    // The decoder's own buffers, not copies: each is converted and let go before the next.
    output.setAlwaysCopiesSampleData(false);
    output
}

/// The file at `path`, and its first track of `kind` (video or sound) if it has one. An error if
/// AVFoundation can't open it.
unsafe fn open(path: &Path, kind: Option<&'static AVMediaType>) -> Result<(Retained<AVURLAsset>, Option<Retained<AVAssetTrack>>), String> {
    // AVFoundation says only that it "cannot open" a file that isn't there.
    std::fs::metadata(path).map_err(|e| e.to_string())?;
    let url = NSURL::from_file_path(path).ok_or_else(|| format!("{} isn't a file's path", path.display()))?;
    let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
    let track = track(&asset, kind)?;
    Ok((asset, track))
}

/// `asset`'s first track of `kind`, if it has one; an error if AVFoundation can't read it.
unsafe fn track(asset: &AVURLAsset, kind: Option<&'static AVMediaType>) -> Result<Option<Retained<AVAssetTrack>>, String> {
    let (tx, rx) = channel();
    let handler = RcBlock::new(move |tracks: *mut NSArray<AVAssetTrack>, error: *mut NSError| {
        let found = match (tracks.as_ref(), error.as_ref()) {
            (Some(tracks), _) => Ok(Anywhere(tracks.firstObject())),
            (None, e) => Err(e.map_or_else(|| "AVFoundation didn't say why".into(), describe)),
        };
        let _ = tx.send(found);
    });
    asset.loadTracksWithMediaType_completionHandler(key(kind), &handler);
    let track = rx.recv_timeout(OPENING).map_err(|_| "AVFoundation didn't open it".to_string())??;
    Ok(track.0)
}

/// An AVFoundation object handed over from the queue it was made on: they're safe to use from any
/// thread, one at a time.
struct Anywhere<T>(T);

unsafe impl<T> Send for Anywhere<T> {}

/// A reader of `asset` started on `output`, from the keyframe at or before `from`.
unsafe fn reader(asset: &AVURLAsset, output: &AVAssetReaderTrackOutput, from: Duration) -> Result<Retained<AVAssetReader>, String> {
    let reader = AVAssetReader::assetReaderWithAsset_error(asset).map_err(|e| describe(&e))?;
    if !reader.canAddOutput(output) {
        return Err("AVFoundation can't decode it".into());
    }
    reader.addOutput(output);
    if !from.is_zero() {
        reader.setTimeRange(CMTimeRange { start: CMTime::new(from.as_micros() as i64, 1_000_000), duration: kCMTimePositiveInfinity });
    }
    if !reader.startReading() {
        return Err(failure(&reader));
    }
    Ok(reader)
}

/// A time AVFoundation gives as a duration from the start; none if it isn't one.
fn time(t: CMTime) -> Option<Duration> {
    let numeric = t.flags.contains(CMTimeFlags::Valid) && !t.flags.intersects(CMTimeFlags::ImpliedValueFlagsMask) && t.timescale > 0;
    numeric.then(|| Duration::from_nanos((t.value.max(0) as i128 * 1_000_000_000 / t.timescale as i128) as u64))
}

/// A decoded BGRA frame as egui's; none if it has no picture.
unsafe fn picture(sample: &CMSampleBuffer) -> Option<ColorImage> {
    let buffer = sample.image_buffer()?;
    if CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly) != 0 {
        return None;
    }
    let (width, height, stride) = (CVPixelBufferGetWidth(&buffer), CVPixelBufferGetHeight(&buffer), CVPixelBufferGetBytesPerRow(&buffer));
    let base = CVPixelBufferGetBaseAddress(&buffer) as *const u8;
    let image = (!base.is_null()).then(|| {
        let mut pixels = Vec::with_capacity(width * height);
        for y in 0..height {
            let row = std::slice::from_raw_parts(base.add(y * stride), width * 4);
            pixels.extend(row.chunks_exact(4).map(|bgra| Color32::from_rgb(bgra[2], bgra[1], bgra[0])));
        }
        ColorImage::new([width, height], pixels)
    });
    CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly);
    image
}

/// Why a reader stopped.
unsafe fn failure(reader: &AVAssetReader) -> String {
    reader.error().map_or_else(|| "AVFoundation didn't say why".into(), |e| describe(&e))
}

/// Starts `path`'s sound playing from `from`, in step with a clock that's there at `due` (see
/// `StartSound`), on a thread of its own; none if it has no sound track.
pub fn sound(path: &Path, from: Duration, due: Instant) -> Option<Sound> {
    start(path, from, due).map(|(sound, _)| sound)
}

/// `sound`, and its thread.
fn start(path: &Path, from: Duration, due: Instant) -> Option<(Sound, std::thread::JoinHandle<()>)> {
    if !has_sound(path) {
        return None;
    }
    let (stop, ready, failed) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(None)));
    let (path, thread_stop, thread_ready, failing) = (path.to_owned(), stop.clone(), ready.clone(), failed.clone());
    let thread = std::thread::spawn(move || {
        if let Err(e) = caught(|| unsafe { play(&path, from, due, &thread_stop, &thread_ready) }) {
            *failing.lock().unwrap() = Some(format!("Couldn't play the sound: {e}"));
        }
        // Played or not, there's nothing more to wait for.
        thread_ready.store(true, Ordering::Relaxed);
    });
    Some((Sound::new(ready, Stop(stop)).failing(failed), thread))
}

/// Whether `path` has a sound track to play.
fn has_sound(path: &Path) -> bool {
    match Kind::of(path) {
        Some(Kind::Mp4) => Movie::open(path).is_ok_and(|m| m.has_sound()),
        // Asked of AVFoundation, as everything about a QuickTime movie is (see `info`).
        Some(Kind::Mov) => caught(|| unsafe { open(path, AVMediaTypeAudio) }).is_ok_and(|(_, track)| track.is_some()),
        // A WebM's sound can't be played here either (see `WEBM`): the picture says so.
        _ => false,
    }
}

/// What `work` came to, or what it threw: `AVAudioEngine` throws an Objective-C exception rather
/// than failing when the Mac's sound output isn't running ("player did not see an IO cycle") or has
/// a form it can't play to, and Rust ends the program when one reaches it. (The readers are said
/// to throw too, for settings a track can't be read with: the picture and what `info` asks are
/// caught as well, as any file can turn up in the library.) What `work` had made is dropped as the
/// exception passes.
fn caught<R>(work: impl FnOnce() -> Result<R, String>) -> Result<R, String> {
    match objc2::exception::catch(std::panic::AssertUnwindSafe(work)) {
        Ok(result) => result,
        Err(Some(thrown)) => Err(thrown.to_string()),
        Err(None) => Err("AVFoundation didn't say why".into()),
    }
}

/// Stops the sound's thread when dropped (which it notices within a few milliseconds).
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The sound as it's played: 48 kHz stereo, as RSnip records it (the reader converts others).
const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
/// How much sound is queued ahead of what's playing.
const AHEAD: Duration = Duration::from_millis(500);
/// How far ahead the sound is set to start, so it's queued and the output ready by then.
const LEAD: Duration = Duration::from_millis(40);
/// How often the queue is topped up.
const POLL: Duration = Duration::from_millis(10);

/// Frames of sound in `d`.
fn frames(d: Duration) -> i64 {
    (d.as_nanos() * RATE as u128 / 1_000_000_000) as i64
}

/// How long after it's set going the sound is heard: `LEAD`, and the output's latency (as
/// AVFoundation says it, in seconds; Bluetooth's is long), taken as no more than a second.
fn heard_after(latency: f64) -> Duration {
    LEAD + Duration::from_secs_f64(if latency.is_finite() { latency.clamp(0.0, 1.0) } else { 0.0 })
}

/// How many frames to leave out, so sound heard at `heard` is in step with a clock that's where
/// it starts at `due`: as many as it's late by, if it is.
fn late(heard: Instant, due: Instant) -> i64 {
    frames(heard.saturating_duration_since(due))
}

/// Decoded sound not yet queued to play, as interleaved samples, and where it's to start (in
/// frames, from the start of the file): what comes before that is left out.
struct Pending {
    samples: VecDeque<f32>,
    from: i64,
}

impl Pending {
    fn new(from: i64) -> Pending {
        Pending { samples: VecDeque::new(), from }
    }

    fn frames(&self) -> usize {
        self.samples.len() / CHANNELS
    }

    /// Adds a decoded piece starting at frame `at`; the part of it before where the sound starts
    /// isn't played.
    fn add(&mut self, at: i64, pcm: &[f32]) {
        let skip = (self.from - at).max(0) as usize * CHANNELS;
        self.samples.extend(pcm.iter().skip(skip));
    }

    /// Leaves out the next `n` frames: those pending, then what's not decoded yet, as it comes.
    fn skip(&mut self, n: i64) {
        let drop = (n.max(0) as usize).min(self.frames());
        self.samples.drain(..drop * CHANNELS);
        self.from += n.max(0);
    }

    /// Takes up to `n` frames, a channel each (as `AVAudioPCMBuffer` has them).
    fn take(&mut self, n: usize) -> [Vec<f32>; CHANNELS] {
        let n = n.min(self.frames());
        let taken: Vec<f32> = self.samples.drain(..n * CHANNELS).collect();
        std::array::from_fn(|c| taken.iter().skip(c).step_by(CHANNELS).copied().collect())
    }
}

/// Decodes the first sound track of `path` from `from` and plays it, until it ends or `stop` is
/// set; sets `ready` once it's playing. What's late for `due` is left out. Returns how much sound
/// was played.
pub(super) unsafe fn play(path: &Path, from: Duration, due: Instant, stop: &AtomicBool, ready: &AtomicBool) -> Result<Duration, String> {
    let (asset, track) = open(path, AVMediaTypeAudio)?;
    let track = track.ok_or("it has none")?;
    let output = sound_output(&track);
    let reader = reader(&asset, &output, from)?;
    let mut sound = Decoded { output, reader, pending: Pending::new(frames(from)), ended: false };

    let engine = AVAudioEngine::new();
    let node = AVAudioPlayerNode::new();
    engine.attachNode(&node);
    let format = AVAudioFormat::initStandardFormatWithSampleRate_channels(AVAudioFormat::alloc(), RATE as f64, CHANNELS as u32).ok_or("its format wasn't taken")?;
    engine.connect_to_format(&node, &engine.mainMixerNode(), Some(&format));
    engine.prepare();
    engine.startAndReturnError().map_err(|e| describe(&e))?;
    let playing = Playing { engine, node };

    sound.fill(frames(AHEAD))?;
    // It's heard a moment from now, once it has passed through the output (Bluetooth's takes a
    // while), leaving out what's late for `due` by then.
    let start = Instant::now() + heard_after(playing.node.outputPresentationLatency());
    let host = CMClock::convert_host_time_to_system_units(CMClock::host_time_clock().time()) + AVAudioTime::hostTimeForSeconds(LEAD.as_secs_f64());
    sound.pending.skip(late(start, due));
    sound.fill(frames(AHEAD))?;
    let mut queued = playing.queue(&format, &mut sound.pending)?;
    playing.node.playAtTime(Some(&AVAudioTime::timeWithHostTime(host)));
    while Instant::now() < start && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(1));
    }
    ready.store(true, Ordering::Relaxed);
    while !stop.load(Ordering::Relaxed) {
        let played = playing.played();
        if !sound.ended && queued - played < frames(AHEAD) {
            sound.fill(frames(AHEAD))?;
            queued += playing.queue(&format, &mut sound.pending)?;
        }
        if sound.ended && sound.pending.frames() == 0 && played >= queued {
            break;
        }
        std::thread::sleep(POLL);
    }
    let played = playing.played().min(queued);
    Ok(Duration::from_nanos((played as u128 * 1_000_000_000 / RATE as u128) as u64))
}

/// What reads a sound track as interleaved 32-bit float, at the rate and in the channels played.
unsafe fn sound_output(track: &AVAssetTrack) -> Retained<AVAssetReaderTrackOutput> {
    let (format_id, rate, channels, bits, yes, no) =
        (NSNumber::new_u32(kAudioFormatLinearPCM), NSNumber::new_f64(RATE as f64), NSNumber::new_usize(CHANNELS), NSNumber::new_u32(32), NSNumber::new_bool(true), NSNumber::new_bool(false));
    let settings = dict(&[
        (key(AVFormatIDKey), any(&*format_id)),
        (key(AVSampleRateKey), any(&*rate)),
        (key(AVNumberOfChannelsKey), any(&*channels)),
        (key(AVLinearPCMBitDepthKey), any(&*bits)),
        (key(AVLinearPCMIsFloatKey), any(&*yes)),
        (key(AVLinearPCMIsNonInterleaved), any(&*no)),
        (key(AVLinearPCMIsBigEndianKey), any(&*no)),
    ]);
    AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(track, Some(&settings))
}

/// A sound track being decoded, and what's decoded and not yet queued.
struct Decoded {
    output: Retained<AVAssetReaderTrackOutput>,
    reader: Retained<AVAssetReader>,
    pending: Pending,
    ended: bool,
}

impl Decoded {
    /// Decodes until `wanted` frames are pending, or the track ends.
    unsafe fn fill(&mut self, wanted: i64) -> Result<(), String> {
        while self.pending.frames() < wanted as usize && !self.ended {
            let Some(sample) = self.output.copyNextSampleBuffer() else {
                self.ended = true;
                if self.reader.status() == AVAssetReaderStatus::Failed {
                    return Err(failure(&self.reader));
                }
                break;
            };
            let (Some(at), Some(data)) = (time(sample.presentation_time_stamp()), sample.data_buffer()) else { continue };
            let len = data.data_length();
            let mut pcm = vec![0f32; len / 4];
            if len == 0 || data.copy_data_bytes(0, pcm.len() * 4, NonNull::new_unchecked(pcm.as_mut_ptr().cast())) != 0 {
                continue;
            }
            self.pending.add(frames(at), &pcm);
        }
        Ok(())
    }
}

/// The engine playing a sound, stopped when dropped.
struct Playing {
    engine: Retained<AVAudioEngine>,
    node: Retained<AVAudioPlayerNode>,
}

impl Playing {
    /// Queues all of `pending` to play, a tenth of a second a buffer; how many frames that was.
    unsafe fn queue(&self, format: &AVAudioFormat, pending: &mut Pending) -> Result<i64, String> {
        let mut queued = 0;
        while pending.frames() > 0 {
            let channels = pending.take(RATE as usize / 10);
            let n = channels[0].len();
            let buffer = AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(AVAudioPCMBuffer::alloc(), format, n as u32).ok_or("no memory for it")?;
            let data = buffer.floatChannelData();
            for (c, samples) in channels.iter().enumerate() {
                std::slice::from_raw_parts_mut((*data.add(c)).as_ptr(), n).copy_from_slice(samples);
            }
            buffer.setFrameLength(n as u32);
            self.node.scheduleBuffer_completionHandler(&buffer, std::ptr::null_mut());
            queued += n as i64;
        }
        Ok(queued)
    }

    /// How many frames have played since it started.
    unsafe fn played(&self) -> i64 {
        let Some(now) = self.node.lastRenderTime() else { return 0 };
        match self.node.playerTimeForNodeTime(&now) {
            Some(t) if t.isSampleTimeValid() => t.sampleTime().max(0),
            _ => 0,
        }
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        unsafe {
            self.node.stop();
            self.engine.stop();
        }
    }
}

/// An NSError as people read it: what failed, and why if it says.
fn describe(e: &NSError) -> String {
    let mut text = e.localizedDescription().to_string();
    let underlying = e.userInfo().objectForKey(unsafe { objc2_foundation::NSUnderlyingErrorKey }).and_then(|u| u.downcast::<NSError>().ok());
    match (e.localizedFailureReason(), underlying) {
        (Some(reason), _) => text += &format!(" ({reason})"),
        (None, Some(u)) => text += &format!(" ({}, {} {})", u.localizedDescription(), u.domain(), u.code()),
        _ => text += &format!(" ({} {})", e.domain(), e.code()),
    }
    text
}

/// One of AVFoundation's constant strings (only missing from a framework too old to run RSnip).
fn key(k: Option<&'static NSString>) -> &'static NSString {
    k.expect("AVFoundation's constants are there")
}

/// One of CoreVideo's constant strings, which are the same objects as NSStrings.
fn cf(s: &'static CFString) -> &'static NSString {
    unsafe { &*(s as *const CFString as *const NSString) }
}

fn any<T: AsRef<AnyObject> + ?Sized>(o: &T) -> &AnyObject {
    o.as_ref()
}

fn dict(entries: &[(&NSString, &AnyObject)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let (keys, values): (Vec<&NSString>, Vec<&AnyObject>) = entries.iter().copied().unzip();
    NSDictionary::from_slices(&keys, &values)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc::sync_channel;

    use super::super::{decode as start, first_frame, MAX_SIZE};
    use super::*;
    use crate::mac::encode::tests::{write, write_beeping};

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rsnip-avf-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// All the frames of `path` from `from`, no bigger than `max`, as the player gets them; and
    /// why it stopped early, if it did. Each frame within a minute, so a decoder that hangs fails
    /// the test rather than holding it up.
    fn decoded(path: &Path, from: Duration, max: (u32, u32)) -> (Vec<Frame>, Option<String>) {
        let decoding = start(path, from, max, None);
        let frames = std::iter::from_fn(|| decoding.frames.recv_timeout(Duration::from_secs(60)).ok()).collect();
        let failed = decoding.failed.lock().unwrap().clone();
        (frames, failed)
    }

    /// Which frame of the encoder's test video (see `encode::tests::write`) a picture is, by the
    /// colour of its middle: its green goes up 8 a frame and its blue down 5 (each going round).
    fn which(image: &ColorImage) -> u32 {
        let p = image.pixels[image.size[0] * (image.size[1] / 2) + image.size[0] / 2];
        let off = |i: u32| (p.g() as i32 - (i * 8) as u8 as i32).abs() + (p.b() as i32 - (255 - (i * 5) as u8) as i32).abs();
        (0..120).min_by_key(|&i| off(i)).unwrap()
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Every frame, in order, at its size and time; H.264 and HEVC.
    #[test]
    fn plays_every_frame_in_order() {
        let dir = dir("order");
        for hevc in [false, true] {
            let path = dir.join(if hevc { "HEVC.mp4" } else { "H264.mp4" });
            write(&path, (320, 240), 30, 1, hevc, false).unwrap();
            let (frames, failed) = decoded(&path, Duration::ZERO, MAX_SIZE);
            assert_eq!((frames.len(), failed), (30, None), "hevc {hevc}");
            for (i, frame) in frames.iter().enumerate() {
                assert_eq!(frame.image.size, [320, 240]);
                assert!(frame.at.abs_diff(Duration::from_nanos(i as u64 * 1_000_000_000 / 30)) < ms(1), "frame {i} at {:?}", frame.at);
                assert_eq!(which(&frame.image), i as u32, "hevc {hevc}: frame {i}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Played from part way, the first frame is the one on screen then, and the rest follow it.
    #[test]
    fn starts_with_the_frame_on_screen() {
        let dir = dir("from");
        let path = dir.join("Recording.mp4");
        write(&path, (320, 240), 30, 1, false, false).unwrap();
        // From a frame's start, just after it, just before the next, and the last frame.
        for (from, first) in [(500, 15), (510, 15), (530, 15), (990, 29)] {
            let (frames, failed) = decoded(&path, ms(from), MAX_SIZE);
            assert_eq!((frames.len(), failed), (30 - first as usize, None), "from {from} ms");
            assert_eq!(which(&frames[0].image), first, "from {from} ms");
            assert!(frames[0].at.abs_diff(ms(from)) < ms(34), "from {from} ms: the first at {:?}", frames[0].at);
            assert!(frames.windows(2).all(|w| w[1].at > w[0].at && which(&w[1].image) == which(&w[0].image) + 1), "from {from} ms: in order");
        }
        // From its end there's nothing more, which isn't a failure (as on Windows).
        for from in [1000, 1100] {
            let (frames, failed) = decoded(&path, ms(from), MAX_SIZE);
            assert!(frames.is_empty() && failed.is_none(), "from {from} ms: {} frames, {failed:?}", frames.len());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// From after the first keyframe, decoding starts at the keyframe before (one a second).
    #[test]
    fn starts_after_a_keyframe() {
        let dir = dir("keyframe");
        let path = dir.join("Recording.mp4");
        write(&path, (320, 240), 30, 2, false, false).unwrap();
        for (from, first) in [(1000, 30), (1500, 45), (1990, 59)] {
            let (frames, failed) = decoded(&path, ms(from), MAX_SIZE);
            assert_eq!((frames.len(), failed), (60 - first as usize, None), "from {from} ms");
            assert_eq!(which(&frames[0].image), first, "from {from} ms");
            assert!(frames[0].at.abs_diff(ms(from)) < ms(34), "from {from} ms: the first at {:?}", frames[0].at);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Frames are fitted into the size asked for, keeping their shape, in even sizes: tall, wide
    /// and odd ones, and the thumbnails.
    #[test]
    fn fits_frames_into_the_size_asked_for() {
        let dir = dir("fit");
        for ((width, height), max, size) in [((240, 640), (320, 240), [90, 240]), ((640, 240), (320, 240), [320, 120]), ((65, 49), (33, 33), [32, 24]), ((640, 480), MAX_SIZE, [640, 480])] {
            let path = dir.join(format!("{width}x{height}.mp4"));
            write(&path, (width, height), 30, 1, false, false).unwrap();
            let (frames, failed) = decoded(&path, Duration::ZERO, max);
            assert_eq!((frames.len(), failed), (30, None), "{width} × {height}");
            assert!(frames.iter().all(|f| f.image.size == size), "{width} × {height} in {max:?}: {:?}", frames[0].image.size);
            let thumb = first_frame(&path, max).expect("a thumbnail");
            assert_eq!((thumb.size, which(&thumb)), (size, 0));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Told to stop while it's held up sending a frame (as when the player is paused), the
    /// decoder stops.
    #[test]
    fn stops_when_told() {
        let dir = dir("stop");
        let path = dir.join("Recording.mp4");
        write(&path, (320, 240), 30, 2, false, false).unwrap();
        let (tx, frames) = sync_channel(4);
        let sink = Sink { tx, failed: Arc::default(), stop: Arc::default(), ctx: None };
        let stop = sink.stop.clone();
        let thread = std::thread::spawn(move || decode(&path, Duration::ZERO, MAX_SIZE, &sink));
        frames.recv_timeout(Duration::from_secs(60)).expect("a frame");
        std::thread::sleep(ms(200));
        stop.store(true, Ordering::Relaxed);
        // One more is taken, which lets it go on to notice.
        let _ = frames.recv_timeout(Duration::from_secs(1));
        let begun = Instant::now();
        while !thread.is_finished() && begun.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(ms(10));
        }
        assert!(thread.is_finished(), "it stopped");
        assert_eq!(thread.join().unwrap(), Ok(()));
        assert!(frames.try_iter().count() <= 4, "and sent nothing more");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that isn't there, is cut short or isn't a video says why it can't be played, and has
    /// no thumbnail; a WebM says it's one.
    #[test]
    fn says_why_a_file_cant_be_played() {
        let dir = dir("broken");
        let whole = dir.join("Whole.mp4");
        write(&whole, (320, 240), 30, 1, false, false).unwrap();
        let bytes = std::fs::read(&whole).unwrap();
        let cut = dir.join("Cut short.mp4");
        std::fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
        let text = dir.join("Text.mp4");
        std::fs::write(&text, "not a video").unwrap();
        let webm = dir.join("Recording.webm");
        std::fs::write(&webm, b"\x1a\x45\xdf\xa3 not really").unwrap();
        for path in [dir.join("Missing.mp4"), cut, text] {
            let (frames, failed) = decoded(&path, Duration::ZERO, MAX_SIZE);
            let failed = failed.unwrap_or_default();
            assert!(frames.is_empty() && failed.starts_with("Couldn't play it: ") && failed.len() > 25, "{}: {failed}", path.display());
            assert!(first_frame(&path, (320, 240)).is_none());
            assert!(sound(&path, Duration::ZERO, Instant::now()).is_none());
        }
        let (frames, failed) = decoded(&webm, Duration::ZERO, MAX_SIZE);
        assert!(frames.is_empty() && failed.as_deref() == Some(WEBM), "{failed:?}");
        assert!(first_frame(&webm, (320, 240)).is_none());
        assert!(sound(&webm, Duration::ZERO, Instant::now()).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A recording's sound starts (or says why it can't), and its thread stops when it's dropped;
    /// one without sound has none to play. How much plays, and when, is for
    /// `plays_the_sound_in_real_time`, which needs a quiet machine.
    #[test]
    fn plays_the_sound() {
        let dir = dir("sound");
        let (path, silent) = (dir.join("Sound.mp4"), dir.join("Silent.mp4"));
        write(&path, (64, 48), 30, 3, false, true).unwrap();
        write(&silent, (64, 48), 30, 1, false, false).unwrap();
        assert!(sound(&silent, Duration::ZERO, Instant::now()).is_none());

        // Ready once it plays, or has given up: there may be no sound device here.
        let (playing, thread) = super::start(&path, Duration::ZERO, Instant::now() + ms(200)).expect("it has sound");
        let begun = Instant::now();
        while !playing.ready() && begun.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(ms(5));
        }
        assert!(playing.ready(), "it started or failed within a minute");
        let failed = playing.failed();
        // Dropped while it has seconds left to play, it stops.
        drop(playing);
        let begun = Instant::now();
        while !thread.is_finished() && begun.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(ms(10));
        }
        assert!(thread.is_finished(), "its thread stopped");
        if let Some(why) = failed {
            crate::testing::skipped(why);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What AVFoundation throws is why the sound can't be played, not the end of RSnip.
    #[test]
    fn what_the_sound_throws_is_said_not_fatal() {
        assert_eq!(caught(|| Ok(5)), Ok(5));
        assert_eq!(caught(|| Err::<(), _>("it has none".to_owned())), Err("it has none".to_owned()));
        // As `AVAudioPlayerNode` does when the output isn't running: an NSException.
        let thrown = caught(|| {
            let none = NSArray::<NSString>::new();
            Ok(none.objectAtIndex(3).len())
        });
        let why = thrown.expect_err("there's no fourth of none");
        assert!(why.contains("beyond bounds"), "{why}");
    }

    /// How the sound is kept in step, without playing it: what's left out when it's late and
    /// before where it starts, its latency, and how it's split into channels.
    #[test]
    fn keeps_the_sound_in_step() {
        assert_eq!(frames(Duration::from_secs(1)), 48_000);
        assert_eq!(frames(ms(250)), 12_000);
        let now = Instant::now();
        assert_eq!(late(now, now + ms(100)), 0, "early, nothing is left out");
        assert_eq!(late(now + ms(500), now), 24_000, "half a second late, half a second is");
        assert_eq!(heard_after(0.0), LEAD);
        assert_eq!(heard_after(0.25), LEAD + ms(250), "Bluetooth's latency is waited for");
        assert_eq!(heard_after(5.0), LEAD + Duration::from_secs(1));
        assert_eq!((heard_after(-1.0), heard_after(f64::NAN)), (LEAD, LEAD));

        // Starting at frame 100: a piece from 90 loses its first 10 frames, one from 110 none.
        let piece = |n: usize| (0..n * CHANNELS).map(|i| i as f32).collect::<Vec<_>>();
        let mut pending = Pending::new(100);
        pending.add(90, &piece(20));
        assert_eq!(pending.frames(), 10);
        assert_eq!(pending.samples[0], 20.0, "frame 10 of it on");
        pending.add(110, &piece(5));
        assert_eq!(pending.frames(), 15);
        // Late by 12 frames: 12 of the 15 pending go.
        pending.skip(12);
        assert_eq!((pending.frames(), pending.from), (3, 112));
        let mut pending = Pending::new(0);
        pending.skip(12);
        pending.add(10, &piece(4));
        assert_eq!(pending.frames(), 2, "late for sound not decoded yet, it's left out as it comes");
        pending.skip(-5);
        assert_eq!(pending.frames(), 2);

        // Taken a channel each, at most as many as asked for.
        let mut pending = Pending::new(0);
        pending.add(0, &[1.0, -1.0, 2.0, -2.0, 3.0, -3.0]);
        assert_eq!(pending.take(2), [vec![1.0, 2.0], vec![-1.0, -2.0]]);
        assert_eq!(pending.take(5), [vec![3.0], vec![-3.0]]);
        assert_eq!(pending.frames(), 0);
    }

    /// A recording's sound plays from where it's asked to, for as long as it's let, and stops when
    /// told to or at its end, through this Mac's speakers: run by hand on a quiet machine.
    #[test]
    #[ignore = "plays through the real speakers in real time"]
    fn plays_the_sound_in_real_time() {
        let dir = dir("real-time");
        let path = dir.join("Sound.mp4");
        write(&path, (64, 48), 30, 3, false, true).unwrap();

        // Plays from `from` until `stop` is set after `wait`, or the sound ends first; how much was
        // played, and how long after it began playing that was.
        let play = |from: Duration, wait: Duration, due: Instant| {
            let (stop, ready) = (AtomicBool::new(false), AtomicBool::new(false));
            std::thread::scope(|s| {
                let thread = s.spawn(|| unsafe { play(&path, from, due, &stop, &ready) });
                let begun = Instant::now();
                while !ready.load(Ordering::Relaxed) && begun.elapsed() < Duration::from_secs(10) {
                    std::thread::sleep(ms(2));
                }
                let began = Instant::now();
                while began.elapsed() < wait && !thread.is_finished() {
                    std::thread::sleep(ms(5));
                }
                stop.store(true, Ordering::Relaxed);
                let played = thread.join().unwrap().expect("plays");
                (played, began.elapsed())
            })
        };
        let soon = || Instant::now() + Duration::from_secs(5);
        // With other builds and tests running, the output can go hungry for a moment and the sound
        // fall behind; so each check gets a few goes before it fails.
        let in_time = |check: &dyn Fn() -> Result<(), String>| {
            let mut last = Ok(());
            for _ in 0..3 {
                last = check();
                if last.is_ok() {
                    return;
                }
            }
            panic!("{}", last.unwrap_err());
        };
        let within = |played: Duration, expected: Duration, tolerance: u64, elapsed: Duration, limit: Duration| {
            (played.abs_diff(expected) < ms(tolerance) && elapsed < limit).then_some(()).ok_or_else(|| format!("{played:?} played in {elapsed:?}"))
        };
        // Stopped after 0.3 s, it has played about that.
        in_time(&|| {
            let (played, elapsed) = play(Duration::ZERO, ms(300), soon());
            within(played, elapsed, 100, elapsed, Duration::from_secs(2)).and_then(|()| (played > ms(200)).then_some(()).ok_or_else(|| format!("only {played:?} played")))
        });
        // 0.5 s from the end, it plays that and stops on its own.
        in_time(&|| {
            let (played, elapsed) = play(ms(2500), Duration::from_secs(5), soon());
            within(played, ms(500), 100, elapsed, Duration::from_secs(2))
        });
        // Due 2 s ago, it leaves out the 2 s it's late for and plays the last second.
        in_time(&|| {
            let (played, elapsed) = play(Duration::ZERO, Duration::from_secs(5), Instant::now() - Duration::from_secs(2));
            within(played, Duration::from_secs(1), 150, elapsed, Duration::from_secs(3))
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Opened in the library's player, an MP4 shows its first frame, plays on from it and seeks.
    #[test]
    fn plays_in_the_library() {
        use super::super::Player;
        use eframe::egui;
        let dir = dir("library");
        let path = dir.join("Recording.mp4");
        write(&path, (320, 240), 30, 2, false, true).unwrap();
        let mut player = Player::open(&path, &super::super::super::env::Env::sandbox(dir.clone())).unwrap();
        let ctx = egui::Context::default();
        let frame = |player: &mut Player| {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                player.ui(ui);
            });
            // Nothing draws it.
            output.textures_delta.clear();
        };
        let until = |player: &mut Player, done: &dyn Fn(&Player) -> bool| {
            let begun = Instant::now();
            while !done(player) && begun.elapsed() < Duration::from_secs(30) {
                frame(player);
                std::thread::sleep(ms(10));
            }
        };
        assert!(player.info.sound && player.info.duration.is_some());
        until(&mut player, &|p| p.showing() || p.error.is_some());
        assert!(player.showing() && player.error.is_none(), "{:?}", player.error);
        player.play();
        until(&mut player, &|p| p.position() >= ms(500));
        // (On a slow machine it may have got to the end already.)
        assert!(player.position() >= ms(500) && player.error.is_none(), "{:?} {:?}", player.position(), player.error);
        player.seek(Duration::from_millis(1500));
        until(&mut player, &|p| !p.playing());
        assert_eq!((player.position(), &player.error), (player.info.duration.unwrap(), &None), "plays to the end");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// How fast frames of a screen's size decode at the sizes the player and the thumbnails ask
    /// for: run with `cargo test --release decoding_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn decoding_speed() {
        let dir = dir("speed");
        for (width, height) in [(1920, 1080), (3274, 2048)] {
            let path = dir.join(format!("{width}x{height}.mp4"));
            write(&path, (width, height), 60, 4, false, false).unwrap();
            for max in [MAX_SIZE, (320, 180)] {
                let begun = Instant::now();
                let (frames, failed) = decoded(&path, Duration::ZERO, max);
                assert_eq!(failed, None);
                let fps = frames.len() as f64 / begun.elapsed().as_secs_f64();
                println!("{width} × {height} to {:?}: {} frames, {fps:.0} a second", frames[0].image.size, frames.len());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When each beep starts in `path`'s sound (see `encode::tests::write_beeping`), as
    /// AVFoundation decodes it.
    fn beeps(path: &Path) -> Vec<Duration> {
        unsafe {
            let (asset, track) = open(path, AVMediaTypeAudio).unwrap();
            let output = sound_output(&track.expect("it has sound"));
            let reader = reader(&asset, &output, Duration::ZERO).unwrap();
            let (mut onsets, mut last_loud) = (Vec::new(), i64::MIN / 2);
            while let Some(sample) = output.copyNextSampleBuffer() {
                let (Some(at), Some(data)) = (time(sample.presentation_time_stamp()), sample.data_buffer()) else { continue };
                let mut pcm = vec![0f32; data.data_length() / 4];
                if pcm.is_empty() || data.copy_data_bytes(0, pcm.len() * 4, NonNull::new_unchecked(pcm.as_mut_ptr().cast())) != 0 {
                    continue;
                }
                for (n, frame) in pcm.chunks_exact(CHANNELS).enumerate() {
                    let t = frames(at) + n as i64;
                    if frame[0].abs() > 0.1 {
                        if t - last_loud > frames(ms(100)) {
                            onsets.push(t);
                        }
                        last_loud = t;
                    }
                }
            }
            assert_ne!(reader.status(), AVAssetReaderStatus::Failed, "{}", failure(&reader));
            onsets.into_iter().map(|t| Duration::from_nanos((t as u128 * 1_000_000_000 / RATE as u128) as u64)).collect()
        }
    }

    /// Which frames a screen recording made by `write_beeping` has none for: as macOS's own, there
    /// are gaps while the screen is still (every seventh frame here, but those on the half second).
    fn still(i: u32) -> bool {
        i % 7 == 3 && !i.is_multiple_of(15)
    }

    /// When frame `i` of a 30-frames-a-second test video is shown.
    fn at(i: u32) -> Duration {
        Duration::from_nanos(i as u64 * 1_000_000_000 / 30)
    }

    /// A QuickTime movie, as macOS's own screen recordings are, plays as an MP4 does: every frame
    /// in order at its size and time, in H.264 and HEVC, with sound and without, and with the gaps
    /// macOS leaves while the screen is still; from part way, from the keyframe before. What
    /// AVFoundation says of it is what the player shows: its length, size, and whether it has
    /// sound to play.
    #[test]
    fn plays_quicktime_movies() {
        let dir = dir("mov");
        for hevc in [false, true].into_iter().filter(|&hevc| !hevc || crate::mac::encode::hevc_available()) {
            for sound in [false, true] {
                let path = dir.join(format!("Screen Recording hevc {hevc} sound {sound}.mov"));
                write(&path, (320, 240), 30, 2, hevc, sound).unwrap();
                assert_eq!(&std::fs::read(&path).unwrap()[4..12], b"ftypqt  ", "a QuickTime movie");
                let (frames, failed) = decoded(&path, Duration::ZERO, MAX_SIZE);
                assert_eq!((frames.len(), failed), (60, None), "{}", path.display());
                for (i, frame) in (0..).zip(&frames) {
                    assert_eq!((frame.image.size, which(&frame.image)), ([320, 240], i), "{}", path.display());
                    assert!(frame.at.abs_diff(at(i)) < ms(1), "frame {i} at {:?}", frame.at);
                }
                let info = info(&path);
                assert_eq!((info.size, info.sound, has_sound(&path)), (Some((320, 240)), sound, sound), "{}", path.display());
                assert!(info.duration.is_some_and(|d| d.abs_diff(Duration::from_secs(2)) < ms(1)), "{:?}", info.duration);
                assert_eq!(super::super::info(&path), info, "the player asks AVFoundation");
            }
        }

        let path = dir.join("Screen Recording still.mov");
        write_beeping(&path, (320, 240), 30, 2, false, still).unwrap();
        let (frames, failed) = decoded(&path, Duration::ZERO, MAX_SIZE);
        let shown: Vec<u32> = (0..60).filter(|&i| i == 0 || i == 59 || !still(i)).collect();
        assert_eq!(failed, None);
        assert_eq!(frames.iter().map(|f| which(&f.image)).collect::<Vec<_>>(), shown);
        assert!(frames.iter().zip(&shown).all(|(f, &i)| f.at.abs_diff(at(i)) < ms(1)), "each at its time");
        let info = info(&path);
        assert!(info.sound && info.duration.is_some_and(|d| d.abs_diff(Duration::from_secs(2)) < ms(1)), "{info:?}");
        // At 1.75 s the screen was still (frame 52 is left out): frame 51 is on screen, decoded
        // from the keyframe at 1 s.
        let (frames, failed) = decoded(&path, ms(1750), MAX_SIZE);
        assert_eq!(failed, None);
        assert_eq!(frames.iter().map(|f| which(&f.image)).collect::<Vec<_>>(), shown[shown.iter().position(|&i| i == 51).unwrap()..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `.mov` with junk inside, one cut short (its index is written last, so it has none) and one
    /// that isn't there say why they can't be played and have no thumbnail, length or sound; one
    /// in a codec AVFoundation has no decoder for says why too. Nothing AVFoundation does with
    /// them ends RSnip.
    #[test]
    fn says_why_a_quicktime_movie_cant_be_played() {
        let dir = dir("mov-broken");
        let whole = dir.join("Whole.mov");
        write(&whole, (320, 240), 30, 1, false, true).unwrap();
        let bytes = std::fs::read(&whole).unwrap();
        let junk = dir.join("Screen Recording junk.mov");
        std::fs::write(&junk, "not a movie at all").unwrap();
        let cut = dir.join("Screen Recording cut short.mov");
        std::fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
        // Its picture said to be in a codec no one has.
        let unknown = dir.join("Screen Recording unknown codec.mov");
        let codec = bytes.windows(4).position(|w| w == b"avc1").expect("an H.264 picture");
        std::fs::write(&unknown, [&bytes[..codec], b"rsnp", &bytes[codec + 4..]].concat()).unwrap();
        for path in [&junk, &cut, &dir.join("Missing.mov"), &unknown] {
            let (frames, failed) = decoded(path, Duration::ZERO, MAX_SIZE);
            let failed = failed.unwrap_or_default();
            assert!(frames.is_empty() && failed.starts_with("Couldn't play it: ") && failed.len() > 25, "{}: {failed}", path.display());
            assert!(first_frame(path, (320, 240)).is_none());
            if path != &unknown {
                assert_eq!(info(path), Info::default(), "{}", path.display());
                assert!(!has_sound(path) && sound(path, Duration::ZERO, Instant::now()).is_none());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When each half second's beep is heard in `path`, against when its frame is shown (see
    /// `write_beeping`), as AVFoundation plays it: (picture, sound) for each beep frame after the
    /// first (a cut's first beep may be lost, its sound having nothing before it), the sound
    /// `None` if none is heard within a frame of it.
    fn in_step(path: &Path) -> Vec<(Duration, Option<Duration>)> {
        let (frames, failed) = decoded(path, Duration::ZERO, MAX_SIZE);
        assert_eq!(failed, None, "{}", path.display());
        let sounds = beeps(path);
        let pictures = frames.iter().filter(|f| which(&f.image).is_multiple_of(15) && !f.at.is_zero()).map(|f| f.at);
        pictures.map(|picture| (picture, sounds.iter().copied().find(|s| s.abs_diff(picture) < ms(34)))).collect()
    }

    /// A trimmed recording, as AVFoundation plays it back: from the keyframe before where it was
    /// asked to start, the frames it keeps each at its time, and its sound in step, each beep
    /// heard within 2 ms of its frame. For an AVFoundation MP4 (what RSnip records on macOS), and
    /// for QuickTime movies (macOS's own) in H.264 and HEVC; one without sound keeps its picture
    /// the same. The trim keeps the sound's AAC roll group (see `mp4::Roll`): without it the
    /// sound was 2112 samples (44 ms) early. 2 ms because a beep is found where the sound first
    /// passes a tenth of full scale, about 4 samples into the tone, and AAC smears that by well
    /// under a millisecond (uncut, they're heard 0.06 ms after their frame): far less than a
    /// frame (33 ms) or the 44 ms it was out by.
    #[test]
    fn a_cut_keeps_the_sound_in_step() {
        let dir = dir("cut-in-step");
        let hevc = crate::mac::encode::hevc_available();
        for (name, hevc) in [("Recording.mp4", false), ("Screen Recording.mov", false), ("Screen Recording HEVC.mov", true)].into_iter().filter(|&(_, h)| hevc || !h) {
            let (path, cut) = (dir.join(name), dir.join(format!("Cut {name}")));
            if let Err(e) = write_beeping(&path, (320, 240), 30, 3, hevc, still) {
                return crate::testing::skipped(e);
            }
            for (picture, sound) in in_step(&path) {
                assert!(sound.is_some_and(|s| s.abs_diff(picture) < ms(2)), "{name}, uncut: the beep at {picture:?} is heard at {sound:?}");
            }
            let (from, to) = super::super::trim(&path, &cut, ms(1200), ms(2300)).unwrap();
            assert!(from.abs_diff(Duration::from_secs(1)) < ms(1) && to.abs_diff(ms(2300)) < ms(1), "from the keyframe at 1 s: {from:?} to {to:?}");
            let (original, trimmed) = (std::fs::read(&path).unwrap(), std::fs::read(&cut).unwrap());
            assert_eq!(&trimmed[..20], &original[..20], "{name}: the same kind of file (its ftyp)");
            let (frames, _) = decoded(&cut, Duration::ZERO, MAX_SIZE);
            let kept: Vec<u32> = (30..69).filter(|&i| !still(i)).collect();
            assert_eq!(frames.iter().map(|f| which(&f.image)).collect::<Vec<_>>(), kept, "{name}");
            assert!(frames.iter().zip(&kept).all(|(f, &i)| f.at.abs_diff(at(i) - Duration::from_secs(1)) < ms(1)), "{name}: each frame at its time");
            let beeps = in_step(&cut);
            assert_eq!(beeps.iter().map(|b| b.0).collect::<Vec<_>>(), [ms(500), ms(1000)], "{name}");
            for (picture, sound) in beeps {
                assert!(sound.is_some_and(|s| s.abs_diff(picture) < ms(2)), "{name}: the beep at {picture:?} is heard at {sound:?}");
            }
            assert!(info(&cut).sound, "{name}");
        }

        // Without sound: the same frames, and no sound track.
        let (path, cut) = (dir.join("Screen Recording silent.mov"), dir.join("Cut silent.mov"));
        write(&path, (320, 240), 30, 3, false, false).unwrap();
        super::super::trim(&path, &cut, ms(1200), ms(2300)).unwrap();
        let (frames, failed) = decoded(&cut, Duration::ZERO, MAX_SIZE);
        assert_eq!(failed, None);
        assert_eq!(frames.iter().map(|f| which(&f.image)).collect::<Vec<_>>(), (30..69).collect::<Vec<_>>());
        assert!(frames.iter().zip(30..).all(|(f, i)| f.at.abs_diff(at(i) - Duration::from_secs(1)) < ms(1)));
        let info = info(&cut);
        assert!(!info.sound && info.duration.is_some_and(|d| d.abs_diff(ms(1300)) < ms(1)), "{info:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
