//! Sound for recordings (see `gallery::recorder::sck`): what the Mac plays, which comes from
//! ScreenCaptureKit's stream with the picture, and a microphone, from an `AVCaptureSession` with an
//! `AVCaptureAudioDataOutput` (ScreenCaptureKit's own microphone needs macOS 15). Each comes as
//! pieces of 48 kHz stereo floats stamped with the host clock, the one ScreenCaptureKit stamps
//! frames with, so the recorder puts both and the picture on one timeline. There they're mixed, as
//! on Windows (see audio.rs there): a source that sends nothing for a while is silence, and small
//! wobbles in the times don't break the sound up.
//!
//! macOS has no way to record one output rather than another: the Mac's sound is what it plays.

use std::collections::VecDeque;
use std::ptr::NonNull;
use std::sync::mpsc::Sender;
use std::sync::Mutex;

use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureAudioDataOutput, AVCaptureAudioDataOutputSampleBufferDelegate, AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceDiscoverySession, AVCaptureDeviceInput,
    AVCaptureDevicePosition, AVCaptureDeviceTypeExternal, AVCaptureDeviceTypeMicrophone, AVCaptureOutput, AVCaptureSession, AVMediaTypeAudio,
};
use objc2_avf_audio::{AVFormatIDKey, AVLinearPCMBitDepthKey, AVLinearPCMIsBigEndianKey, AVLinearPCMIsFloatKey, AVLinearPCMIsNonInterleaved, AVNumberOfChannelsKey, AVSampleRateKey};
use objc2_core_audio_types::{kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatLinearPCM, AudioBuffer, AudioBufferList};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment, CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMClock, CMSampleBuffer, CMSyncConvertTime, CMTime, CMTimeFlags};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};

use super::encode::{AUDIO_CHANNELS, AUDIO_RATE};

const RATE: i64 = AUDIO_RATE as i64;
const CHANNELS: usize = AUDIO_CHANNELS as usize;
/// Piece times wobble a little; only a gap or overlap bigger than this moves the sound on the
/// timeline (10 ms), so the sound stays continuous otherwise.
const TOLERANCE: i64 = RATE / 100;
/// How long after its time a piece may still turn up before the mix moves past it (200 ms).
pub const SLACK: i64 = RATE / 5;
/// Sound stamped this far (10 s) ahead of what's there isn't sound from later but a clock gone
/// wrong (the Mac slept): it's dropped rather than an hour of silence being mixed in.
const JUMP: i64 = RATE * 10;
/// A microphone's time that's further than this from when its sound came isn't to be trusted: the
/// time it came is taken instead (1 s, in nanoseconds).
const IMPLAUSIBLE: i64 = 1_000_000_000;

/// The lanes of the mix: what the Mac plays, and the microphone.
pub const MAC: usize = 0;
pub const MICROPHONE: usize = 1;

/// Sound from one source: interleaved 48 kHz stereo, beginning `at` (nanoseconds on the host clock).
pub struct Piece {
    pub lane: usize,
    pub at: i64,
    pub samples: Vec<f32>,
}

/// Now on the host clock (`mach_absolute_time`, as CoreMedia has it), in nanoseconds: the clock
/// ScreenCaptureKit stamps its frames and sound with.
pub fn host_now() -> i64 {
    // SAFETY: the host clock is always there, and reading it has no requirements.
    nanos(unsafe { CMClock::host_time_clock().time() }).unwrap_or(0)
}

/// `t` in nanoseconds, if it's a time at all.
pub fn nanos(t: CMTime) -> Option<i64> {
    (t.flags.contains(CMTimeFlags::Valid) && t.timescale > 0).then(|| (t.value as i128 * 1_000_000_000 / t.timescale as i128) as i64)
}

/// Nanoseconds as frames of sound, to the nearest.
pub fn frames(ns: i64) -> i64 {
    ((ns as i128 * RATE as i128 + 500_000_000i128 * ns.signum() as i128) / 1_000_000_000) as i64
}

/// Puts the sources' sound on one timeline, measured in frames from the recording's start, and
/// mixes it. A source that has nothing for a while (the Mac plays nothing, a microphone that
/// sends nothing) counts as silence there.
pub struct Mixer {
    /// What each source has for the frames from `emitted` on, interleaved.
    lanes: Vec<VecDeque<f32>>,
    /// Frames already mixed.
    emitted: i64,
}

impl Mixer {
    pub fn new(sources: usize) -> Mixer {
        Mixer { lanes: vec![VecDeque::new(); sources], emitted: 0 }
    }

