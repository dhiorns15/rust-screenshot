//! The library on macOS: what Linux's desktop services (see `linux`) are here. Opening files and
//! showing them in Finder use `/usr/bin/open`, and RSnip's own files are in Application Support;
//! the rest says it isn't available on macOS yet, or gives nothing, until the packages that port
//! each part fill it in. What macOS shares with Linux is in `unix`.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::super::system_info::{self, Host};
use super::unix::{first_private, home, on_path, private_dir, reap, with_clipboard, Package};

/// The home folder RSnip keeps its own files under: the user's, except in tests, which have one
/// of their own in the temp folder so that none writes into the real `~/Library`. `None` without
/// a home folder (no `$HOME`, or not an absolute path).
fn own_home() -> Option<PathBuf> {
    #[cfg(test)]
    return Some(std::env::temp_dir().join(format!("rsnip-test-home-{}", std::process::id())));
    #[cfg(not(test))]
    return std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute());
}

/// `~/Library/Application Support/RSnip` under `home`.
fn support_dir_in(home: &Path) -> PathBuf {
    home.join("Library").join("Application Support").join("RSnip")
}

/// RSnip's folder in Application Support, `~/Library/Application Support/RSnip`, where its
/// settings, crash reports, push history and runtime folder are; `None` without a home folder.
pub fn support_dir() -> Option<PathBuf> {
    own_home().map(|home| support_dir_in(&home))
}

/// RSnip can't start when you sign in on macOS yet.
pub fn start_with_windows() -> bool {
    false
}

/// False if it couldn't be changed: turning it on can't be done yet, and off it already is.
pub fn set_start_with_windows(on: bool) -> bool {
    !on
}

/// The folder for RSnip's lock files, the requests its processes leave each other, and passing
/// files: `run` in RSnip's Application Support folder, which is this user's alone. Not the temp
/// folder, where macOS deletes files left alone for a few days (a lock held for longer, say).
/// Without a home folder, a folder of its own in the user's temp folder (macOS gives each user
/// their own), else in `~/Library/Caches`.
pub fn runtime_dir() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    let support = support_dir().filter(|dir| std::fs::create_dir_all(dir).is_ok());
    let candidates: Vec<PathBuf> = support.map(|dir| dir.join("run")).into_iter().chain([std::env::temp_dir().join(format!("rsnip-{uid}"))]).collect();
    first_private(&candidates).unwrap_or_else(|| {
        let caches = own_home().unwrap_or_else(home).join("Library").join("Caches");
        let _ = std::fs::create_dir_all(&caches);
        let dir = caches.join("rsnip-run");
        let _ = private_dir(&dir);
        dir
    })
}

/// macOS places the capture panel by itself until the menu-bar icon can say where it is (P8).
pub fn flyout_anchor(_at: Option<(i32, i32)>, _moved_to: Option<(i32, i32)>) -> Option<super::super::capture_panel::Anchor> {
    None
}

/// A copy on macOS never comes from a Linux package.
pub fn package() -> Option<Package> {
    None
}

/// There are no GNOME settings on macOS.
pub fn gsettings(args: &[&str]) -> Result<String, String> {
    Err(format!("There's no gsettings on macOS to {}", args.join(" ")))
}

/// `~/Pictures/Screenshots`: where RSnip saved before there was a choice, as on Linux without
/// `xdg-user-dir`. macOS's own screenshot tool saves elsewhere (see `Env::desktop_screenshots`).
pub fn legacy_save_folder() -> PathBuf {
    home().join("Pictures").join("Screenshots")
}

/// The settings file: `~/Library/Application Support/RSnip/settings.json`.
pub(super) fn settings_path() -> PathBuf {
    support_dir().unwrap_or_else(|| support_dir_in(&home())).join("settings.json")
}

/// Puts files on the clipboard, to paste into Finder, a chat or an email.
pub fn copy_files(paths: &[PathBuf]) -> Result<(), String> {
    with_clipboard(|c| c.set().file_list(paths))
}

