//! The library on macOS: what Linux's desktop services (see `linux`) are here. Opening files and
//! showing them in Finder use `/usr/bin/open`, the choosers are AppKit's `NSOpenPanel`, RSnip
//! starts at sign-in through a LaunchAgent, and its own files are in Application Support. Text
//! recognition is Vision's (see `mac::ocr`). What macOS shares with Linux is in `unix`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::super::system_info::{self, Host};
use super::unix::{first_private, home, on_path, private_dir, program, reap, with_clipboard};

/// The id RSnip goes by on macOS (its bundle id, and its LaunchAgent's label).
const BUNDLE_ID: &str = "io.github.dhiorns15.RSnip";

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

/// The LaunchAgent that starts RSnip's background icon when you sign in.
fn launch_agent_file() -> PathBuf {
    own_home().unwrap_or_else(home).join("Library").join("LaunchAgents").join(format!("{BUNDLE_ID}.plist"))
}

/// RSnip starts in the background when you sign in: its LaunchAgent is there and runs this program.
pub fn start_with_windows() -> bool {
    starts_at_sign_in(&launch_agent_file(), &program())
}

/// False if it couldn't be changed. It takes effect at the next sign-in, like Linux's autostart
/// entry: nothing is started or stopped now.
pub fn set_start_with_windows(on: bool) -> bool {
    set_start_at_sign_in(&launch_agent_file(), &program(), on)
}

/// Whether the LaunchAgent `file` is there and runs `exe`.
fn starts_at_sign_in(file: &Path, exe: &Path) -> bool {
    std::fs::read_to_string(file).is_ok_and(|text| text.contains(&format!("<string>{}</string>", xml_escape(&exe.to_string_lossy()))))
}

/// Writes the LaunchAgent `file` to run `exe --tray` at sign-in, or removes it; false if that
/// couldn't be done. It's written beside itself first and moved into place, so launchd never
/// reads half of one.
fn set_start_at_sign_in(file: &Path, exe: &Path, on: bool) -> bool {
    if !on {
        return std::fs::remove_file(file).is_ok() || !file.exists();
    }
    let Some(dir) = file.parent().filter(|dir| std::fs::create_dir_all(dir).is_ok()) else { return false };
    let temp = dir.join(format!(".{BUNDLE_ID}.plist.tmp"));
    let written = std::fs::write(&temp, launch_agent(exe)).and_then(|()| {
        use std::os::unix::fs::PermissionsExt;
        // launchd won't load one that others can change.
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o644))?;
        std::fs::rename(&temp, file)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written.is_ok()
}

/// The LaunchAgent that runs `exe --tray` when you sign in, in the desktop (Aqua) session only.
fn launch_agent(exe: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{BUNDLE_ID}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{}</string>
		<string>--tray</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>LimitLoadToSessionType</key>
	<string>Aqua</string>
	<key>ProcessType</key>
	<string>Interactive</string>
</dict>
</plist>
"#,
        xml_escape(&exe.to_string_lossy())
    )
}

/// `text` as XML character data.
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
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

/// Where the capture panel goes: just below the menu bar, under `at` (the middle of the menu-bar
/// icon's bottom edge, in points from the top left of the main display, when the icon was
/// clicked), else under the pointer (opened from the icon's menu, which is under it, or
/// `rsnip --capture-panel`), on that display. It isn't remembered where it was moved to, as
/// Windows does (`moved_to`): a panel under the menu bar opens under it again.
pub fn flyout_anchor(at: Option<(i32, i32)>, _moved_to: Option<(i32, i32)>) -> Option<super::super::capture_panel::Anchor> {
    use crate::mac::app;
    let under = at.map_or_else(app::pointer, |(x, y)| eframe::egui::Pos2::new(x as f32, y as f32));
    let (cursor, work, scale) = app::panel_anchor(under, &app::screens(), super::super::capture_panel::WIDTH)?;
    Some(super::super::capture_panel::Anchor { cursor, work, scale, moved: false })
}

/// How this copy of RSnip is installed, as far as updating it goes: whether it's in an app it
/// can replace with the new version (see `update::app`), and if not, why not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppInstall {
    /// In an app it can replace.
    App(PathBuf),
    /// In an app macOS runs from a read-only copy somewhere else (Gatekeeper's App Translocation),
    /// as it does an app opened where it was downloaded; where the app really is isn't known.
    Translocated(PathBuf),
    /// In an app on a disk that can't be changed: the disk image, when it's in /Volumes.
    ReadOnly(PathBuf),
    /// In an app this user can't change, or in a folder they can't.
    NotWritable(PathBuf),
    /// In an app that was moved or renamed after RSnip was opened.
    Moved(PathBuf),
    /// Not in an app: the program on its own, as `cargo run` runs it.
    Standalone,
}

impl AppInstall {
    /// For System info's Install line: "RSnip.app", "RSnip.app (from the disk image)", "Standalone"…
    pub fn describe(&self) -> String {
        let name = |app: &Path| app.file_name().map_or_else(|| "RSnip.app".into(), |n| n.to_string_lossy().into_owned());
        match self {
            AppInstall::App(app) => name(app),
            AppInstall::Translocated(app) => format!("{} (run by macOS from a read-only copy)", name(app)),
            AppInstall::ReadOnly(app) if app.starts_with("/Volumes") => format!("{} (from the disk image)", name(app)),
            AppInstall::ReadOnly(app) => format!("{} (on a disk that can't be changed)", name(app)),
            AppInstall::NotWritable(app) => format!("{} (you can't change it)", name(app)),
            AppInstall::Moved(app) => format!("{} (moved since RSnip was opened)", name(app)),
            AppInstall::Standalone => "Standalone".into(),
        }
    }