    /// Adds `samples` (interleaved stereo) to `source`, beginning at frame `at`. Within a few
    /// milliseconds of where its last piece ended, they follow on directly; otherwise silence
    /// fills the gap, or the part that overlaps what's there (or was mixed already) is left out.
    pub fn push(&mut self, source: usize, at: i64, samples: &[f32]) {
        let lane = &mut self.lanes[source];
        let end = self.emitted + (lane.len() / CHANNELS) as i64;
        let mut samples = samples;
        if at > end + JUMP {
            return;
        }
        if at > end + TOLERANCE {
            lane.extend(std::iter::repeat_n(0.0, (at - end) as usize * CHANNELS));
        } else if at + TOLERANCE < end || at < self.emitted {
            let skip = ((end - at).max(0) as usize * CHANNELS).min(samples.len());
            samples = &samples[skip..];
        }
        lane.extend(samples);
    }

    /// Mixes what's settled when it's `now` (in frames), as 16-bit stereo and the frame it begins
    /// at; None if there's nothing new yet.
    pub fn take(&mut self, now: i64) -> Option<(i64, Vec<i16>)> {
        self.mix_to(now - SLACK)
    }

    /// Mixes everything up to `end`, the end of the recording, and drops any later sound.
    pub fn finish(&mut self, end: i64) -> Option<(i64, Vec<i16>)> {
        let mixed = self.mix_to(end);
        self.lanes.iter_mut().for_each(VecDeque::clear);
        mixed
    }

    fn mix_to(&mut self, until: i64) -> Option<(i64, Vec<i16>)> {
        if until <= self.emitted {
            return None;
        }
        let start = self.emitted;
        let count = (until - start) as usize * CHANNELS;
        // A lane that runs out is silence from there.
        let mut sum = vec![0f32; count];
        for lane in &mut self.lanes {
            let have = count.min(lane.len());
            let (a, b) = lane.as_slices();
            let (a, b) = (&a[..have.min(a.len())], &b[..have - have.min(a.len())]);
            for (s, v) in sum.iter_mut().zip(a.iter().chain(b)) {
                *s += v;
            }
            lane.drain(..have);
        }
        let out = sum.into_iter().map(|s| (s.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16).collect();
        self.emitted = until;
        Some((start, out))
    }
}

/// How a piece of PCM is laid out, from its `AudioStreamBasicDescription`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pcm {
    pub rate: f64,
    pub channels: usize,
    /// Bits a sample: 16 or 32 as integers, 32 or 64 as floats.
    pub bits: u32,
    pub float: bool,
    /// One buffer with the channels' samples in turn, else a buffer a channel.
    pub interleaved: bool,
}

/// `buffers` of `pcm` as interleaved stereo at 48 kHz: one channel is heard on both sides; past two,
/// the first two are kept.
pub fn stereo(buffers: &[&[u8]], pcm: &Pcm) -> Result<Vec<f32>, String> {
    let bytes = (pcm.bits / 8) as usize;
    let read: fn(&[u8]) -> f32 = match (pcm.float, pcm.bits) {
        (true, 32) => |b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        (true, 64) => |b| f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        (false, 16) => |b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
        (false, 32) => |b| (i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 / 2_147_483_648.0) as f32,
        _ => return Err(format!("sound in {}-bit {} RSnip doesn't read", pcm.bits, if pcm.float { "floats" } else { "integers" })),
    };
    let wanted = if pcm.interleaved { 1 } else { pcm.channels };
    if pcm.channels == 0 || buffers.len() < wanted {
        return Err(format!("sound with {} channels in {} buffers", pcm.channels, buffers.len()));
    }
    let frames = if pcm.interleaved { buffers[0].len() / (bytes * pcm.channels) } else { buffers.iter().take(wanted).map(|b| b.len() / bytes).min().unwrap_or(0) };
    let sample = |frame: usize, channel: usize| {
        let (buffer, index) = if pcm.interleaved { (buffers[0], frame * pcm.channels + channel) } else { (buffers[channel], frame) };
        read(&buffer[index * bytes..][..bytes])
    };
    let right = if pcm.channels > 1 { 1 } else { 0 };
    let out: Vec<f32> = (0..frames).flat_map(|f| [sample(f, 0), sample(f, right)]).collect();
    Ok(if (pcm.rate - AUDIO_RATE as f64).abs() < 0.5 { out } else { resample(&out, pcm.rate) })
}