/// Opens `path` in the app macOS opens it with (a folder in Finder).
pub fn open(path: &Path) {
    reap(Command::new("/usr/bin/open").arg(path).spawn());
}

/// Opens `path` as `open` does, then tells `then` (on another thread) whether `open` managed to.
pub fn open_then(path: &Path, then: impl FnOnce(Result<(), String>) + Send + 'static) {
    match Command::new("/usr/bin/open").arg(path).spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                then(match child.wait() {
                    Ok(status) if status.success() => Ok(()),
                    Ok(status) => Err(format!("open failed, {status}")),
                    Err(e) => Err(format!("open: {e}")),
                })
            });
        }
        Err(e) => then(Err(format!("couldn't run open: {e}"))),
    }
}

/// Opens Finder on `path`'s folder with it selected.
pub fn show_in_folder(path: &Path) {
    reap(Command::new("/usr/bin/open").arg("-R").arg(path).spawn());
}

/// The folder chooser (P1 brings macOS's own).
pub fn pick_folder(_title: &str, _current: &Path) -> Result<Option<PathBuf>, String> {
    Err("Choosing a folder isn't available on macOS yet".into())
}

/// The file chooser (P1 brings macOS's own).
pub fn pick_file(_title: &str, _filter: (&str, &str)) -> Result<Option<PathBuf>, String> {
    Err("Choosing a file isn't available on macOS yet".into())
}

/// The font for text annotations: none of the system's yet (P1), so the one egui bundles.
pub fn font_bytes() -> Option<Vec<u8>> {
    None
}

/// The programs RSnip runs here: checking for updates, and pushing over SFTP and SMB.
const HELPERS: [&str; 3] = ["curl", "sftp", "smbclient"];

/// What System info reports about this machine. P1 adds the version, processor and memory.
pub fn host() -> Host {
    let home = home();
    Host {
        os: format!("macOS ({})", std::env::consts::ARCH),
        kernel: None,
        desktop: None,
        cpu: None,
        threads: std::thread::available_parallelism().map_or(1, |n| n.get()),
        memory: None,
        memory_available: None,
        install: "Standalone".into(),
        program: std::env::current_exe().ok(),
        settings: system_info::tidy_path(&settings_path(), Some(&home)),
        font: None,
        helpers: HELPERS.map(|h| (h, on_path(h))).to_vec(),
        home: Some(home),
    }
}

/// Why H.265 can't be chosen.
pub const HEVC_MISSING: &str = "Recording H.265 isn't available on macOS yet";

/// What reads the text in screenshots, for Settings.
pub const TEXT_RECOGNITION: &str = "Vision";

/// Vision's text recognition on an image file, for search, once it's there (see `mac::ocr`).
/// Until then there's none, so the library doesn't take every screenshot for read and empty.
pub fn ocr() -> Option<super::super::env::Ocr> {
    crate::mac::ocr::AVAILABLE.then(|| std::sync::Arc::new(|path: &Path| crate::mac::ocr::read_text(path)) as super::super::env::Ocr)
}

/// Vision's text recognition word by word, for copying text out of an image, once it's there.
pub fn read_words() -> Option<super::super::env::ReadWords> {
    crate::mac::ocr::AVAILABLE.then(|| std::sync::Arc::new(crate::mac::ocr::read_words) as super::super::env::ReadWords)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_its_files_in_application_support_and_tests_keep_theirs_elsewhere() {
        assert_eq!(support_dir_in(Path::new("/Users/a")), Path::new("/Users/a/Library/Application Support/RSnip"));
        let real = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        for path in [settings_path(), runtime_dir(), crate::crash::dir()] {
            assert!(!path.starts_with(real.join("Library")), "{} is the real one", path.display());
        }
        let support = support_dir().unwrap();
        assert_eq!(settings_path(), support.join("settings.json"));
        assert_eq!(runtime_dir(), support.join("run"));
        assert_eq!(crate::crash::dir(), support.join("crashes"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(runtime_dir()).unwrap().permissions().mode() & 0o777, 0o700, "private");
    }
}
