//! On Linux, screenshots come from the desktop's own tool, which saves them to the Pictures
//! folder's Screenshots whatever RSnip's folder is. When RSnip's is another, new ones are moved
//! into it as they're taken (Settings → Library & editor), so the library finds them there. Both
//! the background icon and the library do it; whichever gets to a file first moves it.
//!
//! On macOS they come from macOS's own screenshot tool, which saves to the Desktop (or the folder
//! chosen in its Options). Only the files macOS marked as screenshots it took are ever moved from
//! there (see `platform::is_screen_capture`), and it's off unless turned on.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::options;

/// How long a new file is left alone, so it isn't moved while it's still being written.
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
/// On macOS, only what macOS marked as a screenshot of its own: nothing else on the Desktop.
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
        if std::fs::create_dir_all(to).is_ok() && super::doc::move_shot(&path, to) == Ok(super::doc::Moved::Moved) {
            moved += 1;
        }
    }
    moved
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
    /// else on the Desktop, nor its screen recordings (`.mov`, which the library doesn't show).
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
        file("Screen Recording 2026-11-28 at 10.16.00.mov", 2_000, true);
        file("notes.txt", 2_000, true);
        assert_eq!(bring_in(&desktop, &rsnip, at(1_500), at(2_010)), 1);
        assert!(rsnip.join("Screenshot 2026-11-28 at 10.15.32.png").exists(), "macOS's own, new");
        for stays in ["Screenshot 2026-11-28 at 10.15.33.png", "Screenshot 2026-11-28 at 09.00.00.png", "holiday.jpg", "Screen Recording 2026-11-28 at 10.16.00.mov", "notes.txt"] {
            assert!(desktop.join(stays).exists(), "{stays} stays");
        }
        assert_eq!(bring_in(&desktop, &rsnip, at(0), at(2_010)), 1, "an old one of macOS's moves only if it's new enough");
        assert!(desktop.join("Screenshot 2026-11-28 at 10.15.33.png").exists() && desktop.join("holiday.jpg").exists());
        std::fs::remove_dir_all(root).unwrap();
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