    /// Why this copy can't update itself, and what to do about it; `None` if it can.
    pub fn why_not(&self) -> Option<String> {
        Some(match self {
            AppInstall::App(_) => return None,
            AppInstall::Translocated(_) => "macOS runs this copy from a read-only copy of RSnip.app, as it does an app that hasn't been moved since it was downloaded, so it can't update itself. Move RSnip.app to Applications and open it from there.".into(),
            AppInstall::ReadOnly(app) if app.starts_with("/Volumes") => "RSnip is running from its disk image, which can't be changed, so it can't update itself. Drag RSnip.app to Applications and open it from there.".into(),
            AppInstall::ReadOnly(app) => format!("{} is on a disk that can't be changed, so RSnip can't update itself.", app.display()),
            AppInstall::NotWritable(app) => format!("You aren't allowed to change {} (it's another user's, or only an administrator can), so RSnip can't update itself.", app.display()),
            AppInstall::Moved(_) => "RSnip.app was moved or renamed after RSnip was opened. Quit RSnip and open it again, then update.".into(),
            AppInstall::Standalone => "This copy of RSnip isn't in RSnip.app, so it can't update itself.".into(),
        })
    }
}

/// The app the program at `exe` is in: `…/<Name>.app/Contents/MacOS/rsnip`.
fn app_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent().filter(|_| exe.file_name().is_some_and(|n| n == "rsnip"))?;
    let contents = macos.parent().filter(|_| macos.file_name().is_some_and(|n| n == "MacOS"))?;
    let app = contents.parent().filter(|_| contents.file_name().is_some_and(|n| n == "Contents"))?;
    app.extension().is_some_and(|ext| ext == "app").then(|| app.to_owned())
}

/// How the program started from `exe` is installed, if it's at `now` now (as the kernel knows
/// it, `None` if it can't say), `read_only` says whether a path is on a disk that can't be
/// changed, and `writable` whether this user may change what's in a folder.
fn app_install_at(exe: &Path, now: Option<&Path>, read_only: impl Fn(&Path) -> bool, writable: impl Fn(&Path) -> bool) -> AppInstall {
    let Some(app) = app_of(exe) else { return AppInstall::Standalone };
    if app.components().any(|c| c.as_os_str() == "AppTranslocation") {
        AppInstall::Translocated(app)
    } else if now.is_some_and(|now| now != exe) {
        AppInstall::Moved(app)
    } else if read_only(&app) {
        AppInstall::ReadOnly(app)
    } else if !writable(&app) || !app.parent().is_some_and(&writable) {
        // The app's folder too: the app is replaced by renaming it there.
        AppInstall::NotWritable(app)
    } else {
        AppInstall::App(app)
    }
}

/// How this copy of RSnip is installed (see `AppInstall`).
pub fn app_install() -> AppInstall {
    let Ok(exe) = std::env::current_exe() else { return AppInstall::Standalone };
    // As the kernel gives it below: links and `.` resolved. Not there any more if it was moved.
    let exe = exe.canonicalize().unwrap_or(exe);
    app_install_at(&exe, running_program().as_deref(), on_read_only_disk, may_change)
}

/// The app an update can replace, if this copy is in one (macOS's counterpart to `package`).
pub fn replaceable_app() -> Option<PathBuf> {
    match app_install() {
        AppInstall::App(app) => Some(app),
        _ => None,
    }
}

/// Where this process's program is now, as the kernel knows it: unlike `current_exe`, which says
/// where it was started from, this follows the app if it's moved.
fn running_program() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is as long as it says.
    let len = unsafe { libc::proc_pidpath(libc::getpid(), buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    buf.truncate(len as usize);
    Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
}

fn c_path(path: &Path) -> Option<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).ok()
}

/// Whether `path` is on a disk mounted read-only, as a disk image is.
fn on_read_only_disk(path: &Path) -> bool {
    let Some(path) = c_path(path) else { return false };
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a statfs to fill in.
    unsafe { libc::statfs(path.as_ptr(), &mut stats) == 0 && stats.f_flags & libc::MNT_RDONLY as u32 != 0 }
}

/// Whether this user may change what's in the folder `path`.
fn may_change(path: &Path) -> bool {
    // SAFETY: a NUL-terminated path.
    c_path(path).is_some_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
}

/// Installs `release` over this copy's app, if it's in one it can replace; then asks the
/// background icon to quit, as the Linux packages do before they replace the program, so that
/// Settings (or the library, restarting) starts the new one.
pub fn install_app_update(release: &crate::update::Release) -> Result<(), String> {
    let install = app_install();
    let AppInstall::App(app) = &install else { return Err(install.why_not().unwrap_or_default()) };
    crate::update::app::install(release, app, &runtime_dir().join("update.lock"))?;
    if super::tray_running() {
        super::super::background::quit();
    }
    Ok(())
}