/// Interleaved stereo at `rate` as 48 kHz, straight lines between the samples: both sources are
/// asked for 48 kHz, so this is only for a device that won't.
fn resample(stereo: &[f32], rate: f64) -> Vec<f32> {
    let frames = stereo.len() / CHANNELS;
    if frames == 0 || rate <= 0.0 {
        return Vec::new();
    }
    let out = (frames as f64 * AUDIO_RATE as f64 / rate).round() as usize;
    let step = rate / AUDIO_RATE as f64;
    (0..out)
        .flat_map(|i| {
            let at = i as f64 * step;
            let (left, part) = ((at as usize).min(frames - 1), at.fract() as f32);
            let next = (left + 1).min(frames - 1);
            [0, 1].map(|c| stereo[left * 2 + c] * (1.0 - part) + stereo[next * 2 + c] * part)
        })
        .collect()
}

/// The sound in `sample` (ScreenCaptureKit's, or a microphone's) as interleaved 48 kHz stereo.
///
/// # Safety
/// `sample` has to be a sample buffer of linear PCM, as both sources give.
pub unsafe fn samples(sample: &CMSampleBuffer) -> Result<Vec<f32>, String> {
    let format = unsafe { sample.format_description() }.ok_or("sound without its format")?;
    // SAFETY: an audio format description's stream description, valid while it is.
    let asbd = unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(&format).as_ref() }.ok_or("sound without its format")?;
    if asbd.mFormatID != kAudioFormatLinearPCM || asbd.mFormatFlags & kAudioFormatFlagIsBigEndian != 0 {
        return Err("sound that isn't plain PCM".into());
    }
    let pcm = Pcm {
        rate: asbd.mSampleRate,
        channels: asbd.mChannelsPerFrame as usize,
        bits: asbd.mBitsPerChannel,
        float: asbd.mFormatFlags & kAudioFormatFlagIsFloat != 0,
        interleaved: asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved == 0,
    };
    // The list's size depends on the number of buffers: asked for first.
    let mut needed = 0usize;
    let flags = kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment;
    // SAFETY: only the size is written.
    let status = unsafe { sample.audio_buffer_list_with_retained_block_buffer(&mut needed, std::ptr::null_mut(), 0, None, None, flags, std::ptr::null_mut()) };
    if status != 0 || needed < std::mem::size_of::<AudioBufferList>() {
        return Err(format!("sound that couldn't be read ({status})"));
    }
    // u64s, so the list is aligned as it needs to be.
    let mut storage = vec![0u64; needed.div_ceil(8)];
    let list = storage.as_mut_ptr() as *mut AudioBufferList;
    let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
    // SAFETY: the list has the room asked for; the block buffer that holds the data is handed over
    // retained, and released when `_block` goes, after the data is read.
    let status = unsafe { sample.audio_buffer_list_with_retained_block_buffer(std::ptr::null_mut(), list, needed, None, None, flags, &mut block) };
    let _block = NonNull::new(block).map(|b| unsafe { CFRetained::from_raw(b) });
    if status != 0 {
        return Err(format!("sound that couldn't be read ({status})"));
    }
    // SAFETY: the list was filled in, with mNumberBuffers buffers from mBuffers on, each pointing
    // at mDataByteSize bytes in the block buffer.
    let buffers: Vec<&[u8]> = unsafe {
        let count = (*list).mNumberBuffers as usize;
        let first = std::ptr::addr_of!((*list).mBuffers) as *const AudioBuffer;
        (0..count)
            .map(|i| {
                let b = &*first.add(i);
                if b.mData.is_null() {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(b.mData as *const u8, b.mDataByteSize as usize)
                }
            })
            .collect()
    };
    stereo(&buffers, &pcm)
}

/// Whether RSnip may use the microphones, as macOS has it now. Asking doesn't show anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Allowed,
    Refused,
    /// Not RSnip's or the user's to decide (a managed Mac).
    Restricted,
    /// Nobody has been asked yet: macOS asks when the microphone is first used.
    NotAsked,
}

/// See `Permission`.
pub fn microphone_permission() -> Permission {
    // SAFETY: AVMediaTypeAudio is a media type it takes; this only reads the setting.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(media_audio()) } {
        AVAuthorizationStatus::Authorized => Permission::Allowed,
        AVAuthorizationStatus::Denied => Permission::Refused,
        AVAuthorizationStatus::Restricted => Permission::Restricted,
        _ => Permission::NotAsked,
    }
}

/// Asks macOS for the microphone if nobody has been asked yet, which shows its prompt, and waits
/// up to `wait` for the answer (a recording that wants the microphone asks before it starts). The
/// permission as it is then: still `NotAsked` if nobody answered in time.
pub fn ask_for_microphone(wait: std::time::Duration) -> Permission {
    if microphone_permission() != Permission::NotAsked {
        return microphone_permission();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let handler = block2::RcBlock::new(move |_allowed: objc2::runtime::Bool| {
        let _ = tx.send(());
    });
    // SAFETY: audio is a media type it takes; the handler takes the argument it's given.
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(media_audio(), &handler) };
    let _ = rx.recv_timeout(wait);
    microphone_permission()
}

