//! H.264 and HEVC MP4s through `AVAssetWriter`, shaped like Windows' `encode::Mp4` (`frame`,
//! `audio`, `finish`): one keyframe a second, no frame reordering, and AAC sound at 48 kHz in
//! stereo if the file has any. For saving a GIF as an MP4 (`gallery::player::convert`) and for
//! recordings (`gallery::recorder::sck`).
//!
//! Frames come as RGBA bytes, copied into the writer's own pixel buffers, or as `CVPixelBuffer`s
//! (ScreenCaptureKit's), appended as they are. Sound comes as interleaved 16-bit PCM, as on
//! Windows. Times are from the start of the file. Nothing here needs a run loop: AVFoundation's
//! completion handlers run on its own queues and are waited for on a channel.
//!
//! The writer's methods that take a `CMTime` or `CMSampleBuffer` are called with `msg_send!`,
//! written before objc2-av-foundation's `objc2-core-media` feature, which has them typed, was
//! turned on (for the player).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::mpsc::channel;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterInputPixelBufferAdaptor, AVAssetWriterStatus, AVFileType, AVFileTypeMPEG4, AVMediaTypeAudio, AVMediaTypeVideo, AVVideoAllowFrameReorderingKey,
    AVVideoAverageBitRateKey, AVVideoCodecKey, AVVideoCodecTypeH264, AVVideoCodecTypeHEVC, AVVideoColorPrimariesKey, AVVideoColorPrimaries_ITU_R_709_2, AVVideoColorPropertiesKey,
    AVVideoCompressionPropertiesKey, AVVideoExpectedSourceFrameRateKey, AVVideoHeightKey, AVVideoMaxKeyFrameIntervalDurationKey, AVVideoMaxKeyFrameIntervalKey, AVVideoProfileLevelH264HighAutoLevel,
    AVVideoProfileLevelKey, AVVideoTransferFunctionKey, AVVideoTransferFunction_ITU_R_709_2, AVVideoWidthKey, AVVideoYCbCrMatrixKey, AVVideoYCbCrMatrix_ITU_R_709_2,
};
use objc2_avf_audio::{AVEncoderBitRateKey, AVFormatIDKey, AVNumberOfChannelsKey, AVSampleRateKey};
use objc2_core_audio_types::{kAudioFormatFlagIsPacked, kAudioFormatFlagIsSignedInteger, kAudioFormatLinearPCM, kAudioFormatMPEG4AAC, AudioStreamBasicDescription};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::{kCMBlockBufferAssureMemoryNowFlag, CMAudioFormatDescription, CMAudioFormatDescriptionCreate, CMAudioSampleBufferCreateReadyWithPacketDescriptions, CMBlockBuffer, CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferPool, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSDictionary, NSError, NSNumber, NSString, NSURL};

/// The sound given to `Mp4::audio`: 48 kHz, stereo, 16-bit, as on Windows.
pub const AUDIO_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u32 = 2;
/// AAC at 160 kbit/s, as Linux records it.
const AUDIO_BITRATE: i32 = 160_000;
/// The video track's units a second: a whole number of them for each frame at 10, 12, 15, 24,
/// 25, 30, 50 and 60 frames a second.
const TIMESCALE: i32 = 90_000;
/// How long a recording waits for the encoder to take more before it drops what it was given.
const REAL_TIME_WAIT: Duration = Duration::from_millis(20);
/// How long anything waits for the encoder before saying it has stopped.
const STALLED: Duration = Duration::from_secs(30);
/// How many frames or pieces of sound a converted file with sound holds while the writer waits
/// for the other track, before it waits instead.
const MAX_PENDING: usize = 240;

/// How the encoder is fed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    /// A recording: the frames come as they happen, and the caller is never held up for long. A
    /// frame or piece of sound the encoder isn't ready for within 20 ms is dropped (see `dropped`).
    RealTime,
    /// Converting: as fast as the encoder goes, each call waiting until it's ready for more.
    /// Nothing is dropped. With sound, AVFoundation interleaves the tracks a second at a time and
    /// takes no more of one until it has that second of the other, so what it isn't ready for is
    /// held here (up to `MAX_PENDING` of each) until it is, or until `finish`.
    Offline,
}

/// What `Mp4::new` makes of `path`: an MP4. In the tests, a path ending in `.mov` gets a QuickTime
/// movie instead, as macOS's own screen recordings are.
#[cfg_attr(not(test), allow(unused_variables))]
fn file_type(path: &Path) -> &'static AVFileType {
    #[cfg(test)]
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mov")) {
        return key(unsafe { objc2_av_foundation::AVFileTypeQuickTimeMovie });
    }
    key(unsafe { AVFileTypeMPEG4 })
}

/// H.264 needs even dimensions: `Mp4::new` rounds down to them, as Windows' callers do.
fn even(n: u32) -> u32 {
    n & !1
}

/// About 0.1 bit per pixel per frame looks clean for screen content in H.264; HEVC needs about
/// two thirds of that for the same quality. In bit/s, between 1 and 20 Mbit/s, as on Windows and
/// Linux.
pub fn bitrate(width: u32, height: u32, fps: u32, hevc: bool) -> u32 {
    let bits = width as u64 * height as u64 * fps as u64 / 10;
    (if hevc { bits * 2 / 3 } else { bits }).clamp(1_000_000, 20_000_000) as u32
}

/// Whether HEVC MP4s can be made here: whether AVFoundation takes a writer input with HEVC
/// settings. Checked once.
pub fn hevc_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        // The writer makes no file until it starts writing.
        let probe = std::env::temp_dir().join(format!("rsnip-hevc-probe-{}.mp4", std::process::id()));
        let Some(url) = NSURL::from_file_path(&probe) else { return false };
        unsafe {
            let Ok(writer) = AVAssetWriter::assetWriterWithURL_fileType_error(&url, key(AVFileTypeMPEG4)) else { return false };
            let settings = video_settings(1920, 1080, 30, true);
            let video = key(AVMediaTypeVideo);
            if !writer.canApplyOutputSettings_forMediaType(Some(&settings), video) {
                return false;
            }
            let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(video, Some(&settings));
            writer.canAddInput(&input)
        }
    })
}