/// Whether this program is signed ad hoc (or only by the linker, as `cargo build` signs it).
/// macOS knows such an app only by its code's hash, so to macOS each new version is a new app,
/// which asks again for Screen Recording and the other permissions.
/// It's the running code's signature that's read, as the kernel holds it, not the program on disk,
/// which an update may have replaced.
pub fn ad_hoc_signed() -> bool {
    unsafe extern "C" {
        fn csops(pid: libc::pid_t, ops: u32, useraddr: *mut libc::c_void, usersize: libc::size_t) -> libc::c_int;
    }
    // The process's code signature (the kernel's process status flags don't say ad hoc).
    const CS_OPS_BLOB: u32 = 10;
    let pid = unsafe { libc::getpid() };
    // Asked with room for its header only, the kernel says how long it is.
    let mut header = [0u8; 8];
    // SAFETY: each call is given a buffer as long as it says.
    if unsafe { csops(pid, CS_OPS_BLOB, header.as_mut_ptr().cast(), header.len()) } == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ERANGE) {
        return false;
    }
    let len = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let mut blob = vec![0u8; len.clamp(8, 64 << 20)];
    unsafe { csops(pid, CS_OPS_BLOB, blob.as_mut_ptr().cast(), blob.len()) == 0 && signature_ad_hoc(&blob) }
}

/// Whether the code signature `blob` (a SuperBlob of the code directory and the rest) is ad hoc:
/// a code directory in it has the CS_ADHOC flag.
fn signature_ad_hoc(blob: &[u8]) -> bool {
    const SUPERBLOB: u32 = 0xfade_0cc0;
    const CODE_DIRECTORY: u32 = 0xfade_0c02;
    const CS_ADHOC: u32 = 0x2;
    let word = |at: usize| blob.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    if word(0) != Some(SUPERBLOB) {
        return false;
    }
    let count = word(8).unwrap_or(0).min(64) as usize;
    (0..count).filter_map(|i| word(12 + i * 8 + 4)).any(|offset| {
        let at = offset as usize;
        word(at) == Some(CODE_DIRECTORY) && word(at + 12).is_some_and(|flags| flags & CS_ADHOC != 0)
    })
}

/// What starts the library from the newly installed app: `open -n` on the app, when RSnip is one.
/// Through LaunchServices, macOS registers the replaced app afresh (its new Info.plist and
/// signature) and starts it as an app of its own, the one its permissions are asked for, rather
/// than as a child of the old one; `-n`, so it starts even while the old one is still quitting.
/// Not in an app (`cargo run`), the program itself, as on Linux.
fn library_command() -> Vec<std::ffi::OsString> {
    match app_of(&program()) {
        Some(app) => vec!["/usr/bin/open".into(), "-n".into(), app.into_os_string()],
        None => vec![program().into_os_string()],
    }
}

/// Starts the library again once this process has ended: the newly installed app, after an
/// update (see `library_command`).
pub fn relaunch_when_closed() {
    use std::os::unix::process::CommandExt;
    let wait = r#"pid=$1; shift; while kill -0 "$pid" 2>/dev/null; do sleep 0.2; done; exec "$@""#;
    let _ = Command::new("/bin/sh").args(["-c", wait, "sh", &std::process::id().to_string()]).args(library_command()).process_group(0).spawn();
}

/// Starts the library from the newly installed app, after an update (from Settings, when the
/// library isn't open: it needn't wait for Settings to close).
pub fn start_updated_library() {
    use std::os::unix::process::CommandExt;
    let command = library_command();
    reap(Command::new(&command[0]).args(&command[1..]).process_group(0).spawn());
}

/// There are no GNOME settings on macOS.
pub fn gsettings(args: &[&str]) -> Result<String, String> {
    Err(format!("There's no gsettings on macOS to {}", args.join(" ")))
}

/// How long the screenshot folder is remembered for: Settings asks for it every frame.
const SCREENSHOT_FOLDER_KEPT: Duration = Duration::from_secs(5);

/// Where macOS saves its own screenshots and screen recordings: the folder chosen in the
/// Screenshot app's Options (the `location` of `com.apple.screencapture`), else the Desktop. On
/// Linux this hook is where the desktop's tool saves and where RSnip saved before there was a
/// choice; macOS has no such folder of RSnip's (see `unix::screenshots_dir`). `bring_in` moves new
/// screenshots and screen recordings from here, only those macOS marked as its own (see
/// `is_screen_capture`).
pub fn legacy_save_folder() -> PathBuf {
    static KEPT: Mutex<Option<(Instant, PathBuf)>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, folder)) = kept.as_ref().filter(|(at, _)| at.elapsed() < SCREENSHOT_FOLDER_KEPT) {
        return folder.clone();
    }
    let home = home();
    let folder = screencapture_location().map(|chosen| expand_home(&chosen, &home)).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join("Desktop"));
    *kept = Some((Instant::now(), folder.clone()));
    folder
}

/// The folder the Screenshot app saves to, if one was chosen: as it's written, maybe with `~`.
fn screencapture_location() -> Option<String> {
    use objc2_core_foundation::{CFPreferencesAppSynchronize, CFPreferencesCopyAppValue, CFString};
    let domain = CFString::from_static_str("com.apple.screencapture");
    // Read afresh, not as this process first read it, so a change in the Screenshot app is seen.
    CFPreferencesAppSynchronize(&domain);
    let value = CFPreferencesCopyAppValue(&CFString::from_static_str("location"), &domain)?;
    value.downcast_ref::<CFString>().map(|s| s.to_string()).filter(|s| !s.trim().is_empty())
}

