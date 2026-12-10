//! On Linux, screenshots come from the desktop's own tool, which saves them to the Pictures
//! folder's Screenshots whatever RSnip's folder is. When RSnip's is another, new ones are moved
//! into it as they're taken (Settings → Library & editor), so the library finds them there. Both
//! the background icon and the library do it; whichever gets to a file first moves it.
//!
//! On macOS they come from macOS's own screenshot tool, which saves to the Desktop (or the folder
//! chosen in its Options), and so do its screen recordings (QuickTime movies). Only the files
//! macOS marked as screenshots or recordings it made are ever moved from there (see
//! `platform::is_screen_capture`), a recording only once it's finished (see `finished`), and it's
//! off unless turned on.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::options;

/// How long a new file is left alone, so it isn't moved while it's still being written. A
/// recording can be written for far longer, and with nothing written for a while (macOS adds no
/// frame while the screen is still), so on macOS one is also left until it's finished.
const SETTLE: Duration = Duration::from_secs(1);

/// Moves new screenshots and recordings from `from` (the desktop's folder) into `to`, if that's
/// another folder and it's turned on; `setting` and `set_setting` are RSnip's settings. Only what
/// was taken since it was turned on moves: what was there before is for "Move them here". Returns
/// how many moved.
pub fn run(from: &Path, to: &Path, setting: impl Fn(&str) -> Option<u32>, set_setting: impl Fn(&str, u32)) -> usize {
    if from == to || !options::BRING_IN_SCREENSHOTS.read(&setting) || !from.is_dir() {
        return 0;
    }
    let now = SystemTime::now();
    let Some(since) = setting(options::BRING_IN_SINCE) else {
        // The first time: from now on.
        set_setting(options::BRING_IN_SINCE, now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32));
        return 0;
    };
    bring_in(from, to, UNIX_EPOCH + Duration::from_secs(since.into()), now)
}

/// Moves what in `from` was modified at or after `since`, and not in the last second, into `to`.
/// On macOS, only what macOS marked as a screenshot or recording of its own (nothing else on the
/// Desktop), and a recording only once it's finished.
fn bring_in(from: &Path, to: &Path, since: SystemTime, now: SystemTime) -> usize {
    let mut moved = 0;
    for path in super::library_files(from) {
        #[cfg(target_os = "macos")]
        if !super::platform::is_screen_capture(&path) {
            continue;
        }
        let Ok(modified) = std::fs::metadata(&path).and_then(|m| m.modified()) else { continue };
        if modified < since || now.duration_since(modified).unwrap_or_default() < SETTLE {
            continue;
        }
        #[cfg(target_os = "macos")]
        if matches!(super::player::Kind::of(&path), Some(super::player::Kind::Mov | super::player::Kind::Mp4)) && !finished(&path) {
            continue;
        }
        if std::fs::create_dir_all(to).is_ok() && super::doc::move_shot(&path, to) == Ok(super::doc::Moved::Moved) {
            moved += 1;
        }
    }
    moved
}

/// The biggest index `finished` reads, far past an hour-long recording's (a few MB).
#[cfg(target_os = "macos")]
const MAX_INDEX: u64 = 256 << 20;