fn media_audio() -> &'static NSString {
    // SAFETY: a constant AVFoundation always has.
    unsafe { AVMediaTypeAudio }.expect("AVFoundation's constants are there")
}

/// Why a recording goes ahead without the microphone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// "Default microphone", and there's none.
    NoneFound,
    /// The one chosen in Settings isn't there.
    NotConnected,
    Refused,
    Restricted,
    NotAsked,
    /// It was there and allowed, but wouldn't start: why.
    Failed(String),
}

/// Where macOS lets RSnip use the microphone.
const ALLOW: &str = "Allow RSnip, or the app it was started from, under System Settings > Privacy & Security > Microphone.";

impl Problem {
    /// What the recording's note says.
    pub fn note(&self) -> String {
        match self {
            Problem::NoneFound => "No microphone was found, so it was recorded without one.".into(),
            Problem::NotConnected => "The chosen microphone isn't connected, so it was recorded without one.".into(),
            Problem::Refused => format!("macOS didn't let RSnip use the microphone, so it was recorded without it. {ALLOW}"),
            Problem::Restricted => "This Mac's restrictions don't let RSnip use the microphone, so it was recorded without it.".into(),
            Problem::NotAsked => "macOS hasn't been asked to let RSnip use the microphone, so it was recorded without it.".into(),
            Problem::Failed(why) => format!("Couldn't use the microphone ({why}), so it was recorded without it."),
        }
    }
}

/// The microphone to record for `device` (None for the default one), given the permission and a
/// way to `find` a device (None for the default one): looked for first, so a Mac with none says
/// so whatever the permission.
fn choose<D>(device: Option<&str>, permission: Permission, find: impl Fn(Option<&str>) -> Option<D>) -> Result<D, Problem> {
    let found = find(device).ok_or(if device.is_some() { Problem::NotConnected } else { Problem::NoneFound })?;
    match permission {
        Permission::Allowed => Ok(found),
        Permission::Refused => Err(Problem::Refused),
        Permission::Restricted => Err(Problem::Restricted),
        Permission::NotAsked => Err(Problem::NotAsked),
    }
}

/// The microphones (and other sound inputs) connected, as their unique ids and names. Listing
/// them asks nothing of the user.
pub fn microphones() -> Vec<(String, String)> {
    devices().iter().map(|d| unsafe { (d.uniqueID().to_string(), d.localizedName().to_string()) }).collect()
}

fn devices() -> Retained<NSArray<AVCaptureDevice>> {
    // SAFETY: the device types are AVFoundation's constants (macOS 14 has both), and audio is a
    // media type the discovery session takes.
    unsafe {
        let types = NSArray::from_slice(&[AVCaptureDeviceTypeMicrophone, AVCaptureDeviceTypeExternal]);
        AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(&types, Some(media_audio()), AVCaptureDevicePosition::Unspecified).devices()
    }
}

/// `device`'s capture device (the default microphone for None), if it's connected.
fn find(device: Option<&str>) -> Option<Retained<AVCaptureDevice>> {
    // SAFETY: plain lookups.
    unsafe {
        match device {
            Some(id) => AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(id)).filter(|d| d.hasMediaType(media_audio())),
            None => AVCaptureDevice::defaultDeviceWithMediaType(media_audio()),
        }
    }
}

/// The session's clock, which it stamps the sound with, to turn its times into the host clock's.
struct Clock(Retained<CMClock>);

// SAFETY: CoreMedia's clocks may be read from any thread.
unsafe impl Send for Clock {}

/// What the microphone's delegate holds.
pub struct Ivars {
    sink: Mutex<Option<Sender<Piece>>>,
    clock: Mutex<Option<Clock>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this has no Drop.
    #[unsafe(super(NSObject))]
    #[name = "RSnipMicrophoneOutput"]
    #[ivars = Ivars]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl AVCaptureAudioDataOutputSampleBufferDelegate for Output {
        /// Called on the session's queue with each piece of sound.
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn captured(&self, _output: &AVCaptureOutput, sample: &CMSampleBuffer, _connection: &AVCaptureConnection) {
            let arrived = host_now();
            // SAFETY: the output was asked for linear PCM (see `Microphone::start`).
            let Ok(samples) = (unsafe { samples(sample) }) else { return };
            let length = samples.len() as i64 / CHANNELS as i64 * 1_000_000_000 / RATE;
            // SAFETY: plain getters on the sample buffer and the clocks.
            let stamped = unsafe {
                let pts = sample.presentation_time_stamp();
                match &*self.ivars().clock.lock().unwrap() {
                    Some(clock) => nanos(CMSyncConvertTime(pts, &clock.0, &CMClock::host_time_clock())),
                    None => nanos(pts),
                }
            };
            let at = plausible(stamped, arrived, length);
            if let Some(sink) = &*self.ivars().sink.lock().unwrap() {
                let _ = sink.send(Piece { lane: MICROPHONE, at, samples });
            }
        }
    }
);