/// `path` with a leading `~` as `home`.
fn expand_home(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix('~') {
        Some("") => home.to_owned(),
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(path),
    }
}

/// The extended attribute macOS puts on the screenshots and screen recordings it takes.
const SCREEN_CAPTURE_ATTRIBUTE: &std::ffi::CStr = c"com.apple.metadata:kMDItemIsScreenCapture";

/// Whether macOS marked the file at `path` as a screenshot (or screen recording) it took: it
/// carries `com.apple.metadata:kMDItemIsScreenCapture`, set to true. Anything else, or anything
/// that can't be read, isn't one.
pub fn is_screen_capture(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    let mut value = [0u8; 256];
    // XATTR_NOFOLLOW: a link to a screenshot isn't one.
    let n = unsafe { libc::getxattr(path.as_ptr(), SCREEN_CAPTURE_ATTRIBUTE.as_ptr(), value.as_mut_ptr().cast(), value.len(), 0, libc::XATTR_NOFOLLOW) };
    usize::try_from(n).is_ok_and(|n| plist_true(&value[..n.min(value.len())]))
}

#[cfg(test)]
/// True, as a binary property list: what macOS gives `kMDItemIsScreenCapture`.
pub(crate) const TRUE_PLIST: &[u8] = b"bplist00\x09\x08\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x09";

#[cfg(test)]
/// Marks `path` as macOS marks its screenshots, with `value`.
pub(crate) fn mark_as_screen_capture(path: &Path, value: &[u8]) {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let set = unsafe { libc::setxattr(c.as_ptr(), SCREEN_CAPTURE_ATTRIBUTE.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0) };
    assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
}

/// Whether `value`, a property list, is the one value true: a binary one (as macOS writes it), or
/// XML.
fn plist_true(value: &[u8]) -> bool {
    match value.strip_prefix(b"bplist00") {
        // The first object: 0x09 is true.
        Some(rest) => rest.first() == Some(&0x09),
        None => String::from_utf8_lossy(value).split_whitespace().collect::<String>().contains("<true/>"),
    }
}

/// The settings file: `~/Library/Application Support/RSnip/settings.json`.
pub(super) fn settings_path() -> PathBuf {
    support_dir().unwrap_or_else(|| support_dir_in(&home())).join("settings.json")
}

/// Puts files on the clipboard, to paste into Finder, a chat or an email.
pub fn copy_files(paths: &[PathBuf]) -> Result<(), String> {
    with_clipboard(|c| c.set().file_list(paths))
}

/// Files can be dragged out of the library (see `mac::drag`).
pub const DRAG_OUT: bool = true;

/// Starts dragging `paths` out of the library, into Finder, a chat or an email, as a copy. Unlike
/// Windows', it returns once the drag has begun, not when it's dropped.
pub fn drag_files(paths: &[PathBuf]) -> Result<(), String> {
    crate::mac::drag::drag_files(paths)
}

/// Pictures can be pinned to the screen (see `gallery::pin`).
pub const PIN: bool = true;

/// The area picker has a magnifier (see `pick_area`), which Settings can start hidden.
pub const MAGNIFIER: bool = true;

/// Pins `img` (the editor's picture, as edited, which is in no file): it's written to a file in
/// the runtime folder, which the pin deletes once it has read it.
pub fn pin(img: &image::RgbaImage) -> Result<(), String> {
    let path = super::super::pin::write_temporary(img, &runtime_dir())?;
    super::unix::spawn_self(&["--pin", &path.to_string_lossy(), super::super::pin::TEMPORARY]);
    Ok(())
}

/// Pins the picture in `path` (the library's), which stays where it is.
pub fn pin_file(path: &Path) {
    super::unix::spawn_self(&["--pin", &path.to_string_lossy()]);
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

/// The folder chooser, starting in `current`; `None` if it was cancelled.
pub fn pick_folder(title: &str, current: &Path) -> Result<Option<PathBuf>, String> {
    let (title, current) = (title.to_owned(), current.to_owned());
    on_main_thread(move |mtm| choose(mtm, &title, Some(&current), None))?
}

/// The file chooser, offering only the files matching `filter` (a name, and a pattern like
/// "*.sxcu"); `None` if it was cancelled.
pub fn pick_file(title: &str, (_name, pattern): (&str, &str)) -> Result<Option<PathBuf>, String> {
    let (title, extensions) = (title.to_owned(), extensions(pattern));
    if extensions.is_empty() {
        return Err(format!("Can't offer files matching {pattern}"));
    }
    on_main_thread(move |mtm| choose(mtm, &title, None, Some(&extensions)))?
}

/// The extensions in a pattern like "*.png" or "*.jpg;*.jpeg", without their dots.
fn extensions(pattern: &str) -> Vec<String> {
    pattern
        .split([';', ',', ' '])
        .filter_map(|p| p.trim().strip_prefix("*."))
        .filter(|ext| !ext.is_empty() && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(str::to_owned)
        .collect()
}

/// Runs `work` on the main thread, where AppKit's panels must be, and waits for what it gives.
/// The choosers are asked for from a worker thread (see `Env::pick_folder`) while eframe's event
/// loop runs the main one, which runs what's put on the main queue between events.
fn on_main_thread<T: Send + 'static>(work: impl FnOnce(objc2::MainThreadMarker) -> T + Send + 'static) -> Result<T, String> {
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        return Ok(work(mtm));
    }
    let (tx, rx) = std::sync::mpsc::channel();
    dispatch2::DispatchQueue::main().exec_async(move || {
        let mtm = objc2::MainThreadMarker::new().expect("the main queue runs on the main thread");
        let _ = tx.send(work(mtm));
    });
    rx.recv().map_err(|_| "The chooser closed without an answer".to_owned())
}