/// Whether the QuickTime movie or MP4 at `path` is finished: its boxes run exactly to its end, and
/// one is its index (`moov`), which isn't a fragmented movie's (`mvex`: written first and added to
/// as the recording goes on). While AVFoundation writes one, its data runs to the end of the file
/// with no index after it, as that's written last; moving it then would leave the recording
/// half-written, or, onto another drive, lose the rest of it.
#[cfg(target_os = "macos")]
fn finished(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let Ok(len) = file.metadata().map(|m| m.len()) else { return false };
    let (mut at, mut index) = (0u64, false);
    while at < len {
        let mut head = [0u8; 16];
        if file.seek(SeekFrom::Start(at)).and_then(|_| file.read_exact(&mut head[..8])).is_err() {
            return false;
        }
        let (size, header) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            // "To the end of the file": what's written before the length of the data is known.
            0 => return false,
            1 => match file.read_exact(&mut head[8..]) {
                Ok(()) => (u64::from_be_bytes([head[8], head[9], head[10], head[11], head[12], head[13], head[14], head[15]]), 16),
                Err(_) => return false,
            },
            n => (n as u64, 8),
        };
        if size < header || size > len - at {
            return false;
        }
        if &head[4..8] == b"moov" {
            if size - header > MAX_INDEX {
                return false;
            }
            let mut moov = vec![0u8; (size - header) as usize];
            if file.read_exact(&mut moov).is_err() || fragmented(&moov) {
                return false;
            }
            index = true;
        }
        at += size;
    }
    index
}