/// When a piece `length` ns long that came at `arrived` began: its own time, `stamped`, unless
/// that's missing or too far from when it came to be right.
fn plausible(stamped: Option<i64>, arrived: i64, length: i64) -> i64 {
    let guess = arrived - length;
    stamped.filter(|t| (t - guess).abs() <= IMPLAUSIBLE).unwrap_or(guess)
}

/// A microphone being recorded.
pub struct Microphone {
    session: Retained<AVCaptureSession>,
    output: Retained<Output>,
    _queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: an AVCaptureSession may be started and stopped from any thread (Apple suggests a
// thread other than the main one), and the delegate's state is behind mutexes.
unsafe impl Send for Microphone {}

impl Microphone {
    /// Starts recording `device` (the default microphone for None) into `sink`, on the
    /// microphone's lane. If it can't be, why (see `Problem::note`). It asks the user nothing: a
    /// permission not given yet is a problem like a refused one.
    pub fn start(device: Option<&str>, sink: Sender<Piece>) -> Result<Microphone, Problem> {
        let device = choose(device, microphone_permission(), find)?;
        let failed = |why: String| Problem::Failed(why);
        // SAFETY: the session is configured as AVFoundation documents, with a serial queue for
        // the delegate, and the permission is there, so nothing prompts.
        unsafe {
            let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device).map_err(|e| failed(e.localizedDescription().to_string()))?;
            let session = AVCaptureSession::new();
            session.beginConfiguration();
            if !session.canAddInput(&input) {
                session.commitConfiguration();
                return Err(failed("macOS wouldn't record from it".into()));
            }
            session.addInput(&input);
            let output = AVCaptureAudioDataOutput::new();
            output.setAudioSettings(Some(&pcm_settings()));
            let queue = DispatchQueue::new("io.github.dhiorns15.RSnip.microphone", DispatchQueueAttr::SERIAL);
            let delegate: Retained<Output> = msg_send![super(Output::alloc().set_ivars(Ivars { sink: Mutex::new(Some(sink)), clock: Mutex::new(None) })), init];
            output.setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&*delegate)), Some(&queue));
            if !session.canAddOutput(&output) {
                session.commitConfiguration();
                return Err(failed("macOS wouldn't give its sound".into()));
            }
            session.addOutput(&output);
            session.commitConfiguration();
            // It waits until it's running, or has failed to.
            session.startRunning();
            if !session.isRunning() {
                return Err(failed("it didn't start".into()));
            }
            *delegate.ivars().clock.lock().unwrap() = session.synchronizationClock().map(Clock);
            Ok(Microphone { session, output: delegate, _queue: queue })
        }
    }

    /// Stops it, and lets go of the sink, so the recorder knows there's no more from it.
    pub fn stop(self) {
        // SAFETY: stopping waits until it has stopped; no more sound comes after that.
        unsafe { self.session.stopRunning() };
        self.output.ivars().sink.lock().unwrap().take();
    }
}