/// Shows an open panel and waits for it (modally): for a folder, starting in `folder`, or with
/// `extensions` for a file of one of those types.
fn choose(mtm: objc2::MainThreadMarker, title: &str, folder: Option<&Path>, extensions: Option<&[String]>) -> Result<Option<PathBuf>, String> {
    use objc2_app_kit::{NSApplication, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString, NSURL};
    let panel = NSOpenPanel::openPanel(mtm);
    let choosing_folder = extensions.is_none();
    panel.setCanChooseDirectories(choosing_folder);
    panel.setCanChooseFiles(!choosing_folder);
    panel.setCanCreateDirectories(choosing_folder);
    panel.setAllowsMultipleSelection(false);
    panel.setResolvesAliases(true);
    // Open panels have no title bar now; the message is where the question shows.
    panel.setTitle(Some(&NSString::from_str(title)));
    panel.setMessage(Some(&NSString::from_str(title)));
    if choosing_folder {
        panel.setPrompt(Some(&NSString::from_str("Choose")));
    }
    if let Some(folder) = folder.filter(|f| f.is_dir()) {
        let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(&folder.to_string_lossy()), true);
        panel.setDirectoryURL(Some(&url));
    }
    if let Some(extensions) = extensions {
        let types: Vec<_> = extensions.iter().map(|ext| NSString::from_str(ext)).collect();
        // allowedContentTypes needs UTType (UniformTypeIdentifiers), which RSnip doesn't bind; the
        // extensions still work.
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&types)));
    }
    // Settings may not be the active app (its windows are accessory ones), so the panel comes
    // forward with it.
    NSApplication::sharedApplication(mtm).activate();
    if panel.runModal() != NSModalResponseOK {
        return Ok(None);
    }
    let path = panel.URL().and_then(|url| url.path()).map(|p| PathBuf::from(p.to_string()));
    path.map(Some).ok_or_else(|| "macOS didn't say what was chosen".to_owned())
}

/// The font for text annotations.
pub fn font_bytes() -> Option<Vec<u8>> {
    std::fs::read(font_path()?).ok()
}

/// The fonts text annotations are drawn in, the first there: Arial Bold, closest to the semibold
/// the other systems use (it lacks only odd symbols like ✓), then SF, the system font, which has
/// them but is a variable font, read at its default weight, regular, which is thin on a screenshot.
const FONTS: [&str; 3] = ["/System/Library/Fonts/Supplemental/Arial Bold.ttf", "/System/Library/Fonts/SFNS.ttf", "/System/Library/Fonts/Geneva.ttf"];

/// The annotation font: one file (collections, `.ttc`, can't be handed to egui and `ab_glyph` as
/// bytes alike) closest to the semibold sans-serif the other systems use.
fn font_path() -> Option<PathBuf> {
    FONTS.iter().map(PathBuf::from).find(|f| f.is_file())
}

/// The programs RSnip runs here: checking for updates, and pushing over SFTP and SMB.
const HELPERS: [&str; 3] = ["curl", "sftp", "smbclient"];

/// What System info reports about this machine, from `sysctl` and the Mach host statistics.
pub fn host() -> Host {
    let home = home();
    let version = sysctl_text(c"kern.osproductversion");
    let os = match (version, sysctl_text(c"kern.osversion")) {
        (Some(version), Some(build)) => format!("macOS {version} ({build})"),
        (Some(version), None) => format!("macOS {version}"),
        (None, _) => "macOS".to_owned(),
    };
    Host {
        os,
        kernel: sysctl_text(c"kern.osrelease").map(|release| format!("Darwin {release}")),
        desktop: None,
        cpu: sysctl_text(c"machdep.cpu.brand_string"),
        threads: std::thread::available_parallelism().map_or(1, |n| n.get()),
        memory: sysctl_u64(c"hw.memsize"),
        memory_available: memory_available(),
        install: app_install().describe(),
        program: std::env::current_exe().ok(),
        settings: system_info::tidy_path(&settings_path(), Some(&home)),
        font: font_path(),
        helpers: HELPERS.map(|h| (h, on_path(h))).to_vec(),
        home: Some(home),
    }
}

/// The text `sysctl` gives for `name`, if it's there.
fn sysctl_text(name: &std::ffi::CStr) -> Option<String> {
    let mut size = 0usize;
    if unsafe { libc::sysctlbyname(name.as_ptr(), std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) } != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size];
    if unsafe { libc::sysctlbyname(name.as_ptr(), buf.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) } != 0 {
        return None;
    }
    buf.truncate(size);
    let text = std::ffi::CStr::from_bytes_until_nul(&buf).ok()?.to_string_lossy().trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// The number `sysctl` gives for `name`, if it's a 64-bit one.
