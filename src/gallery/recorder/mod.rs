//! Recording the screen: what every system's recorder shares (the format chosen in Settings, the
//! area, the finished file and RSnip's own GIF encoder), and the recorder itself, GStreamer's on
//! Linux (see `gst`) and ScreenCaptureKit's on macOS (see `sck`).

use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[cfg(not(any(windows, target_os = "macos")))]
mod gst;
#[cfg(not(any(windows, target_os = "macos")))]
pub use gst::*;
#[cfg(target_os = "macos")]
mod sck;
#[cfg(target_os = "macos")]
pub use sck::*;

/// GIFs are bigger and slower to encode per frame, so they keep to this.
#[cfg_attr(target_os = "macos", allow(dead_code))]
const GIF_FPS: u32 = 12;
/// Recordings stop on their own after this long, as on Windows.
pub const MAX_LENGTH: Duration = Duration::from_secs(30 * 60);

/// What recordings are saved as (see Settings → Recording).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Format {
    pub gif: bool,
    pub hevc: bool,
    pub fps: u32,
    /// Record what the computer plays: none, the default output's, or the output whose monitor has
    /// this name in PulseAudio.
    pub sound: Option<Option<String>>,
    /// Record a microphone: none, the default one, or the one with this name in PulseAudio.
    pub microphone: Option<Option<String>>,
    /// Show the camera on top while recording (see `camera`): none, the first one, or the one with
    /// this device path.
    pub camera: Option<Option<String>>,
}

/// A part of the frame to record, in its pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// A finished recording, and anything worth saying about how it was made.
pub struct Recorded {
    pub path: PathBuf,
    pub note: Option<String>,
}

/// Encodes raw RGBA frames of `size` into a looping GIF. Encoding is slower than the frames come,
/// so it takes the newest one each time and shows each for as long as it was on screen, as on
/// Windows (see `encode::Gif`).
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn write_gif(mut frames: impl Read + Send + 'static, file: std::fs::File, size: (u32, u32)) -> Result<(), String> {
    use std::sync::{Arc, Condvar, Mutex};
    let (w, h) = (size.0 as u16, size.1 as u16);
    let mut encoder = gif::Encoder::new(std::io::BufWriter::new(file), w, h, &[]).map_err(|e| e.to_string())?;
    encoder.set_repeat(gif::Repeat::Infinite).map_err(|e| e.to_string())?;

    // The newest frame and when it came, and whether the pipeline has finished.
    let newest = Arc::new((Mutex::new((None::<(Vec<u8>, Instant)>, false)), Condvar::new()));
    let reader = newest.clone();
    let len = size.0 as usize * size.1 as usize * 4;
    std::thread::spawn(move || {
        let (slot, ready) = &*reader;
        loop {
            let mut buffer = vec![0; len];
            let read = frames.read_exact(&mut buffer).is_ok();
            let mut slot = slot.lock().unwrap();
            if read {
                slot.0 = Some((buffer, Instant::now()));
            } else {
                slot.1 = true;
            }
            ready.notify_one();
            if !read {
                break;
            }
        }
    });

    let delay = |d: Duration| ((d.as_millis() + 5) / 10).clamp(2, u16::MAX as u128) as u16;
    let mut pending: Option<(gif::Frame<'static>, Instant)> = None;
    loop {
        let (slot, ready) = &*newest;
        let next = {
            let mut slot = ready.wait_while(slot.lock().unwrap(), |s| s.0.is_none() && !s.1).unwrap();
            slot.0.take()
        };
        let Some((mut rgba, at)) = next else { break };
        if let Some((mut frame, shown)) = pending.take() {
            frame.delay = delay(at - shown);
            encoder.write_frame(&frame).map_err(|e| format!("Couldn't write the GIF: {e}"))?;
        }
        // Speed 10 of 30: much faster quantising than the default, still good for screen content.
        pending = Some((gif::Frame::from_rgba_speed(w, h, &mut rgba, 10), at));
    }
    if let Some((mut frame, _)) = pending {
        frame.delay = delay(Duration::from_secs(1) / GIF_FPS);
        encoder.write_frame(&frame).map_err(|e| format!("Couldn't write the GIF: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gifs_get_every_frame() {
        let (w, h) = (8, 6);
        let raw: Vec<u8> = (0..3).flat_map(|i| std::iter::repeat_n([i * 80, 0, 0, 255], w * h).flatten()).collect();
        let path = std::env::temp_dir().join(format!("rsnip-gif-{}.gif", std::process::id()));
        // Frames that come slowly, so each is encoded.
        struct Slow(std::io::Cursor<Vec<u8>>);
        impl Read for Slow {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                std::thread::sleep(Duration::from_millis(30));
                self.0.read(buf)
            }
        }
        let started = Instant::now();
        write_gif(Slow(std::io::Cursor::new(raw)), std::fs::File::create(&path).unwrap(), (w as u32, h as u32)).unwrap();
        // In hundredths of a second, as a GIF's delays are.
        let took = (started.elapsed().as_millis() / 10) as u16;
        let mut decoder = gif::DecodeOptions::new().read_info(std::fs::File::open(&path).unwrap()).unwrap();
        let mut delays = Vec::new();
        while let Some(frame) = decoder.read_next_frame().unwrap() {
            delays.push(frame.delay);
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(delays.len(), 3);
        // No less than the 30 ms it was read after, and no more than it all took: on a busy machine
        // (a hosted Mac, say) the frames come further apart than they were sent.
        assert!(delays[0] >= 2 && delays[0] + delays[1] <= took + 2, "about as long as it was shown: {delays:?} in {took}");
        assert_eq!(delays[2], 8, "the last gets a frame's time");
    }
}