/// An MP4 being written: a video track, and a sound track if it was made with sound.
pub struct Mp4 {
    writer: Retained<AVAssetWriter>,
    video: Retained<AVAssetWriterInput>,
    adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    /// The sound's input and the format of the PCM it's given, if it has sound.
    audio: Option<(Retained<AVAssetWriterInput>, CFRetained<CMAudioFormatDescription>)>,
    path: PathBuf,
    width: u32,
    height: u32,
    fps: u32,
    pace: Pace,
    /// When the last frame is shown, in `TIMESCALE` units, and the frame (for `repeat`).
    last: Option<i64>,
    last_frame: Option<CFRetained<CVPixelBuffer>>,
    /// Where the last sound ended, in samples.
    audio_end: i64,
    /// Offline, what the writer wasn't ready for yet: frames with their times, and sound.
    pending_video: VecDeque<(CFRetained<CVPixelBuffer>, i64)>,
    pending_audio: VecDeque<CFRetained<CMSampleBuffer>>,
    /// Which inputs have been told there's no more.
    video_finished: bool,
    audio_finished: bool,
    /// Frames a recording asked for that aren't in the file, and pieces of sound that aren't (see
    /// `drop_it`).
    dropped: u64,
    dropped_sound: u64,
    /// Finished, or given up; otherwise dropping it gives up.
    done: bool,
}

// AVAssetWriter and its inputs may be used from any thread, one at a time.
unsafe impl Send for Mp4 {}

