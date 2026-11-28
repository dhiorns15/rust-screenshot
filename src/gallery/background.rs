//! RSnip in the background on Linux: an icon in the top bar or panel (a StatusNotifierItem, which
//! Ubuntu's GNOME, KDE and most panels show) for recording the screen, scrolling captures (on X11)
//! and opening the library, Settings and the screenshots folder, that stays when the library is
//! closed. `rsnip --tray` runs it, and the library starts it (see `platform::start_tray`);
//! `rsnip --tray-quit` or Settings stops it. `rsnip --record` asks it to record, and
//! `rsnip --region` and the like to take a screenshot (see `screenshot`), starting it, without an
//! icon if need be.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem};

use super::pick_area::Purpose;
use super::platform;
use super::portal::{ScreenCast, Sources};
use super::recorder::{self, Format, Recording};
use super::screenshot::{self, Capture};
use crate::options;

/// What the icon's menu, or another RSnip process, asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    OpenLibrary,
    OpenFolder,
    Settings,
    /// The panel to capture or record from, with the options that matter most.
    CapturePanel,
    /// Record a screen or window, picked in the desktop's dialog.
    RecordScreen,
    /// Record part of a screen, picked in RSnip's own.
    RecordArea,
    StopRecording,
    /// Take a screenshot, after a delay if it says so.
    Capture(Capture),
    Quit,
}

/// The commands without anything more to say.
const COMMANDS: [Command; 8] = [
    Command::OpenLibrary,
    Command::OpenFolder,
    Command::Settings,
    Command::CapturePanel,
    Command::RecordScreen,
    Command::RecordArea,
    Command::StopRecording,
    Command::Quit,
];

impl Command {
    /// As written to the request file.
    fn name(self) -> String {
        match self {
            Command::OpenLibrary => "open".into(),
            Command::OpenFolder => "folder".into(),
            Command::Settings => "settings".into(),
            Command::CapturePanel => "capture-panel".into(),
            Command::RecordScreen => "record-screen".into(),
            Command::RecordArea => "record-area".into(),
            Command::StopRecording => "stop".into(),
            Command::Capture(capture) => format!("capture {}", capture.name()),
            Command::Quit => "quit".into(),
        }
    }

    fn parse(name: &str) -> Option<Command> {
        match name.strip_prefix("capture ") {
            Some(capture) => Capture::parse(capture).map(Command::Capture),
            None => COMMANDS.into_iter().find(|c| c.name() == name),
        }
    }
}

/// The file other RSnip processes (and installer/linux/install.sh and the package's prerm) write a
/// request to, checked twice a second. It's in this user's own folder (see `runtime_dir`).
pub fn request_file() -> PathBuf {
    platform::runtime_dir().join("tray.request")
}

/// Asks the icon of an older RSnip, which kept its request and lock files in the shared temp
/// folder, to quit if it's running, so there aren't two icons after an update. The request is
/// only made new: one that's there already, maybe another user's, isn't followed.
fn quit_older_icon() {
    let user = std::env::var("USER").unwrap_or_default();
    let older = |ext| std::env::temp_dir().join(format!("rsnip-tray-{user}.{ext}"));
    let running = std::fs::File::options().write(true).open(older("lock")).is_ok_and(|f| f.try_lock().is_err());
    if running {
        let _ = std::fs::File::options().write(true).create_new(true).open(older("request")).and_then(|mut f| std::io::Write::write_all(&mut f, b"quit"));
    }
}

/// Asks the running icon, if any, to go.
pub fn quit() {
    let _ = std::fs::write(request_file(), Command::Quit.name());
    quit_older_icon();
}

/// Asks RSnip in the background to record, starting it if it isn't running. Recording again
/// stops it, as on Windows.
pub fn record(area: bool) {
    ask(if area { Command::RecordArea } else { Command::RecordScreen });
}

/// Asks RSnip in the background to take a screenshot, starting it if it isn't running: it keeps
/// the copy on the clipboard, which only lasts as long as the process that made it.
pub fn capture(capture: Capture) {
    ask(Command::Capture(capture));
}