fn sysctl_u64(name: &std::ffi::CStr) -> Option<u64> {
    let mut value = 0u64;
    let mut size = std::mem::size_of::<u64>();
    let ok = unsafe { libc::sysctlbyname(name.as_ptr(), (&mut value as *mut u64).cast(), &mut size, std::ptr::null_mut(), 0) } == 0;
    (ok && size == std::mem::size_of::<u64>()).then_some(value)
}

/// Memory that can be had without swapping: free and inactive pages, from the Mach host's
/// statistics (as `vm_stat` shows them).
fn memory_available() -> Option<u64> {
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    #[allow(deprecated)]
    let host = unsafe { libc::mach_host_self() };
    let status = unsafe { libc::host_statistics64(host, libc::HOST_VM_INFO64, (&mut stats as *mut libc::vm_statistics64).cast(), &mut count) };
    extern "C" {
        /// Not in `libc`: gives back the port `mach_host_self` gave.
        fn mach_port_deallocate(task: libc::mach_port_t, name: libc::mach_port_t) -> libc::kern_return_t;
    }
    #[allow(deprecated)]
    unsafe {
        mach_port_deallocate(libc::mach_task_self(), host)
    };
    if status != libc::KERN_SUCCESS {
        return None;
    }
    let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    Some((u64::from(stats.free_count) + u64::from(stats.inactive_count)) * page)
}

/// `text` with each keyboard shortcut in it ("Ctrl+Shift+S", "Ctrl+scroll") as a Mac writes it:
/// the modifiers' symbols in Apple's order, then the key, with no plus ("⇧⌘S", "⌘-scroll"). RSnip's
/// in-app shortcuts use Command here (egui's `Modifiers::COMMAND`), so Ctrl is ⌘; Alt is ⌥.
pub(super) fn mac_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let (mut command, mut option, mut shift) = (false, false, false);
        let mut chord = rest;
        loop {
            if let Some(after) = chord.strip_prefix("Ctrl+") {
                command = true;
                chord = after;
            } else if let Some(after) = chord.strip_prefix("Alt+") {
                option = true;
                chord = after;
            } else if let Some(after) = chord.strip_prefix("Shift+") {
                shift = true;
                chord = after;
            } else {
                break;
            }
        }
        // A shortcut starts a word: "Ctrl+" inside one isn't.
        let starts_word = !out.chars().next_back().is_some_and(char::is_alphanumeric);
        let key_len = match chord.chars().next() {
            Some(c) if c.is_ascii_alphanumeric() => chord.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(chord.len()),
            Some(c) if !c.is_whitespace() => c.len_utf8(),
            _ => 0,
        };
        if chord.len() == rest.len() || !starts_word || key_len == 0 {
            let c = rest.chars().next().expect("not empty");
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        let key = &chord[..key_len];
        for (held, symbol) in [(option, '⌥'), (shift, '⇧'), (command, '⌘')] {
            if held {
                out.push(symbol);
            }
        }
        // A key is one character or a key's name ("PgUp"); a word ("scroll") is something done.
        if key.len() > 1 && key.chars().all(|c| c.is_ascii_lowercase()) {
            out.push('-');
        }
        out.push_str(key);
        rest = &chord[key_len..];
    }
    out
}

/// Why H.265 can't be chosen.
pub const HEVC_MISSING: &str = "H.265 needs an encoder this Mac doesn't have";

/// What reads the text in screenshots, for Settings.
pub const TEXT_RECOGNITION: &str = "Vision";

/// Vision's text recognition on an image file, for search (see `mac::ocr`): always there, on
/// every macOS RSnip runs on.
pub fn ocr() -> Option<super::super::env::Ocr> {
    Some(std::sync::Arc::new(|path: &Path| crate::mac::ocr::read_text(path)))
}