impl Mp4 {
    /// Starts an MP4 at `path` (replacing any file there) of `width` × `height` (rounded down to
    /// even numbers) at `fps` frames a second, in HEVC if `hevc`, else H.264, with a sound track
    /// fed by `audio` if `sound`. (The tests can make QuickTime movies too: see `file_type`.)
    pub fn new(path: &Path, width: u32, height: u32, fps: u32, hevc: bool, sound: bool, pace: Pace) -> Result<Mp4, String> {
        let start = |why: String| format!("Couldn't start the video encoder: {why}");
        let (width, height, fps) = (even(width), even(height), fps.max(1));
        if width == 0 || height == 0 {
            return Err(start(format!("a video can't be {width} × {height}")));
        }
        // AVAssetWriter won't write over a file.
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(start(format!("{} is in the way: {e}", path.display()))),
            _ => {}
        }
        let url = NSURL::from_file_path(path).ok_or_else(|| start(format!("{} isn't a file's path", path.display())))?;
        unsafe {
            let writer = AVAssetWriter::assetWriterWithURL_fileType_error(&url, file_type(path)).map_err(|e| start(describe(&e)))?;
            let real_time = pace == Pace::RealTime;

            let settings = video_settings(width, height, fps, hevc);
            let media = key(AVMediaTypeVideo);
            if !writer.canApplyOutputSettings_forMediaType(Some(&settings), media) {
                return Err(start(format!("AVFoundation can't make {} video of {width} × {height}", if hevc { "HEVC" } else { "H.264" })));
            }
            let video = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(media, Some(&settings));
            video.setExpectsMediaDataInRealTime(real_time);
            let () = msg_send![&*video, setMediaTimeScale: TIMESCALE];
            if !writer.canAddInput(&video) {
                return Err(start("AVFoundation won't add the video to the file".into()));
            }
            writer.addInput(&video);
            // BGRA in buffers on IOSurfaces, which the hardware encoder reads directly.
            let surface = NSDictionary::<NSString, AnyObject>::new();
            let (format, w, h) = (NSNumber::new_u32(kCVPixelFormatType_32BGRA), NSNumber::new_u32(width), NSNumber::new_u32(height));
            let attributes = dict(&[
                (cf(kCVPixelBufferPixelFormatTypeKey), any(&*format)),
                (cf(kCVPixelBufferWidthKey), any(&*w)),
                (cf(kCVPixelBufferHeightKey), any(&*h)),
                (cf(kCVPixelBufferIOSurfacePropertiesKey), any(&*surface)),
            ]);
            let adaptor = AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(&video, Some(&attributes));

            let audio = if sound {
                let settings = audio_settings();
                let media = key(AVMediaTypeAudio);
                if !writer.canApplyOutputSettings_forMediaType(Some(&settings), media) {
                    return Err(start("AVFoundation can't make AAC sound".into()));
                }
                let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(media, Some(&settings));
                input.setExpectsMediaDataInRealTime(real_time);
                if !writer.canAddInput(&input) {
                    return Err(start("AVFoundation won't add the sound to the file".into()));
                }
                writer.addInput(&input);
                Some((input, pcm_format().map_err(start)?))
            } else {
                None
            };

            if !writer.startWriting() {
                let why = writer.error().map_or_else(|| "it didn't say why".into(), |e| describe(&e));
                let _ = std::fs::remove_file(path);
                return Err(start(why));
            }
            let () = msg_send![&*writer, startSessionAtSourceTime: CMTime::new(0, TIMESCALE)];
            Ok(Mp4 {
                writer,
                video,
                adaptor,
                audio,
                path: path.to_owned(),
                width,
                height,
                fps,
                pace,
                last: None,
                last_frame: None,
                audio_end: 0,
                pending_video: VecDeque::new(),
                pending_audio: VecDeque::new(),
                video_finished: false,
                audio_finished: false,
                dropped: 0,
                dropped_sound: 0,
                done: false,
            })
        }
    }

    /// The video's size: what it was made with, rounded down to even numbers.
    #[cfg(test)]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// A frame of RGBA bytes, `width` × `height` with no padding between rows, shown from `at`.
    /// It may be bigger than the video (an odd size, before rounding): its top left is kept.
    pub fn frame(&mut self, rgba: &[u8], width: u32, height: u32, at: Duration) -> Result<(), String> {
        if width < self.width || height < self.height || rgba.len() < width as usize * height as usize * 4 {
            return Err(format!("A frame of {width} × {height} is smaller than the video ({} × {})", self.width, self.height));
        }
        let buffer = self.pooled_buffer()?;
        unsafe {
            if CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags(0)) != 0 {
                return Err("Couldn't encode the video: its frame couldn't be written to".into());
            }
            let stride = CVPixelBufferGetBytesPerRow(&buffer);
            let base = CVPixelBufferGetBaseAddress(&buffer) as *mut u8;
            let row = self.width as usize * 4;
            let rows = CVPixelBufferGetHeight(&buffer).min(self.height as usize);
            for y in 0..rows {
                let dst = std::slice::from_raw_parts_mut(base.add(y * stride), row);
                let src = &rgba[y * width as usize * 4..][..row];
                rgba_to_bgra(src, dst);
            }
            CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
        }
        self.put_or_drop(buffer, at)
    }

    /// A frame already in a pixel buffer (ScreenCaptureKit's, on an IOSurface), shown from `at`,
    /// appended without copying. It has to be the video's size, and BGRA
    /// (`kCVPixelFormatType_32BGRA`) or 4:2:0 YCbCr in two planes (`420v` or `420f`), which the
    /// encoder reads as they are. It mustn't be written to afterwards: the encoder reads it later.
    pub fn pixel_buffer(&mut self, buffer: &CVPixelBuffer, at: Duration) -> Result<(), String> {
        let (w, h) = (CVPixelBufferGetWidth(buffer), CVPixelBufferGetHeight(buffer));
        if (w, h) != (self.width as usize, self.height as usize) {
            return Err(format!("A frame of {w} × {h} isn't the video's size ({} × {})", self.width, self.height));
        }
        let format = CVPixelBufferGetPixelFormatType(buffer);
        if ![kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange].contains(&format) {
            return Err(format!("A frame in pixel format {:?} can't be encoded: only BGRA, 420v and 420f", String::from_utf8_lossy(&format.to_be_bytes())));
        }
        self.put_or_drop(unsafe { CFRetained::retain(NonNull::from(buffer)) }, at)
    }

    /// The last frame again, shown from `at`: for a picture that hasn't changed. The last frame
    /// given, even if that was dropped: the picture as it is now, not as it last got into the
    /// file. With no frame yet there's nothing to put in, which counts as dropped.
    pub fn repeat(&mut self, at: Duration) -> Result<(), String> {
        let Some(frame) = self.last_frame.clone() else {
            self.dropped += 1;
            return Ok(());
        };
        self.put_or_drop(frame, at)
    }

    /// Interleaved 48 kHz stereo 16-bit samples starting `at`. Only MP4s made with sound take
    /// them; for the rest it does nothing. Pieces meant to follow one another are kept from
    /// overlapping if their times say they do.
    pub fn audio(&mut self, pcm: &[i16], at: Duration) -> Result<(), String> {
        let Some((_, format)) = &self.audio else { return Ok(()) };
        let frames = pcm.len() / AUDIO_CHANNELS as usize;
        if frames == 0 {
            return Ok(());
        }
        let failed = "Couldn't encode the sound";
        let start = units(at, AUDIO_RATE as i64).max(self.audio_end);
        let bytes = frames * AUDIO_CHANNELS as usize * 2;
        let sample = unsafe {
            let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
            let status = CMBlockBuffer::create_with_memory_block(None, std::ptr::null_mut(), bytes, None, std::ptr::null(), 0, bytes, kCMBlockBufferAssureMemoryNowFlag, NonNull::from(&mut block));
            let block = NonNull::new(block).filter(|_| status == 0).map(|b| CFRetained::from_raw(b)).ok_or_else(|| format!("{failed}: no memory for it ({status})"))?;
            let status = CMBlockBuffer::replace_data_bytes(NonNull::new_unchecked(pcm.as_ptr() as *mut _), &block, 0, bytes);
            if status != 0 {
                return Err(format!("{failed}: it couldn't be copied ({status})"));
            }
            let mut sample: *mut CMSampleBuffer = std::ptr::null_mut();
            let status = CMAudioSampleBufferCreateReadyWithPacketDescriptions(None, &block, format, frames as isize, CMTime::new(start, AUDIO_RATE as i32), std::ptr::null(), NonNull::from(&mut sample));
            NonNull::new(sample).filter(|_| status == 0).map(|s| CFRetained::from_raw(s)).ok_or_else(|| format!("{failed}: it couldn't be timed ({status})"))?
        };
        if self.drop_it(false)? {
            return Ok(());
        }
        if self.pace == Pace::RealTime {
            self.append_audio(&sample)?;
        } else {
            self.pending_audio.push_back(sample);
            self.pump(false)?;
        }
        self.audio_end = start + frames as i64;
        Ok(())
    }

    /// How many of the frames given (or repeated) aren't in the file: those a recording dropped
    /// because the encoder wasn't ready for them, and repeats of a frame there wasn't yet. Each
    /// frame asked for is either in the file or counted here.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// How many pieces of sound a recording dropped because the encoder wasn't ready for them.
    #[cfg(test)]
    pub fn dropped_sound(&self) -> u64 {
        self.dropped_sound
    }

    /// Ends the file when the last frame is over (sound after that is cut off) and waits for it to
    /// be written. If it can't be, nothing is left at its path.
    pub fn finish(mut self) -> Result<(), String> {
        let failed = "Couldn't finish the video";
        let Some(last) = self.last else {
            return Err(format!("{failed}: it has no frames"));
        };
        self.pump(true)?;
        self.mark_finished(true);
        self.mark_finished(false);
        unsafe {
            let () = msg_send![&*self.writer, endSessionAtSourceTime: CMTime::new(last + TIMESCALE as i64 / self.fps as i64, TIMESCALE)];
            let (tx, rx) = channel();
            let handler = RcBlock::new(move || {
                let _ = tx.send(());
            });
            self.writer.finishWritingWithCompletionHandler(&handler);
            if rx.recv_timeout(STALLED).is_err() {
                return Err(format!("{failed}: AVFoundation didn't finish writing it"));
            }
            if self.writer.status() != AVAssetWriterStatus::Completed {
                return Err(self.failure(failed));
            }
        }
        self.done = true;
        Ok(())
    }

    /// Stops without a finished file, leaving nothing at its path.
    pub fn abandon(self) {}

    /// Whether a recording drops what has come for the video (or the sound), because its input
    /// isn't ready for it within `REAL_TIME_WAIT` (counted in `dropped`, or `dropped_sound`).
    /// Converting, nothing is dropped. An error if the writer has stopped.
    fn drop_it(&mut self, video: bool) -> Result<bool, String> {
        let until = Instant::now() + REAL_TIME_WAIT;
        loop {
            self.writing(video)?;
            let input = if video { &self.video } else { &self.audio.as_ref().expect("a sound track").0 };
            if self.pace == Pace::Offline || unsafe { input.isReadyForMoreMediaData() } {
                return Ok(false);
            }
            if Instant::now() >= until {
                *if video { &mut self.dropped } else { &mut self.dropped_sound } += 1;
                return Ok(true);
            }
            std::thread::sleep(Duration::from_micros(250));
        }
    }

    /// Puts in `buffer`, shown from `at`, unless a recording has to drop it. Either way it's the
    /// frame `repeat` shows next: a picture that changed once, in a frame that was dropped, would
    /// otherwise stay as it was before in the file until it changed again.
    fn put_or_drop(&mut self, buffer: CFRetained<CVPixelBuffer>, at: Duration) -> Result<(), String> {
        if self.drop_it(true)? {
            self.last_frame = Some(buffer);
            return Ok(());
        }
        self.put_video(buffer, at)
    }

    /// Puts in `buffer`, shown from `at` (or just after the frame before, if that's no later).
    fn put_video(&mut self, buffer: CFRetained<CVPixelBuffer>, at: Duration) -> Result<(), String> {
        let time = units(at, TIMESCALE as i64).max(self.last.map_or(0, |t| t + 1));
        if self.pace == Pace::RealTime {
            self.append_video(&buffer, time)?;
        } else {
            self.pending_video.push_back((buffer.clone(), time));
            self.pump(false)?;
        }
        self.last = Some(time);
        self.last_frame = Some(buffer);
        Ok(())
    }

    /// Converting, puts in what's pending as the writer becomes ready for it, waiting while it's
    /// busy. It doesn't wait while the writer wants more of the other track first: that comes with
    /// the next call, or at the end (`finishing`), when the other track is told there's no more.
    fn pump(&mut self, finishing: bool) -> Result<(), String> {
        let until = Instant::now() + STALLED;
        loop {
            self.writing(true)?;
            let mut moved = false;
            while let Some((buffer, time)) = self.pending_video.front() {
                if !unsafe { self.video.isReadyForMoreMediaData() } {
                    break;
                }
                self.append_video(buffer, *time)?;
                self.pending_video.pop_front();
                moved = true;
            }
            if let Some((input, _)) = &self.audio {
                while let Some(sample) = self.pending_audio.front() {
                    if !unsafe { input.isReadyForMoreMediaData() } {
                        break;
                    }
                    self.append_audio(sample)?;
                    self.pending_audio.pop_front();
                    moved = true;
                }
            }
            let (video_waits, audio_waits) = (!self.pending_video.is_empty(), !self.pending_audio.is_empty());
            if !video_waits && !audio_waits {
                return Ok(());
            }
            if moved {
                continue;
            }
            // One track waits while the writer wants more of the other, which has none pending.
            let full = self.pending_video.len() >= MAX_PENDING || self.pending_audio.len() >= MAX_PENDING;
            if self.audio.is_some() && video_waits != audio_waits && !full {
                if !finishing {
                    return Ok(());
                }
                let other_finished = if video_waits { self.audio_finished } else { self.video_finished };
                if !other_finished {
                    self.mark_finished(!video_waits);
                    continue;
                }
            }
            if Instant::now() >= until {
                return Err(format!("{}: the encoder stopped taking it", if video_waits { "Couldn't encode the video" } else { "Couldn't encode the sound" }));
            }
            std::thread::sleep(Duration::from_micros(250));
        }
    }

    /// Tells the video's input (or the sound's) there's no more, once.
    fn mark_finished(&mut self, video: bool) {
        unsafe {
            if video && !self.video_finished {
                self.video.markAsFinished();
                self.video_finished = true;
            }
            if let Some((input, _)) = self.audio.as_ref().filter(|_| !video && !self.audio_finished) {
                input.markAsFinished();
                self.audio_finished = true;
            }
        }
    }

    /// An error if the writer has stopped, saying it couldn't encode the video (or the sound).
    fn writing(&self, video: bool) -> Result<(), String> {
        if unsafe { self.writer.status() } == AVAssetWriterStatus::Writing {
            return Ok(());
        }
        Err(self.failure(if video { "Couldn't encode the video" } else { "Couldn't encode the sound" }))
    }

    /// A pixel buffer from the writer's pool, to copy a frame into.
    fn pooled_buffer(&self) -> Result<CFRetained<CVPixelBuffer>, String> {
        unsafe {
            let pool = self.adaptor.pixelBufferPool().ok_or_else(|| self.failure("Couldn't encode the video"))?;
            let mut buffer: *mut CVPixelBuffer = std::ptr::null_mut();
            let status = CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut buffer));
            NonNull::new(buffer).filter(|_| status == 0).map(|b| CFRetained::from_raw(b)).ok_or_else(|| format!("Couldn't encode the video: no memory for a frame ({status})"))
        }
    }

    /// Appends `buffer` shown from `time` (in `TIMESCALE` units); its input must be ready.
    fn append_video(&self, buffer: &CVPixelBuffer, time: i64) -> Result<(), String> {
        let appended: bool = unsafe { msg_send![&*self.adaptor, appendPixelBuffer: buffer, withPresentationTime: CMTime::new(time, TIMESCALE)] };
        if !appended {
            return Err(self.failure("Couldn't encode the video"));
        }
        Ok(())
    }

    /// Appends a piece of sound; its input must be ready.
    fn append_audio(&self, sample: &CMSampleBuffer) -> Result<(), String> {
        let Some((input, _)) = &self.audio else { return Ok(()) };
        let appended: bool = unsafe { msg_send![&**input, appendSampleBuffer: sample] };
        if !appended {
            return Err(self.failure("Couldn't encode the sound"));
        }
        Ok(())
    }

    /// `what`, and why AVFoundation says the writer stopped.
    fn failure(&self, what: &str) -> String {
        let why = unsafe {
            match self.writer.status() {
                AVAssetWriterStatus::Cancelled => "it was stopped".to_string(),
                _ => self.writer.error().map_or_else(|| "AVFoundation didn't say why".into(), |e| describe(&e)),
            }
        };
        format!("{what}: {why}")
    }
}