/// Gives `command` to the running icon, or starts one to do it.
fn ask(command: Command) {
    if platform::tray_running() {
        let _ = std::fs::write(request_file(), command.name());
    } else {
        run(Some(command));
    }
}

/// A recording under way, and the screen sharing it records.
struct Active {
    recording: Recording,
    _cast: ScreenCast,
    /// The library was hidden for it.
    hid_library: bool,
}

/// How long the icon waits for a tray to show it in, when there's none as it starts.
const TRAY_WAIT: Duration = Duration::from_secs(60);

/// Shows the icon until it's told to quit, doing `first` first. Without `first`, returns at once if
/// it's already running, or if this desktop has nowhere to show it. With it, it carries on (without
/// the icon, if need be) until that's done, and stays only where it would have anyway.
pub fn run(first: Option<Command>) {
    let wanted = options::RUN_IN_BACKGROUND.read(platform::setting);
    if (first.is_none() && !wanted) || !platform::claim_single_instance("Tray", "") {
        return;
    }
    quit_older_icon();
    let requests = request_file();
    let _ = std::fs::remove_file(&requests);
    let (tx, rx) = channel();
    let shown = Arc::new(AtomicBool::new(true));
    // The panel's tray may come after RSnip when you sign in (GNOME's AppIndicator extension, say),
    // or go and come back: the icon goes in it whenever it's there.
    let mut icon = match (Icon { tx: tx.clone(), recording: false, shown: shown.clone(), scroll: screenshot::x11() }).assume_sni_available(true).spawn() {
        Ok(handle) => Some(handle),
        Err(e) if first.is_none() => {
            eprintln!("RSnip can't show an icon on this desktop ({e}). On GNOME, the AppIndicator extension adds them.");
            return;
        }
        Err(_) => None,
    };
    if let Some(first) = first {
        let _ = tx.send(first);
    }
    // Otherwise it's here for `first` only, and goes once that's done.
    let mut stay = wanted && icon.is_some();
    // Until the icon is first in a tray, or there's been none for `TRAY_WAIT`.
    let mut waiting = icon.is_some();
    let started = Instant::now();
    let mut active: Option<Active> = None;
    // A screenshot was copied here, so the process stays for the clipboard even without an icon.
    let mut holding = false;
    let mut shown_recording = false;
    let mut brought_in = Instant::now();
    loop {
        if waiting && shown.load(Ordering::Relaxed) {
            waiting = false;
            if stay {
                // Pushing new screenshots and recordings by themselves (see `auto_push`).
                super::auto_push::start(notify);
            }
        } else if waiting && started.elapsed() >= TRAY_WAIT {
            // This desktop has nowhere to show it after all.
            waiting = false;
            stay = false;
            if let Some(icon) = icon.take() {
                icon.shutdown().wait();
            }
            if first.is_none() {
                eprintln!("RSnip can't show an icon on this desktop: no tray took it in {} s. On GNOME, the AppIndicator extension adds them.", TRAY_WAIT.as_secs());
            }
        }
        // New screenshots from the desktop's screenshot tool, into RSnip's folder (see `bring_in`).
        if brought_in.elapsed() >= Duration::from_secs(2) {
            brought_in = Instant::now();
            super::bring_in::run(&platform::legacy_save_folder(), &platform::screenshots_dir(), platform::setting, platform::set_setting);
        }
        let command = match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Command::Quit),
        };
        let requested = std::fs::read_to_string(&requests).ok().inspect(|_| {
            let _ = std::fs::remove_file(&requests);
        });
        let command = command.or(requested.as_deref().map(str::trim).and_then(Command::parse));
        // Recording again stops it, and so does taking a screenshot, as on Windows.
        let command = match command {
            Some(Command::RecordScreen | Command::RecordArea | Command::Capture(_)) if active.is_some() => Some(Command::StopRecording),
            other => other,
        };
        match command {
            Some(Command::Quit) => break,
            Some(Command::OpenLibrary) => platform::spawn_self(&[]),
            Some(Command::OpenFolder) => platform::open(&platform::screenshots_dir()),
            Some(Command::Settings) => platform::open_settings(false),
            Some(Command::CapturePanel) => platform::open_capture_panel(),
            Some(Command::RecordScreen) => active = start_recording(false),
            Some(Command::RecordArea) => active = start_recording(true),
            Some(Command::StopRecording) => finish(active.take()),
            // macOS keeps what was copied itself, so there's nothing to stay for there.
            Some(Command::Capture(capture)) => holding |= screenshot::take(capture) && !cfg!(target_os = "macos"),
            None => {}
        }
        // Stopped by the desktop (the shared window closed, say), or too long.
        if active.as_mut().is_some_and(|a| a.recording.ended() || a.recording.started.elapsed() >= recorder::MAX_LENGTH) {
            finish(active.take());
        }
        if !stay && !holding && active.is_none() {
            break;
        }
        match &icon {
            Some(icon) if icon.is_closed() => break,
            Some(icon) if shown_recording != active.is_some() => {
                shown_recording = active.is_some();
                icon.update(|i| i.recording = shown_recording);
            }
            _ => {}
        }
    }
    finish(active.take());
    if let Some(icon) = icon {
        // Quit may have come from the menu: let its reply reach the panel first.
        std::thread::sleep(Duration::from_millis(200));
        icon.shutdown().wait();
    }
}