/// Whether the boxes in `moov` include `mvex`, which a fragmented movie's index has.
#[cfg(target_os = "macos")]
fn fragmented(moov: &[u8]) -> bool {
    let mut at = 0usize;
    while let Some(head) = moov.get(at..at + 8) {
        if &head[4..8] == b"mvex" {
            return true;
        }
        let size = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            // Its length is in the next 8 bytes.
            1 => moov.get(at + 8..at + 16).map_or(0, |big| u64::from_be_bytes(big.try_into().unwrap_or_default())),
            // To the end: there are no more after it.
            n => n as u64,
        };
        match usize::try_from(size) {
            Ok(n) if n >= 8 => at = at.saturating_add(n),
            _ => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn brings_in_whats_new_once_its_written() {
        let root = super::super::tests::sandbox_dir("bring-in");
        let (desktop, rsnip) = (root.join("Pictures/Screenshots"), root.join("RSnip"));
        std::fs::create_dir_all(&desktop).unwrap();
        let at = |secs: u64| UNIX_EPOCH + Duration::from_secs(secs);
        let shot = |name: &str, secs: u64| {
            std::fs::write(desktop.join(name), b"png").unwrap();
            std::fs::File::options().write(true).open(desktop.join(name)).unwrap().set_modified(at(secs)).unwrap();
        };
        shot("Screenshot from before.png", 1_000);
        shot("Screenshot from now.png", 2_000);
        shot("Screenshot being written.png", 2_010);
        std::fs::write(desktop.join("notes.txt"), b"not a screenshot").unwrap();
        assert_eq!(bring_in(&desktop, &rsnip, at(1_500), at(2_010)), 1);
        assert!(rsnip.join("Screenshot from now.png").exists());
        assert!(desktop.join("Screenshot from before.png").exists(), "taken before it was turned on");
        assert!(desktop.join("Screenshot being written.png").exists(), "not finished yet");
        assert!(desktop.join("notes.txt").exists());
        assert_eq!(bring_in(&desktop, &rsnip, at(1_500), at(2_012)), 1, "once it's settled");
    }

    /// On macOS only what macOS marked as its own screenshot moves, if it's new: never anything
    /// else on the Desktop. (Its screen recordings are for the test after this one.)
    #[cfg(target_os = "macos")]
    #[test]
    fn brings_in_only_what_macos_marked_as_its_screenshots() {
        use super::super::platform::{mark_as_screen_capture, TRUE_PLIST};
        let root = super::super::tests::sandbox_dir("bring-in-mac");
        let (desktop, rsnip) = (root.join("Desktop"), root.join("RSnip"));
        std::fs::create_dir_all(&desktop).unwrap();
        let at = |secs: u64| UNIX_EPOCH + Duration::from_secs(secs);
        let file = |name: &str, secs: u64, marked: bool| {
            let path = desktop.join(name);
            std::fs::write(&path, b"png").unwrap();
            if marked {
                mark_as_screen_capture(&path, TRUE_PLIST);
            }
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(at(secs)).unwrap();
        };
        file("Screenshot 2026-11-28 at 10.15.32.png", 2_000, true);
        file("Screenshot 2026-11-28 at 10.15.33.png", 2_000, false);
        file("Screenshot 2026-11-28 at 09.00.00.png", 1_000, true);
        file("holiday.jpg", 2_000, false);
        file("notes.txt", 2_000, true);
        assert_eq!(bring_in(&desktop, &rsnip, at(1_500), at(2_010)), 1);
        assert!(rsnip.join("Screenshot 2026-11-28 at 10.15.32.png").exists(), "macOS's own, new");
        for stays in ["Screenshot 2026-11-28 at 10.15.33.png", "Screenshot 2026-11-28 at 09.00.00.png", "holiday.jpg", "notes.txt"] {
            assert!(desktop.join(stays).exists(), "{stays} stays");
        }
        assert_eq!(bring_in(&desktop, &rsnip, at(0), at(2_010)), 1, "an old one of macOS's moves only if it's new enough");
        assert!(desktop.join("Screenshot 2026-11-28 at 10.15.33.png").exists() && desktop.join("holiday.jpg").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// macOS's screen recordings move as its screenshots do, but only once they're finished: one
    /// that AVFoundation is still writing stays, however long ago it was last written to (macOS
    /// writes nothing while the screen is still), and so does one cut short. One macOS didn't
    /// mark never moves.
    #[cfg(target_os = "macos")]
    #[test]
    fn brings_in_macos_screen_recordings_once_theyre_finished() {
        use super::super::platform::{mark_as_screen_capture, TRUE_PLIST};
        use crate::mac::encode::{Mp4, Pace};
        let root = super::super::tests::sandbox_dir("bring-in-recordings");
        let (desktop, rsnip) = (root.join("Desktop"), root.join("RSnip"));
        std::fs::create_dir_all(&desktop).unwrap();
        let at = |secs: u64| UNIX_EPOCH + Duration::from_secs(secs);
        let touch = |path: &Path, secs: u64| std::fs::File::options().write(true).open(path).unwrap().set_modified(at(secs)).unwrap();
        let recording = desktop.join("Screen Recording 2026-11-28 at 10.16.00.mov");

        // Two seconds of it written so far, with sound, as a screen recording is.
        let mut writing = match Mp4::new(&recording, 320, 240, 30, false, true, Pace::Offline) {
            Ok(mov) => mov,
            Err(e) => return crate::testing::skipped(e),
        };
        let frame = vec![90u8; 320 * 240 * 4];
        for i in 0..60u64 {
            let at = Duration::from_millis(i * 1000 / 30);
            writing.frame(&frame, 320, 240, at).unwrap();
            writing.audio(&[0i16; 1600 * 2], at).unwrap();
        }
        mark_as_screen_capture(&recording, TRUE_PLIST);
        touch(&recording, 2_000);
        assert!(!finished(&recording), "{} bytes so far, and no index", std::fs::metadata(&recording).unwrap().len());
        assert_eq!(bring_in(&desktop, &rsnip, at(1_500), at(2_010)), 0, "it's still being written");
        assert!(recording.exists());

        writing.finish().unwrap();
        let whole = std::fs::read(&recording).unwrap();
        // Not marked (written afresh, as a copy would take the mark along), and cut short.
        let unmarked = desktop.join("Screen Recording 2026-11-28 at 10.17.00.mov");
        std::fs::write(&unmarked, &whole).unwrap();
        let cut_short = desktop.join("Screen Recording 2026-11-28 at 10.18.00.mov");
        std::fs::write(&cut_short, &whole[..whole.len() - 100]).unwrap();
        mark_as_screen_capture(&cut_short, TRUE_PLIST);
        for path in [&recording, &unmarked, &cut_short] {
            touch(path, 2_000);
        }
        assert_eq!(bring_in(&desktop, &rsnip, at(1_500), at(2_010)), 1);
        assert_eq!(std::fs::read(rsnip.join("Screen Recording 2026-11-28 at 10.16.00.mov")).unwrap(), whole, "finished, it moves whole");
        assert!(unmarked.exists() && cut_short.exists(), "not macOS's, or not finished");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// What `finished` takes as a finished movie: boxes that run exactly to the end of the file,
    /// with an index that isn't a fragmented movie's.
    #[cfg(target_os = "macos")]
    #[test]
    fn knows_a_finished_movie() {
        let dir = super::super::tests::sandbox_dir("bring-in-finished");
        let boxed = |kind: &[u8; 4], content: &[u8]| [&(8 + content.len() as u32).to_be_bytes()[..], kind, content].concat();
        let (ftyp, mdat) = (boxed(b"ftyp", b"qt  \0\0\0\0qt  "), boxed(b"mdat", &[7; 100]));
        let moov = boxed(b"moov", &boxed(b"mvhd", &[0; 100]));
        // A 64-bit length, as long recordings' data has.
        let big_mdat = [&1u32.to_be_bytes()[..], b"mdat", &116u64.to_be_bytes(), &[7; 100]].concat();
        let cases: [(&str, Vec<u8>, bool); 8] = [
            ("index last", [&ftyp[..], &mdat, &moov].concat(), true),
            ("index first", [&ftyp[..], &moov, &mdat].concat(), true),
            ("64-bit data", [&ftyp[..], &big_mdat, &moov].concat(), true),
            ("no index yet", [&ftyp[..], &mdat].concat(), false),
            ("data to the end", [&ftyp[..], &0u32.to_be_bytes(), b"mdat", &[7; 100]].concat(), false),
            ("data past the end", [&ftyp[..], &mdat[..50]].concat(), false),
            ("fragmented", [&ftyp[..], &boxed(b"moov", &[boxed(b"mvhd", &[0; 100]), boxed(b"mvex", &[0; 20])].concat()), &mdat].concat(), false),
            ("empty", Vec::new(), false),
        ];
        for (what, bytes, expected) in cases {
            let path = dir.join(format!("{what}.mov"));
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(finished(&path), expected, "{what}");
        }
        assert!(!finished(&dir.join("missing.mov")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn starts_from_when_its_first_on_and_stays_off_when_off() {
        let root = super::super::tests::sandbox_dir("bring-in-settings");
        let (desktop, rsnip) = (root.join("Screenshots"), root.join("RSnip"));
        std::fs::create_dir_all(&desktop).unwrap();
        std::fs::write(desktop.join("a.png"), b"png").unwrap();
        // Taken a while ago, so it's settled.
        std::fs::File::options().write(true).open(desktop.join("a.png")).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(1_000)).unwrap();
        let settings = std::cell::RefCell::new(std::collections::HashMap::<String, u32>::new());
        let get = |name: &str| settings.borrow().get(name).copied();
        let set = |name: &str, value: u32| {
            settings.borrow_mut().insert(name.to_owned(), value);
        };
        #[cfg(target_os = "macos")]
        {
            super::super::platform::mark_as_screen_capture(&desktop.join("a.png"), super::super::platform::TRUE_PLIST);
            assert_eq!(run(&desktop, &rsnip, get, set), 0);
            assert!(get(options::BRING_IN_SINCE).is_none(), "off unless turned on");
            set(options::BRING_IN_SCREENSHOTS.name, 1);
        }
        assert_eq!(run(&desktop, &desktop, get, set), 0, "it's the same folder");
        assert_eq!(run(&desktop, &rsnip, get, set), 0);
        assert!(get(options::BRING_IN_SINCE).is_some(), "from now on");
        assert!(desktop.join("a.png").exists(), "what was there stays");
        set(options::BRING_IN_SINCE, 0);
        set(options::BRING_IN_SCREENSHOTS.name, 0);
        assert_eq!(run(&desktop, &rsnip, get, set), 0, "turned off");
        set(options::BRING_IN_SCREENSHOTS.name, 1);
        assert_eq!(run(&desktop, &rsnip, get, set), 1);
    }
}