/// A file that isn't finished isn't left behind.
impl Drop for Mp4 {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        unsafe {
            if matches!(self.writer.status(), AVAssetWriterStatus::Writing) {
                // It waits until writing has stopped.
                self.writer.cancelWriting();
            }
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The video's settings for AVFoundation: one keyframe a second at most (so trimming and seeking
/// land within a second of where asked, see mp4.rs), frames in the order they're shown (RSnip's
/// players and trimmer want no B-frames), and the bitrate the other systems use.
fn video_settings(width: u32, height: u32, fps: u32, hevc: bool) -> Retained<NSDictionary<NSString, AnyObject>> {
    unsafe {
        let (rate, frames, second, no) = (NSNumber::new_u32(bitrate(width, height, fps, hevc)), NSNumber::new_u32(fps), NSNumber::new_f64(1.0), NSNumber::new_bool(false));
        let mut compression = vec![
            (key(AVVideoAverageBitRateKey), any(&*rate)),
            (key(AVVideoExpectedSourceFrameRateKey), any(&*frames)),
            (key(AVVideoMaxKeyFrameIntervalKey), any(&*frames)),
            (key(AVVideoMaxKeyFrameIntervalDurationKey), any(&*second)),
            (key(AVVideoAllowFrameReorderingKey), any(&*no)),
        ];
        // High profile, as players all take; HEVC's own default (Main) is the one players take.
        if !hevc {
            compression.push((key(AVVideoProfileLevelKey), any(key(AVVideoProfileLevelH264HighAutoLevel))));
        }
        let compression = dict(&compression);
        // Screens are sRGB, which is close to HD's colours (BT.709): said so, players don't guess.
        let colour = dict(&[
            (key(AVVideoColorPrimariesKey), any(key(AVVideoColorPrimaries_ITU_R_709_2))),
            (key(AVVideoTransferFunctionKey), any(key(AVVideoTransferFunction_ITU_R_709_2))),
            (key(AVVideoYCbCrMatrixKey), any(key(AVVideoYCbCrMatrix_ITU_R_709_2))),
        ]);
        let codec = if hevc { key(AVVideoCodecTypeHEVC) } else { key(AVVideoCodecTypeH264) };
        let (w, h) = (NSNumber::new_u32(width), NSNumber::new_u32(height));
        dict(&[
            (key(AVVideoCodecKey), any(codec)),
            (key(AVVideoWidthKey), any(&*w)),
            (key(AVVideoHeightKey), any(&*h)),
            (key(AVVideoCompressionPropertiesKey), any(&*compression)),
            (key(AVVideoColorPropertiesKey), any(&*colour)),
        ])
    }
}

/// AAC (low complexity) at 48 kHz in stereo, 160 kbit/s.
fn audio_settings() -> Retained<NSDictionary<NSString, AnyObject>> {
    unsafe {
        let (format, rate, channels, bitrate) = (NSNumber::new_u32(kAudioFormatMPEG4AAC), NSNumber::new_f64(AUDIO_RATE as f64), NSNumber::new_u32(AUDIO_CHANNELS), NSNumber::new_i32(AUDIO_BITRATE));
        dict(&[
            (key(AVFormatIDKey), any(&*format)),
            (key(AVSampleRateKey), any(&*rate)),
            (key(AVNumberOfChannelsKey), any(&*channels)),
            (key(AVEncoderBitRateKey), any(&*bitrate)),
        ])
    }
}

/// The format of the PCM `Mp4::audio` takes.
fn pcm_format() -> Result<CFRetained<CMAudioFormatDescription>, String> {
    let frame = 2 * AUDIO_CHANNELS;
    let asbd = AudioStreamBasicDescription {
        mSampleRate: AUDIO_RATE as f64,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
        mBytesPerPacket: frame,
        mFramesPerPacket: 1,
        mBytesPerFrame: frame,
        mChannelsPerFrame: AUDIO_CHANNELS,
        mBitsPerChannel: 16,
        mReserved: 0,
    };
    let mut format: *const CMAudioFormatDescription = std::ptr::null();
    let status = unsafe { CMAudioFormatDescriptionCreate(None, NonNull::from(&asbd), 0, std::ptr::null(), 0, std::ptr::null(), None, NonNull::from(&mut format)) };
    NonNull::new(format as *mut CMAudioFormatDescription)
        .filter(|_| status == 0)
        .map(|f| unsafe { CFRetained::from_raw(f) })
        .ok_or_else(|| format!("the sound's format wasn't taken ({status})"))
}

/// `at` in units of `1 / scale` seconds, to the nearest.
fn units(at: Duration, scale: i64) -> i64 {
    ((at.as_nanos() * scale as u128 + 500_000_000) / 1_000_000_000) as i64
}

/// One row of RGBA as BGRA.
fn rgba_to_bgra(src: &[u8], dst: &mut [u8]) {
    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        let p = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        let p = (p & 0xff00_ff00) | ((p >> 16) & 0xff) | ((p & 0xff) << 16);
        d.copy_from_slice(&p.to_le_bytes());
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
pub(crate) mod tests {
    use std::f32::consts::TAU;

    use objc2_av_foundation::{AVAssetTrack, AVURLAsset};
    use objc2_core_video::{CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeightOfPlane};
    use objc2_foundation::NSArray;

    use super::*;
    use crate::mp4::Movie;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rsnip-encode-{name}-{}.mp4", std::process::id()))
    }

    /// Frame `i` of a test video: a gradient across it, and a colour that changes each frame.
    fn rgba(i: u32, width: u32, height: u32) -> Vec<u8> {
        (0..width * height).flat_map(|p| [(p % width * 255 / width) as u8, (i * 8) as u8, 255 - (i * 5) as u8, 255]).collect()
    }

    fn at(i: u32, fps: u32) -> Duration {
        Duration::from_nanos(i as u64 * 1_000_000_000 / fps as u64)
    }

    /// The tone sent with frame `i` of a `fps` video: 440 Hz, up to the next frame's time.
    fn tone(i: u32, fps: u32) -> (Vec<i16>, Duration) {
        let (from, to) = (units(at(i, fps), AUDIO_RATE as i64), units(at(i + 1, fps), AUDIO_RATE as i64));
        let sample = |n: i64| (0.5 * (n as f32 * 440.0 * TAU / AUDIO_RATE as f32).sin() * i16::MAX as f32) as i16;
        ((from..to).flat_map(|n| [sample(n), sample(n)]).collect(), at(i, fps))
    }

    /// `seconds` of `width` × `height` at `fps`, converted as fast as it goes, with a tone if
    /// `sound`.
    pub(crate) fn write(path: &Path, (width, height): (u32, u32), fps: u32, seconds: u32, hevc: bool, sound: bool) -> Result<(), String> {
        let mut mp4 = Mp4::new(path, width, height, fps, hevc, sound, Pace::Offline)?;
        for i in 0..seconds * fps {
            mp4.frame(&rgba(i, width, height), width, height, at(i, fps))?;
            if sound {
                let (pcm, at) = tone(i, fps);
                mp4.audio(&pcm, at)?;
            }
        }
        mp4.finish()
    }

    /// `seconds` of `width` × `height` at up to `fps` as macOS's own screen recordings are written:
    /// a frame only when the screen has changed (here every frame but those `still` picks; the
    /// first and last are always there), and sound all through it, a beep for the length of each
    /// frame that's a multiple of `fps / 2` (twice a second) and quiet between, so where the sound
    /// is can be told as the frames' can.
    pub(crate) fn write_beeping(path: &Path, (width, height): (u32, u32), fps: u32, seconds: u32, hevc: bool, still: impl Fn(u32) -> bool) -> Result<(), String> {
        let mut mp4 = Mp4::new(path, width, height, fps, hevc, true, Pace::Offline)?;
        for i in 0..seconds * fps {
            if i == 0 || i == seconds * fps - 1 || !still(i) {
                mp4.frame(&rgba(i, width, height), width, height, at(i, fps))?;
            }
            let (mut pcm, at) = tone(i, fps);
            if i % (fps / 2) != 0 {
                pcm.fill(0);
            }
            mp4.audio(&pcm, at)?;
        }
        mp4.finish()
    }

    /// What RSnip's own reader needs: the size, length and frames asked for, a keyframe at each
    /// second, and no B-frames.
    fn check(path: &Path, (width, height): (u32, u32), fps: u32, seconds: u32, sound: bool) -> Movie {
        let movie = Movie::open(path).unwrap();
        assert_eq!((movie.width, movie.height), (width, height));
        let length = movie.duration();
        assert!(length.abs_diff(Duration::from_secs(seconds as u64)) <= Duration::from_secs(1) / fps, "{length:?}");
        assert_eq!(movie.frames(), (seconds * fps) as usize);
        let keyframes = movie.keyframes();
        for second in 0..seconds {
            assert!(keyframes.iter().any(|k| k.abs_diff(Duration::from_secs(second as u64)) < Duration::from_millis(1)), "a keyframe at {second} s: {keyframes:?}");
        }
        assert!(!movie.reorders(), "no B-frames");
        assert_eq!(movie.has_sound(), sound);
        movie
    }

    /// The tracks AVFoundation itself finds of `kind`, each as its natural size and nominal
    /// frame rate: a reader that isn't RSnip's.
    fn tracks(path: &Path, kind: Option<&'static NSString>) -> Vec<((f64, f64), f32)> {
        let url = NSURL::from_file_path(path).unwrap();
        let (tx, rx) = channel();
        unsafe {
            let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
            let handler = RcBlock::new(move |tracks: *mut NSArray<AVAssetTrack>, error: *mut NSError| {
                let found = match (tracks.as_ref(), error.as_ref()) {
                    (Some(tracks), _) => Ok(tracks.iter().map(|t| ((t.naturalSize().width, t.naturalSize().height), t.nominalFrameRate())).collect::<Vec<_>>()),
                    (None, e) => Err(e.map_or_else(|| "no tracks".into(), describe)),
                };
                let _ = tx.send(found);
            });
            asset.loadTracksWithMediaType_completionHandler(key(kind), &handler);
        }
        rx.recv_timeout(Duration::from_secs(10)).expect("AVFoundation answered").unwrap()
    }

    #[test]
    fn writes_h264_that_rsnip_and_avfoundation_read() {
        let path = temp("h264");
        write(&path, (320, 240), 30, 3, false, false).unwrap();
        check(&path, (320, 240), 30, 3, false);
        let video = tracks(&path, unsafe { AVMediaTypeVideo });
        assert_eq!(video.len(), 1);
        assert_eq!(video[0].0, (320.0, 240.0));
        assert!((video[0].1 - 30.0).abs() < 0.5, "{} frames a second", video[0].1);
        assert!(tracks(&path, unsafe { AVMediaTypeAudio }).is_empty());
        std::fs::remove_file(&path).unwrap();
    }

    /// Three seconds with a 440 Hz tone: a sound track as long as the picture, and trimmed (as the
    /// library does) the middle second keeps both.
    #[test]
    fn writes_sound_and_cuts() {
        let path = temp("sound");
        write(&path, (320, 240), 30, 3, false, true).unwrap();
        let movie = check(&path, (320, 240), 30, 3, true);        let shown = movie.shown();
        let sound_end = shown[1].last().unwrap() + 1024.0 / AUDIO_RATE as f64;
        assert!((sound_end - 3.0).abs() < 0.1, "the sound lasts until {sound_end} s");
        assert_eq!(tracks(&path, unsafe { AVMediaTypeAudio }).len(), 1);

        let cut = temp("sound-cut");
        let (from, to) = movie.cut(&path, &cut, Duration::from_secs(1), Duration::from_secs(2)).unwrap();
        assert!(from.abs_diff(Duration::from_secs(1)) < Duration::from_millis(1), "from the keyframe at 1 s: {from:?}");
        assert!(to.abs_diff(Duration::from_secs(2)) < Duration::from_millis(1), "{to:?}");
        let part = Movie::open(&cut).unwrap();
        assert!(part.duration().abs_diff(Duration::from_secs(1)) <= Duration::from_secs(1) / 30, "{:?}", part.duration());
        assert_eq!(part.frames(), 30);
        assert!(part.has_sound() && !part.reorders());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(&cut).unwrap();
    }

    #[test]
    fn writes_hevc() {
        #[cfg(target_arch = "aarch64")]
        assert!(hevc_available(), "Apple Silicon always has an HEVC encoder");
        #[cfg(not(target_arch = "aarch64"))]
        if !hevc_available() {
            return crate::testing::skipped("no HEVC encoder");
        }
        let path = temp("hevc");
        write(&path, (320, 240), 30, 2, true, false).unwrap();
        check(&path, (320, 240), 30, 2, false);
        assert!(std::fs::read(&path).unwrap().windows(4).any(|w| w == b"hvc1"), "HEVC");
        std::fs::remove_file(&path).unwrap();
    }

    /// As a recording feeds it: each frame and its sound as it happens, never waited for.
    #[test]
    fn writes_in_real_time() {
        let path = temp("real-time");
        let mut mp4 = Mp4::new(&path, 320, 240, 30, false, true, Pace::RealTime).unwrap();
        let start = Instant::now();
        for i in 0..60 {
            if let Some(wait) = at(i, 30).checked_sub(start.elapsed()) {
                std::thread::sleep(wait);
            }
            mp4.frame(&rgba(i, 320, 240), 320, 240, at(i, 30)).unwrap();
            let (pcm, when) = tone(i, 30);
            mp4.audio(&pcm, when).unwrap();
        }
        assert_eq!((mp4.dropped(), mp4.dropped_sound()), (0, 0), "a small video keeps up");
        mp4.finish().unwrap();
        check(&path, (320, 240), 30, 2, true);
        std::fs::remove_file(&path).unwrap();
    }

    /// Every frame a recording asks for is in the file or counted as dropped, even a repeat asked
    /// for before there's a frame to repeat (the recorder checks its files by that).
    #[test]
    fn a_repeat_before_the_first_frame_counts_as_dropped() {
        let path = temp("repeat-first");
        let mut mp4 = Mp4::new(&path, 320, 240, 30, false, false, Pace::RealTime).unwrap();
        let start = Instant::now();
        for i in 0..30 {
            if let Some(wait) = at(i, 30).checked_sub(start.elapsed()) {
                std::thread::sleep(wait);
            }
            // Nothing to show for the first two ticks, then a picture that changes every third.
            if i >= 2 && i % 3 == 2 {
                mp4.frame(&rgba(i, 320, 240), 320, 240, at(i, 30)).unwrap();
            } else {
                mp4.repeat(at(i, 30)).unwrap();
            }
        }
        let dropped = mp4.dropped();
        assert!(dropped >= 2, "the two repeats of nothing: {dropped}");
        mp4.finish().unwrap();
        let movie = Movie::open(&path).unwrap();
        assert_eq!(movie.frames() as u64 + dropped, 30);
        std::fs::remove_file(&path).unwrap();
    }

    /// Frames already in pixel buffers, as ScreenCaptureKit gives them: BGRA and 4:2:0.
    #[test]
    fn writes_pixel_buffers() {
        for (format, name) in [(kCVPixelFormatType_32BGRA, "bgra"), (kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, "420v")] {
            let path = temp(name);
            let mut mp4 = Mp4::new(&path, 320, 240, 30, false, false, Pace::Offline).unwrap();
            for i in 0..30u32 {
                let buffer = pixel_buffer(format, 320, 240, i as u8 * 8);
                mp4.pixel_buffer(&buffer, at(i, 30)).unwrap();
            }
            let wrong = pixel_buffer(format, 160, 120, 0);
            assert!(mp4.pixel_buffer(&wrong, at(30, 30)).unwrap_err().contains("isn't the video's size"));
            mp4.finish().unwrap();
            check(&path, (320, 240), 30, 1, false);
            std::fs::remove_file(&path).unwrap();
        }
    }

    /// An IOSurface-backed pixel buffer of `format`, every byte of it `value`.
    fn pixel_buffer(format: u32, width: usize, height: usize, value: u8) -> CFRetained<CVPixelBuffer> {
        unsafe {
            let surface = NSDictionary::<NSString, AnyObject>::new();
            let attributes = dict(&[(cf(kCVPixelBufferIOSurfacePropertiesKey), any(&*surface))]);
            let attributes = &*(Retained::as_ptr(&attributes) as *const objc2_core_foundation::CFDictionary);
            let mut buffer: *mut CVPixelBuffer = std::ptr::null_mut();
            assert_eq!(CVPixelBufferCreate(None, width, height, format, Some(attributes), NonNull::from(&mut buffer)), 0);
            let buffer = CFRetained::from_raw(NonNull::new(buffer).unwrap());
            CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
            if format == kCVPixelFormatType_32BGRA {
                std::ptr::write_bytes(CVPixelBufferGetBaseAddress(&buffer) as *mut u8, value, CVPixelBufferGetBytesPerRow(&buffer) * height);
            } else {
                for plane in 0..2 {
                    let len = CVPixelBufferGetBytesPerRowOfPlane(&buffer, plane) * CVPixelBufferGetHeightOfPlane(&buffer, plane);
                    std::ptr::write_bytes(CVPixelBufferGetBaseAddressOfPlane(&buffer, plane) as *mut u8, value.max(16), len);
                }
            }
            CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
            buffer
        }
    }

    /// The last frame again, for a picture that's still: as many frames, at no more cost.
    #[test]
    fn repeats_the_last_frame() {
        let path = temp("repeat");
        let mut mp4 = Mp4::new(&path, 64, 48, 30, false, false, Pace::Offline).unwrap();
        mp4.repeat(Duration::ZERO).unwrap();
        mp4.frame(&rgba(0, 64, 48), 64, 48, Duration::ZERO).unwrap();
        for i in 1..30 {
            mp4.repeat(at(i, 30)).unwrap();
        }
        mp4.finish().unwrap();
        check(&path, (64, 48), 30, 1, false);
        std::fs::remove_file(&path).unwrap();
    }

    /// Given up, or dropped unfinished, nothing is left behind.
    #[test]
    fn abandoning_leaves_nothing() {
        let path = temp("abandon");
        let mut mp4 = Mp4::new(&path, 64, 48, 30, false, true, Pace::Offline).unwrap();
        for i in 0..10 {
            mp4.frame(&rgba(i, 64, 48), 64, 48, at(i, 30)).unwrap();
        }
        mp4.abandon();
        assert!(!path.exists());
        let mut mp4 = Mp4::new(&path, 64, 48, 30, false, false, Pace::Offline).unwrap();
        mp4.frame(&rgba(0, 64, 48), 64, 48, Duration::ZERO).unwrap();
        drop(mp4);
        assert!(!path.exists());
        // Nor with no frames at all, which can't be finished.
        let mp4 = Mp4::new(&path, 64, 48, 30, false, false, Pace::Offline).unwrap();
        assert!(mp4.finish().unwrap_err().contains("no frames"));
        assert!(!path.exists());
    }

    /// An odd size is rounded down, as the callers expect, and frames of the odd size are taken.
    #[test]
    fn odd_sizes_are_made_even() {
        let path = temp("odd");
        let mut mp4 = Mp4::new(&path, 65, 49, 30, false, false, Pace::Offline).unwrap();
        assert_eq!(mp4.size(), (64, 48));
        for i in 0..30 {
            mp4.frame(&rgba(i, 65, 49), 65, 49, at(i, 30)).unwrap();
        }
        let small = mp4.frame(&rgba(0, 63, 48), 63, 48, at(30, 30)).unwrap_err();
        assert!(small.contains("smaller than the video"), "{small}");
        mp4.finish().unwrap();
        check(&path, (64, 48), 30, 1, false);
        std::fs::remove_file(&path).unwrap();
        assert!(Mp4::new(&path, 1, 1, 30, false, false, Pace::Offline).is_err());
    }

    /// Somewhere it can't be written, it says why.
    #[test]
    fn an_unwritable_place_says_why() {
        let path = Path::new("/rsnip-no-such-folder/Recording.mp4");
        let e = Mp4::new(path, 64, 48, 30, false, false, Pace::Offline).err().expect("it fails");
        assert!(e.starts_with("Couldn't start the video encoder: ") && e.len() > 40, "{e}");
        assert!(!path.exists());
    }

    #[test]
    fn bitrates_are_the_other_systems() {
        assert_eq!(bitrate(1920, 1080, 30, false), 6_220_800);
        assert_eq!(bitrate(1920, 1080, 30, true), 4_147_200);
        assert_eq!(bitrate(200, 100, 15, false), 1_000_000, "never below 1 Mbit/s");
        assert_eq!(bitrate(3840, 2160, 60, false), 20_000_000, "nor above 20");
    }

    /// How fast frames of a screen's size go in, each way: run with
    /// `cargo test --release encoding_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn encoding_speed() {
        for (width, height) in [(1920, 1080), (3274, 2048)] {
            let frames = 120;
            let path = temp("speed");
            let pictures: Vec<Vec<u8>> = (0..8).map(|i| rgba(i * 10, width, height)).collect();
            let mut mp4 = Mp4::new(&path, width, height, 60, false, false, Pace::Offline).unwrap();
            let start = Instant::now();
            for i in 0..frames {
                mp4.frame(&pictures[i as usize % 8], width, height, at(i, 60)).unwrap();
            }
            mp4.finish().unwrap();
            let rgba_fps = frames as f64 / start.elapsed().as_secs_f64();

            let buffers: Vec<_> = (0..8).map(|i| pixel_buffer(kCVPixelFormatType_32BGRA, width as usize, height as usize, i * 30)).collect();
            let mut mp4 = Mp4::new(&path, width, height, 60, false, false, Pace::Offline).unwrap();
            let start = Instant::now();
            for i in 0..frames {
                mp4.pixel_buffer(&buffers[i as usize % 8], at(i, 60)).unwrap();
            }
            mp4.finish().unwrap();
            let buffer_fps = frames as f64 / start.elapsed().as_secs_f64();
            std::fs::remove_file(&path).unwrap();
            println!("{width} × {height}: {rgba_fps:.0} frames a second from RGBA, {buffer_fps:.0} from pixel buffers");
        }
    }
}