/// Asks the desktop what to record and starts; says why not if it can't.
fn start_recording(area: bool) -> Option<Active> {
    let hide = options::HIDE_WHILE_CAPTURING.read(platform::setting) && platform::instance_running("Gallery");
    if hide {
        tell_library("--hide");
        // It checks twice a second, then the desktop animates it away.
        std::thread::sleep(Duration::from_millis(900));
    }
    let started = begin(area);
    if hide && !matches!(started, Ok(Some(_))) {
        tell_library("--show");
    }
    match started {
        Ok(Some((recording, cast))) => Some(Active { recording, _cast: cast, hid_library: hide }),
        Ok(None) => None,
        Err(e) => {
            notify("Couldn't record", &e);
            None
        }
    }
}

/// The portal's picker, then RSnip's area picker if `area`, then the recording; `None` if the
/// user cancelled.
fn begin(area: bool) -> Result<Option<(Recording, ScreenCast)>, String> {
    recorder::available()?;
    let sources = if area { Sources::Screen } else { Sources::ScreenOrWindow };
    let Some(cast) = ScreenCast::start(sources)? else { return Ok(None) };
    let frame = recorder::snapshot(&cast)?;
    let size = (frame.width(), frame.height());
    let crop = if area {
        let file = platform::runtime_dir().join(format!("area-{}.png", std::process::id()));
        frame.save(&file).map_err(|e| e.to_string())?;
        let picked = pick_area(&file, Purpose::Record);
        let _ = std::fs::remove_file(&file);
        match picked {
            Some(a) if (a.width, a.height) == size => None,
            Some(a) => Some(a),
            None => return Ok(None),
        }
    } else {
        None
    };
    let get = platform::setting;
    // The microphone setting names a device, or is empty for the default one.
    let microphone = options::RECORD_MICROPHONE.read(get).then(|| platform::text_setting(options::RECORD_MICROPHONE_DEVICE));
    let sound = options::RECORD_SOUND.read(get).then(|| platform::text_setting(options::RECORD_SOUND_DEVICE));
    let camera = options::RECORD_CAMERA.read(get).then(|| platform::text_setting(options::RECORD_CAMERA_DEVICE).filter(|d| !d.is_empty()));
    let format = Format {
        gif: options::RECORD_GIF.read(get),
        hevc: options::RECORD_HEVC.read(get),
        fps: options::RECORD_FPS.read(get),
        sound,
        microphone,
        camera,
    };
    let recording = recorder::start(&cast, size, crop, format, &platform::screenshots_dir())?;
    Ok(Some((recording, cast)))
}

