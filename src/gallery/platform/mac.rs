//! The library on macOS: what Linux's desktop services (see `linux`) are here. Opening files and
//! showing them in Finder use `/usr/bin/open`; the rest says it isn't available on macOS yet, or
//! gives nothing, until the packages that port each part fill it in (the folder chooser, sign-in
//! start, paths and fonts in P1, text recognition in P3). What macOS shares with Linux is in `unix`.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::super::system_info::{self, Host};
use super::unix::{first_private, home, on_path, private_dir, reap, with_clipboard, Package};

/// RSnip can't start when you sign in on macOS yet.
pub fn start_with_windows() -> bool {
    false
}

/// False if it couldn't be changed: turning it on can't be done yet, and off it already is.
pub fn set_start_with_windows(on: bool) -> bool {
    !on
}

/// The folder for RSnip's lock files, the requests its processes leave each other, and passing
/// files: a folder of its own in the user's temp folder (macOS gives each user their own), or in
/// `~/.cache` if that can't be had. P1 moves it into Application Support, which macOS doesn't purge.
pub fn runtime_dir() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    first_private(&[std::env::temp_dir().join(format!("rsnip-{uid}"))]).unwrap_or_else(|| {
        let cache = home().join(".cache");
        let _ = std::fs::create_dir_all(&cache);
        let dir = cache.join("rsnip-run");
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

/// The settings file, where RSnip on macOS has kept it so far: `~/.config/rsnip` (or under
/// `$XDG_CONFIG_HOME`). P1 moves it into Application Support.
pub(super) fn settings_path() -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    config.join("rsnip").join("settings.json")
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