/// Vision's text recognition word by word, for copying text out of an image: always there.
pub fn read_words() -> Option<super::super::env::ReadWords> {
    Some(std::sync::Arc::new(crate::mac::ocr::read_words))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_an_app_it_can_update_from_one_it_cant() {
        let at = |exe: &str| app_install_at(Path::new(exe), Some(Path::new(exe)), |p| p.starts_with("/Volumes"), |p| !p.starts_with("/Library"));
        let app = |path: &str| PathBuf::from(path);
        assert_eq!(at("/Applications/RSnip.app/Contents/MacOS/rsnip"), AppInstall::App(app("/Applications/RSnip.app")));
        assert_eq!(at("/Users/a/Applications/RSnip.app/Contents/MacOS/rsnip"), AppInstall::App(app("/Users/a/Applications/RSnip.app")));
        assert_eq!(at("/Users/a/My Apps/RSnip.app/Contents/MacOS/rsnip"), AppInstall::App(app("/Users/a/My Apps/RSnip.app")));
        assert_eq!(at("/Applications/RSnip 2.app/Contents/MacOS/rsnip"), AppInstall::App(app("/Applications/RSnip 2.app")));
        let translocated = "/private/var/folders/zz/abc/T/AppTranslocation/0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0/d/RSnip.app";
        assert_eq!(at(&format!("{translocated}/Contents/MacOS/rsnip")), AppInstall::Translocated(app(translocated)));
        assert_eq!(at("/Volumes/RSnip/RSnip.app/Contents/MacOS/rsnip"), AppInstall::ReadOnly(app("/Volumes/RSnip/RSnip.app")));
        assert_eq!(at("/Library/Apps/RSnip.app/Contents/MacOS/rsnip"), AppInstall::NotWritable(app("/Library/Apps/RSnip.app")));
        for standalone in ["/Users/a/rust-screenshot/target/debug/rsnip", "/usr/local/bin/rsnip", "/Applications/RSnip.app/Contents/MacOS/other", "/Applications/RSnip/Contents/MacOS/rsnip", "rsnip"] {
            assert_eq!(at(standalone), AppInstall::Standalone, "{standalone}");
        }
        // Moved or renamed since it was started.
        let moved = app_install_at(Path::new("/Applications/RSnip.app/Contents/MacOS/rsnip"), Some(Path::new("/Applications/Old/RSnip.app/Contents/MacOS/rsnip")), |_| false, |_| true);
        assert_eq!(moved, AppInstall::Moved(app("/Applications/RSnip.app")));
        let unknown = app_install_at(Path::new("/Applications/RSnip.app/Contents/MacOS/rsnip"), None, |_| false, |_| true);
        assert_eq!(unknown, AppInstall::App(app("/Applications/RSnip.app")));
        // The folder it's in has to be writable too: the app is replaced there.
        let folder = app_install_at(Path::new("/Applications/RSnip.app/Contents/MacOS/rsnip"), None, |_| false, |p| p != Path::new("/Applications"));
        assert_eq!(folder, AppInstall::NotWritable(app("/Applications/RSnip.app")));

        let described: Vec<String> = [at("/Applications/RSnip 2.app/Contents/MacOS/rsnip"), at("/Volumes/RSnip/RSnip.app/Contents/MacOS/rsnip"), at(&format!("{translocated}/Contents/MacOS/rsnip")), at("/Library/Apps/RSnip.app/Contents/MacOS/rsnip"), moved.clone(), AppInstall::ReadOnly(app("/Network/RSnip.app")), AppInstall::Standalone].iter().map(AppInstall::describe).collect();
        assert_eq!(described, ["RSnip 2.app", "RSnip.app (from the disk image)", "RSnip.app (run by macOS from a read-only copy)", "RSnip.app (you can't change it)", "RSnip.app (moved since RSnip was opened)", "RSnip.app (on a disk that can't be changed)", "Standalone"]);
        assert_eq!(at("/Applications/RSnip.app/Contents/MacOS/rsnip").why_not(), None);
        assert_eq!(at("/Volumes/RSnip/RSnip.app/Contents/MacOS/rsnip").why_not().unwrap(), "RSnip is running from its disk image, which can't be changed, so it can't update itself. Drag RSnip.app to Applications and open it from there.");
        assert_eq!(at("/Library/Apps/RSnip.app/Contents/MacOS/rsnip").why_not().unwrap(), "You aren't allowed to change /Library/Apps/RSnip.app (it's another user's, or only an administrator can), so RSnip can't update itself.");
        assert!(at(&format!("{translocated}/Contents/MacOS/rsnip")).why_not().unwrap().ends_with("Move RSnip.app to Applications and open it from there."));
        assert_eq!(AppInstall::Standalone.why_not().unwrap(), "This copy of RSnip isn't in RSnip.app, so it can't update itself.");
        // This test's program isn't in an app.
        assert_eq!(app_install(), AppInstall::Standalone);
        assert_eq!(replaceable_app(), None);
    }

    #[test]
    fn knows_a_disk_that_cant_be_changed_and_a_folder_that_can() {
        // The system's own volume is mounted read-only.
        assert!(on_read_only_disk(Path::new("/System")));
        let temp = std::env::temp_dir();
        assert!(!on_read_only_disk(&temp) && may_change(&temp));
        assert!(!may_change(Path::new("/System")) && !may_change(Path::new("/no/such/folder")));
        assert_eq!(running_program(), std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()));
    }

    #[test]
    fn knows_it_is_signed_ad_hoc() {
        // As cargo builds it: signed by the linker, ad hoc.
        assert!(ad_hoc_signed());
        // A SuperBlob of one code directory, its flags 12 bytes in: ad hoc, then with a
        // certificate (no CS_ADHOC: the runtime flag only).
        let blob = |flags: u32| [0xfade_0cc0u32, 36, 1, 0, 20, 0xfade_0c02, 16, 0x20400, flags].iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
        assert!(signature_ad_hoc(&blob(0x2)) && signature_ad_hoc(&blob(0x20002)));
        assert!(!signature_ad_hoc(&blob(0x10000)));
        assert!(!signature_ad_hoc(&blob(0x2)[..30]) && !signature_ad_hoc(b"") && !signature_ad_hoc(&[0xff; 64]));
    }

    #[test]
    fn keeps_its_files_in_application_support_and_tests_keep_theirs_elsewhere() {
        assert_eq!(support_dir_in(Path::new("/Users/a")), Path::new("/Users/a/Library/Application Support/RSnip"));
        let real = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        for path in [settings_path(), runtime_dir(), launch_agent_file(), crate::crash::dir()] {
            assert!(!path.starts_with(real.join("Library")), "{} is the real one", path.display());
        }
        let support = support_dir().unwrap();
        assert_eq!(settings_path(), support.join("settings.json"));
        assert_eq!(runtime_dir(), support.join("run"));
        assert_eq!(crate::crash::dir(), support.join("crashes"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(runtime_dir()).unwrap().permissions().mode() & 0o777, 0o700, "private");
    }

    #[test]
    fn writes_a_launch_agent_for_this_program() {
        let exe = Path::new("/Applications/R & D <tools>/RSnip.app/Contents/MacOS/rsnip");
        let text = launch_agent(exe);
        assert!(text.contains("<key>Label</key>\n\t<string>io.github.dhiorns15.RSnip</string>"));
        assert!(text.contains("<string>/Applications/R &amp; D &lt;tools&gt;/RSnip.app/Contents/MacOS/rsnip</string>\n\t\t<string>--tray</string>"));
        assert!(text.contains("<key>RunAtLoad</key>\n\t<true/>") && text.contains("<string>Aqua</string>"));
        assert!(!text.contains("R & D"), "escaped");
        assert_eq!(xml_escape(r#"a"b'c"#), "a&quot;b&apos;c");

        let dir = crate::gallery::tests::sandbox_dir("launch-agent");
        let file = dir.join("LaunchAgents").join("io.github.dhiorns15.RSnip.plist");
        assert!(!starts_at_sign_in(&file, exe));
        assert!(set_start_at_sign_in(&file, exe, true));
        assert!(starts_at_sign_in(&file, exe));
        assert!(!starts_at_sign_in(&file, Path::new("/elsewhere/rsnip")), "it runs another copy");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        assert!(set_start_at_sign_in(&file, exe, false));
        assert!(!starts_at_sign_in(&file, exe));
        assert!(std::fs::read_dir(file.parent().unwrap()).unwrap().next().is_none(), "nothing left");
        assert!(set_start_at_sign_in(&file, exe, false), "off already");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finds_where_macos_saves_screenshots() {
        let home = Path::new("/Users/a");
        assert_eq!(expand_home("~/Pictures/Shots", home), Path::new("/Users/a/Pictures/Shots"));
        assert_eq!(expand_home("~", home), home);
        assert_eq!(expand_home("/Volumes/Work/Shots", home), Path::new("/Volumes/Work/Shots"));
        assert_eq!(expand_home("~bob/x", home), Path::new("~bob/x"), "someone else's isn't this one's");
        assert!(legacy_save_folder().is_absolute());
    }

    #[test]
    fn reads_the_screenshot_mark() {
        assert!(plist_true(TRUE_PLIST));
        assert!(!plist_true(b"bplist00\x08"), "false");
        assert!(plist_true(b"<?xml version=\"1.0\"?><plist version=\"1.0\"> <true/> </plist>"));
        assert!(!plist_true(b"") && !plist_true(b"1"));
        let dir = crate::gallery::tests::sandbox_dir("screen-capture-mark");
        let (marked, plain, unmarked) = (dir.join("a.png"), dir.join("b.png"), dir.join("c.png"));
        for f in [&marked, &plain, &unmarked] {
            std::fs::write(f, b"png").unwrap();
        }
        mark_as_screen_capture(&marked, TRUE_PLIST);
        mark_as_screen_capture(&unmarked, b"bplist00\x08\x08\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x09");
        assert!(is_screen_capture(&marked));
        assert!(!is_screen_capture(&plain) && !is_screen_capture(&unmarked) && !is_screen_capture(&dir.join("none.png")));
        let link = dir.join("link.png");
        std::os::unix::fs::symlink(&marked, &link).unwrap();
        assert!(!is_screen_capture(&link), "a link isn't one");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn chooses_files_by_their_extension() {
        assert_eq!(extensions("*.sxcu"), ["sxcu"]);
        assert_eq!(extensions("*.jpg;*.jpeg"), ["jpg", "jpeg"]);
        assert!(extensions("*").is_empty() && extensions("*.t*t").is_empty());
    }

    #[test]
    fn writes_shortcuts_as_a_mac_does() {
        for (text, mac) in [
            ("Undo (Ctrl+Z)", "Undo (⌘Z)"),
            ("Save as a new file (Ctrl+Shift+S)", "Save as a new file (⇧⌘S)"),
            ("Ctrl+A", "⌘A"),
            ("Ctrl+0", "⌘0"),
            ("Ctrl+scroll to zoom", "⌘-scroll to zoom"),
            ("Cut the annotation: Ctrl+V pastes it", "Cut the annotation: ⌘V pastes it"),
            ("Alt+Shift+Ctrl+]", "⌥⇧⌘]"),
            ("hold Shift to snap to 45° (A)", "hold Shift to snap to 45° (A)"),
            ("then copy it with Ctrl+C. Double-click", "then copy it with ⌘C. Double-click"),
            ("NotCtrl+C, Ctrl+ alone", "NotCtrl+C, Ctrl+ alone"),
        ] {
            assert_eq!(mac_keys(text), mac, "{text}");
        }
    }

    #[test]
    fn the_annotation_font_has_what_annotations_are_written_with() {
        use ab_glyph::Font;
        let font = ab_glyph::FontVec::try_from_vec(font_bytes().expect("a font")).unwrap();
        // Arial Bold has no ✓, which shows as a box (in the preview too).
        for c in "AZaz09 .,:;!?'\"()[]{}&@#%*+-=/<>€£$©°±×÷–—‘’“”…•→←↑↓".chars() {
            assert_ne!(font.glyph_id(c).0, 0, "{c:?} in {:?}", font_path());
        }
    }
}