/// Runs `rsnip --pick-area` on a frame of the screen.
pub(super) fn pick_area(frame: &Path, purpose: Purpose) -> Option<recorder::Area> {
    let out = std::process::Command::new(platform::program()).arg("--pick-area").arg(frame).arg(purpose.name()).output().ok()?;
    let numbers: Vec<u32> = String::from_utf8_lossy(&out.stdout).split_whitespace().filter_map(|n| n.parse().ok()).collect();
    let [x, y, width, height] = numbers[..] else { return None };
    Some(recorder::Area { x, y, width, height })
}

/// Stops a recording, says where it went, and brings the library back.
fn finish(active: Option<Active>) {
    let Some(active) = active else { return };
    let hid = active.hid_library;
    match active.recording.stop() {
        Ok(recorded) => {
            let name = recorded.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let note = recorded.note.map_or(String::new(), |n| format!(" {n}"));
            // Copied as a file, as on Windows, to paste straight into a chat or email. This thread
            // lasts as long as the icon, so the clipboard has it to give.
            let copied = super::platform::copy_files(std::slice::from_ref(&recorded.path)).is_ok();
            let copied = if copied { ", and copied as a file to paste" } else { "" };
            notify("Recording saved", &format!("{name} is in your screenshots folder{copied}.{note}"));
        }
        Err(e) => notify("Couldn't save the recording", &e),
    }
    if hid {
        tell_library("--show");
    }
}

/// Asks the library to hide or come back (see `App::poll`).
pub(super) fn tell_library(request: &str) {
    let _ = std::fs::write(super::env::request_file(), request);
}

/// A desktop notification; nothing if the desktop has none.
pub(super) fn notify(summary: &str, body: &str) {
    if cfg!(target_os = "macos") {
        // No D-Bus there: AppleScript shows it, given the words as arguments so nothing in them
        // is read as script.
        let script = ["on run argv", "display notification (item 2 of argv) with title (item 1 of argv)", "end run"];
        let mut osascript = std::process::Command::new("osascript");
        osascript.args(script.iter().flat_map(|line| ["-e", line])).args([summary, body]);
        let _ = osascript.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
        return;
    }
    let Ok(conn) = zbus::blocking::Connection::session() else { return };
    let hints: HashMap<&str, zbus::zvariant::Value> = HashMap::new();
    let _ = conn.call_method(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        Some("org.freedesktop.Notifications"),
        "Notify",
        &("RSnip", 0u32, "rsnip", summary, body, Vec::<&str>::new(), hints, -1i32),
    );
}

struct Icon {
    tx: Sender<Command>,
    recording: bool,
    /// It's in the panel's tray: the tray (its StatusNotifierWatcher) is there and took it.
    shown: Arc<AtomicBool>,
    /// Scrolling captures can be taken (on X11).
    scroll: bool,
}

impl Icon {
    fn item(label: &str, command: Command) -> MenuItem<Icon> {
        let activate = Box::new(move |icon: &mut Icon| {
            let _ = icon.tx.send(command);
        });
        StandardItem { label: label.into(), activate, ..Default::default() }.into()
    }
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "rsnip".into()
    }

    fn title(&self) -> String {
        if self.recording { "RSnip: recording" } else { "RSnip" }.into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        [22, 32, 48, 64]
            .into_iter()
            .map(|size| {
                let mut bgra = crate::icon_art::render(size);
                if self.recording {
                    recording_dot(&mut bgra, size);
                }
                // ARGB, from the BGRA the art is drawn in.
                let data = bgra.chunks_exact(4).flat_map(|p| [p[3], p[2], p[1], p[0]]).collect();
                ksni::Icon { width: size, height: size, data }
            })
            .collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let description = if self.recording { "Recording. Click to stop" } else { "Click to take a screenshot or record" };
        ksni::ToolTip { title: "RSnip".into(), description: description.into(), ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(if self.recording { Command::StopRecording } else { Command::CapturePanel });
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let record = if self.recording {
            vec![Icon::item("Stop recording", Command::StopRecording)]
        } else {
            let mut items = vec![Icon::item("Record screen or window…", Command::RecordScreen), Icon::item("Record an area…", Command::RecordArea)];
            if self.scroll {
                items.push(Icon::item("Scrolling capture…", Command::Capture(Capture { mode: screenshot::Mode::Scroll, delay: 0 })));
            }
            items
        };
        record
            .into_iter()
            .chain([
                MenuItem::Separator,
                Icon::item("Open library", Command::OpenLibrary),
                Icon::item("Open screenshots folder", Command::OpenFolder),
                Icon::item("Capture panel…", Command::CapturePanel),
                Icon::item("Settings", Command::Settings),
                MenuItem::Separator,
                Icon::item("Quit RSnip", Command::Quit),
            ])
            .collect()
    }

    // ksni puts the icon in the tray again when it comes back.
    fn watcher_online(&self) {
        self.shown.store(true, Ordering::Relaxed);
    }

    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.shown.store(false, Ordering::Relaxed);
        true
    }
}