/// What the microphone's sound is asked for as: 48 kHz stereo 32-bit floats, interleaved, as
/// ScreenCaptureKit's is mixed with.
fn pcm_settings() -> Retained<NSDictionary<NSString, AnyObject>> {
    let key = |k: Option<&'static NSString>| k.expect("AVFoundation's constants are there");
    // SAFETY: AVFAudio's constant keys.
    unsafe {
        let (format, rate, channels, bits, yes, no) = (
            NSNumber::new_u32(kAudioFormatLinearPCM),
            NSNumber::new_f64(AUDIO_RATE as f64),
            NSNumber::new_u32(AUDIO_CHANNELS),
            NSNumber::new_u32(32),
            NSNumber::new_bool(true),
            NSNumber::new_bool(false),
        );
        let entries: [(&NSString, &AnyObject); 7] = [
            (key(AVFormatIDKey), &format),
            (key(AVSampleRateKey), &rate),
            (key(AVNumberOfChannelsKey), &channels),
            (key(AVLinearPCMBitDepthKey), &bits),
            (key(AVLinearPCMIsFloatKey), &yes),
            (key(AVLinearPCMIsNonInterleaved), &no),
            (key(AVLinearPCMIsBigEndianKey), &no),
        ];
        let (keys, values): (Vec<&NSString>, Vec<&AnyObject>) = entries.into_iter().unzip();
        NSDictionary::from_slices(&keys, &values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo_at(frames: usize, level: f32) -> Vec<f32> {
        vec![level; frames * CHANNELS]
    }

    #[test]
    fn a_gap_is_filled_with_silence() {
        let mut mixer = Mixer::new(1);
        mixer.push(0, 0, &stereo_at(100, 0.5));
        // 1000 frames later than it should follow on: well past the tolerance.
        mixer.push(0, 1100, &stereo_at(100, 0.5));
        let (start, out) = mixer.finish(1200).unwrap();
        assert_eq!(start, 0);
        assert_eq!(out.len(), 1200 * CHANNELS);
        assert!(out[..200].iter().all(|&s| s > 0) && out[200..2200].iter().all(|&s| s == 0) && out[2200..].iter().all(|&s| s > 0));
    }

    #[test]
    fn sources_are_summed_and_clipped() {
        let mut mixer = Mixer::new(2);
        mixer.push(MAC, 0, &stereo_at(10, 0.25));
        mixer.push(MICROPHONE, 0, &stereo_at(10, 0.5));
        let (_, out) = mixer.finish(20).unwrap();
        assert!(out[..20].iter().all(|&s| s == (0.75 * i16::MAX as f32).round() as i16), "{:?}", &out[..4]);
        assert!(out[20..].iter().all(|&s| s == 0), "the rest is silence");
        let mut loud = Mixer::new(2);
        loud.push(MAC, 0, &stereo_at(10, 0.8));
        loud.push(MICROPHONE, 0, &stereo_at(10, 0.8));
        loud.push(MAC, 10, &stereo_at(10, -0.9));
        loud.push(MICROPHONE, 10, &stereo_at(10, -0.9));
        let (_, out) = loud.finish(20).unwrap();
        assert!(out[..20].iter().all(|&s| s == i16::MAX) && out[20..].iter().all(|&s| s == -i16::MAX), "clipped, not wrapped round");
    }

    #[test]
    fn a_silent_source_is_silence() {
        let mut mixer = Mixer::new(2);
        mixer.push(MAC, 0, &stereo_at(RATE as usize, 0.5));
        // The microphone sends nothing at all.
        let (_, out) = mixer.finish(RATE).unwrap();
        assert!(out.iter().all(|&s| s == (0.5 * i16::MAX as f32).round() as i16));
    }

    #[test]
    fn a_source_can_start_late_and_stop_early() {
        let mut mixer = Mixer::new(2);
        // The Mac's sound all the way; the microphone from 1 s to 2 s of 3.
        for second in 0..3 {
            mixer.push(MAC, second * RATE, &stereo_at(RATE as usize, 0.25));
        }
        mixer.push(MICROPHONE, RATE, &stereo_at(RATE as usize, 0.5));
        let (_, out) = mixer.finish(3 * RATE).unwrap();
        let level = |second: usize| out[second * RATE as usize * CHANNELS];
        assert_eq!(out.len(), 3 * RATE as usize * CHANNELS);
        assert_eq!((level(0), level(1), level(2)), (8192, 24575, 8192));
    }

    #[test]
    fn mixing_waits_for_late_sound() {
        let mut mixer = Mixer::new(1);
        mixer.push(0, 0, &stereo_at(RATE as usize, 0.5));
        // At 1 s only up to the slack before now is mixed.
        let (start, out) = mixer.take(RATE).unwrap();
        assert_eq!((start, out.len()), (0, (RATE - SLACK) as usize * CHANNELS));
        assert_eq!(mixer.take(RATE), None, "nothing new");
        // What comes within the slack is still in time.
        mixer.push(0, RATE, &stereo_at(100, 0.5));
        let (start, out) = mixer.take(RATE + SLACK + 100).unwrap();
        assert_eq!(start, RATE - SLACK);
        assert!(out.iter().all(|&s| s > 0));
    }

    #[test]
    fn small_wobbles_follow_on_but_overlaps_are_cut() {
        let mut mixer = Mixer::new(1);
        mixer.push(0, 0, &stereo_at(480, 0.5));
        // 5 ms late, and 5 ms early: both just follow on.
        mixer.push(0, 480 + 240, &stereo_at(480, 0.5));
        mixer.push(0, 960 - 240, &stereo_at(480, 0.5));
        assert_eq!(mixer.lanes[0].len() / CHANNELS, 1440);
        // 100 ms of overlap: that much is left out.
        mixer.push(0, 1440 - 4800, &stereo_at(9600, 0.5));
        assert_eq!(mixer.lanes[0].len() / CHANNELS, 1440 + 4800);
        // Sound from before what's mixed already is dropped.
        let _ = mixer.finish(6240);
        let mut mixer = Mixer::new(1);
        let _ = mixer.take(RATE + SLACK);
        mixer.push(0, 0, &stereo_at(100, 0.5));
        assert!(mixer.lanes[0].is_empty());
    }

    #[test]
    fn sound_from_far_ahead_is_dropped() {
        let mut mixer = Mixer::new(1);
        mixer.push(0, JUMP + TOLERANCE + 1, &stereo_at(100, 0.5));
        assert!(mixer.lanes[0].is_empty());
    }

    /// An hour of sound in 100 ms pieces whose times wobble by a few milliseconds, with a silent
    /// minute part way, and a microphone that sends only now and then: the mix follows on with no
    /// gap or overlap, and ends where it should.
    #[test]
    fn an_hour_stays_in_step() {
        let mut mixer = Mixer::new(2);
        let piece = (RATE / 10) as usize;
        let sound = stereo_at(piece, 0.25);
        let mut next = 0;
        let (mut total, mut wobble) = (0i64, 0i64);
        for i in 0..36_000i64 {
            let at = i * piece as i64;
            wobble = (wobble * 7 + 13) % 97 - 48;
            if !(18_000..18_600).contains(&i) {
                mixer.push(MAC, at + wobble, &sound);
            }
            // Ten seconds of every five minutes, and at the end.
            if i % 3000 < 100 || i >= 35_990 {
                mixer.push(MICROPHONE, at - wobble, &sound);
            }
            if let Some((start, out)) = mixer.take(at) {
                assert_eq!(start, next, "follows on");
                next = start + (out.len() / CHANNELS) as i64;
                total += out.len() as i64;
            }
        }
        let (start, out) = mixer.finish(3600 * RATE).unwrap();
        assert_eq!(start, next);
        total += out.len() as i64;
        assert_eq!(total, 3600 * RATE * CHANNELS as i64, "an hour exactly");
        // Both sources to the end, but for the last few milliseconds, which one may not reach.
        assert!(out[..out.len() - 200 * CHANNELS].iter().all(|&s| s == 16384), "both sources at the end: {:?}", &out[..4]);
        let mut mixer = Mixer::new(1);
        mixer.push(0, 0, &stereo_at(piece, 0.25));
        assert_eq!(mixer.finish(piece as i64 * 3).unwrap().1.len(), piece * 3 * CHANNELS, "padded to the end");
    }

    fn bytes<T: Copy>(values: &[T], to: fn(T) -> Vec<u8>) -> Vec<u8> {
        values.iter().flat_map(|&v| to(v)).collect()
    }

    #[test]
    fn non_interleaved_floats_become_interleaved_stereo() {
        // As ScreenCaptureKit sends it: a buffer a channel.
        let left = bytes(&[0.5f32, -0.5, 1.0], |v| v.to_le_bytes().to_vec());
        let right = bytes(&[0.25f32, 0.0, -1.0], |v| v.to_le_bytes().to_vec());
        let pcm = Pcm { rate: 48_000.0, channels: 2, bits: 32, float: true, interleaved: false };
        assert_eq!(stereo(&[&left, &right], &pcm).unwrap(), vec![0.5, 0.25, -0.5, 0.0, 1.0, -1.0]);
        // And from there to 16 bits in the mix.
        let mut mixer = Mixer::new(1);
        mixer.push(0, 0, &stereo(&[&left, &right], &pcm).unwrap());
        assert_eq!(mixer.finish(3).unwrap().1, vec![16384, 8192, -16384, 0, 32767, -32767]);
    }

    #[test]
    fn other_layouts_are_read_too() {
        let interleaved = bytes(&[0.5f32, 0.25, -0.5, 0.0], |v| v.to_le_bytes().to_vec());
        let pcm = Pcm { rate: 48_000.0, channels: 2, bits: 32, float: true, interleaved: true };
        assert_eq!(stereo(&[&interleaved], &pcm).unwrap(), vec![0.5, 0.25, -0.5, 0.0]);
        // One channel is heard on both sides.
        let mono = bytes(&[16384i16, -32768], |v| v.to_le_bytes().to_vec());
        let pcm = Pcm { rate: 48_000.0, channels: 1, bits: 16, float: false, interleaved: true };
        assert_eq!(stereo(&[&mono], &pcm).unwrap(), vec![0.5, 0.5, -1.0, -1.0]);
        // Past two channels, the first two.
        let four = bytes(&[i32::MAX / 2 + 1, 0, 7, 7], |v| v.to_le_bytes().to_vec());
        let pcm = Pcm { rate: 48_000.0, channels: 4, bits: 32, float: false, interleaved: true };
        assert_eq!(stereo(&[&four], &pcm).unwrap(), vec![0.5, 0.0]);
        let pcm = Pcm { rate: 48_000.0, channels: 2, bits: 24, float: false, interleaved: true };
        assert!(stereo(&[&four], &pcm).is_err(), "24-bit isn't read");
        let pcm = Pcm { rate: 48_000.0, channels: 2, bits: 32, float: true, interleaved: false };
        assert!(stereo(&[&interleaved], &pcm).is_err(), "a buffer a channel, but one buffer");
        // Another rate comes out at 48 kHz.
        let slow = vec![0u8; 441 * 4 * 2];
        let pcm = Pcm { rate: 44_100.0, channels: 2, bits: 32, float: true, interleaved: true };
        assert_eq!(stereo(&[&slow], &pcm).unwrap().len(), 480 * 2);
    }

    #[test]
    fn says_why_there_is_no_microphone() {
        let some = |_: Option<&str>| Some(());
        let none = |_: Option<&str>| None::<()>;
        assert_eq!(choose(None, Permission::Allowed, some), Ok(()));
        assert_eq!(choose(None, Permission::Allowed, none), Err(Problem::NoneFound));
        assert_eq!(choose(Some("usb"), Permission::Allowed, none), Err(Problem::NotConnected));
        assert_eq!(choose(None, Permission::Refused, none), Err(Problem::NoneFound), "none at all comes first");
        assert_eq!(choose(Some("usb"), Permission::Refused, some), Err(Problem::Refused));
        assert_eq!(choose(None, Permission::Restricted, some), Err(Problem::Restricted));
        assert_eq!(choose(None, Permission::NotAsked, some), Err(Problem::NotAsked));

        assert_eq!(Problem::NoneFound.note(), "No microphone was found, so it was recorded without one.");
        assert_eq!(Problem::NotConnected.note(), "The chosen microphone isn't connected, so it was recorded without one.");
        assert_eq!(
            Problem::Refused.note(),
            "macOS didn't let RSnip use the microphone, so it was recorded without it. Allow RSnip, or the app it was started from, under System Settings > Privacy & Security > Microphone."
        );
        assert_eq!(Problem::Restricted.note(), "This Mac's restrictions don't let RSnip use the microphone, so it was recorded without it.");
        assert_eq!(Problem::NotAsked.note(), "macOS hasn't been asked to let RSnip use the microphone, so it was recorded without it.");
        assert_eq!(Problem::Failed("it's in use".into()).note(), "Couldn't use the microphone (it's in use), so it was recorded without it.");
    }

    #[test]
    fn a_microphones_time_is_trusted_unless_its_far_off() {
        let ms = 1_000_000;
        assert_eq!(plausible(Some(1000 * ms), 1030 * ms, 20 * ms), 1000 * ms);
        assert_eq!(plausible(None, 1030 * ms, 20 * ms), 1010 * ms);
        assert_eq!(plausible(Some(5 * ms), 5000 * ms, 20 * ms), 4980 * ms, "a clock that isn't the host's");
    }

    #[test]
    fn times_turn_into_frames() {
        assert_eq!(frames(1_000_000_000), RATE);
        assert_eq!(frames(-1_000_000_000), -RATE);
        assert_eq!(frames(10_416), 0);
        assert_eq!(frames(10_417), 1, "to the nearest");
        assert_eq!(nanos(unsafe { CMTime::new(3, 30) }), Some(100_000_000));
        let now = host_now();
        assert!(now > 0 && host_now() >= now);
    }

    /// Asks macOS for the microphone, which shows its prompt the first time (for a person to
    /// answer: run it by hand, once), as a recording that wants one does before it starts.
    #[test]
    #[ignore = "shows the microphone permission prompt"]
    fn asks_for_the_microphone() {
        if microphone_permission() != Permission::NotAsked {
            return eprintln!("asked already: {:?}", microphone_permission());
        }
        let now = ask_for_microphone(std::time::Duration::from_secs(300));
        assert_ne!(now, Permission::NotAsked, "an answer within five minutes");
        eprintln!("now {now:?}");
    }

    /// Lists the microphones without asking the user anything, and without a microphone or the
    /// permission (a hosted Mac has neither): the permission is only read.
    #[test]
    fn lists_microphones_without_asking() {
        let listed = microphones();
        assert!(listed.iter().all(|(id, name)| !id.is_empty() && !name.is_empty()), "{listed:?}");
        let _ = microphone_permission();
    }
}