/// A red dot in the icon's corner while recording.
fn recording_dot(bgra: &mut [u8], size: i32) {
    let r = size as f32 * 0.22;
    let c = size as f32 - r - 1.0;
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
            let alpha = (r - d + 0.5).clamp(0.0, 1.0);
            if alpha > 0.0 {
                let i = (y * size + x) as usize * 4;
                for (k, v) in [0x30u8, 0x30, 0xE0, 0xFF].into_iter().enumerate() {
                    bgra[i + k] = (bgra[i + k] as f32 * (1.0 - alpha) + v as f32 * alpha) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::screenshot::Mode;
    use super::*;

    #[test]
    fn requests_round_trip() {
        let captures = [Mode::Full, Mode::Region, Mode::Text, Mode::Last, Mode::Scroll].map(|mode| Command::Capture(Capture { mode, delay: 0 }));
        for c in COMMANDS.into_iter().chain(captures).chain([Command::Capture(Capture { mode: Mode::Region, delay: 5 })]) {
            assert_eq!(Command::parse(&c.name()), Some(c));
        }
        assert_eq!(Command::parse("capture region 5"), Some(Command::Capture(Capture { mode: Mode::Region, delay: 5 })));
        assert_eq!(Command::parse("capture full"), Some(Command::Capture(Capture { mode: Mode::Full, delay: 0 })), "no delay");
        assert_eq!(Command::parse("capture scroll"), Some(Command::Capture(Capture { mode: Mode::Scroll, delay: 0 })));
        for junk in ["junk", "capture", "capture scrolling", "capture region soon", "capture region 5 6"] {
            assert_eq!(Command::parse(junk), None, "{junk}");
        }
    }

    /// The menu's items, and what each asks for.
    fn menu(recording: bool, scroll: bool) -> Vec<(String, Option<Command>)> {
        let (tx, rx) = channel();
        let mut icon = Icon { tx, recording, shown: Arc::new(AtomicBool::new(true)), scroll };
        let items = ksni::Tray::menu(&icon);
        items
            .into_iter()
            .filter_map(|item| match item {
                MenuItem::Standard(item) => {
                    (item.activate)(&mut icon);
                    Some((item.label, rx.try_recv().ok()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_menu_has_a_scrolling_capture_on_x11() {
        let scroll = Command::Capture(Capture { mode: Mode::Scroll, delay: 0 });
        let items = menu(false, true);
        assert_eq!(items[..3], [("Record screen or window…".into(), Some(Command::RecordScreen)), ("Record an area…".into(), Some(Command::RecordArea)), ("Scrolling capture…".into(), Some(scroll))]);
        assert!(!menu(false, false).iter().any(|(_, c)| *c == Some(scroll)), "not on Wayland");
        assert_eq!(menu(true, true)[0], ("Stop recording".into(), Some(Command::StopRecording)));
        assert!(!menu(true, true).iter().any(|(_, c)| *c == Some(scroll)), "not while recording");
    }
}
