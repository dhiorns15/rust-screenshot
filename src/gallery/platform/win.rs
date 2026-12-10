//! The library on Windows, sharing the tray app's clipboard, settings and capture code.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::SystemTime;

use image::RgbaImage;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, FILETIME, SYSTEMTIME};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, INVALID_FILE_ATTRIBUTES};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows_sys::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW};
use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowW, PostMessageW, SetForegroundWindow, ShowWindow, ASFW_ANY, SW_RESTORE};

use eframe::egui::{Pos2, Rect};

use super::super::env::TrayRequest;
use super::super::capture_panel::Anchor;
use super::super::system_info::{self, Host};
use crate::capture::Image;
use crate::gallery::doc::flatten;
use crate::util::{wide, wide_os};

/// OCR and copying as files are available. (Pinning and dragging files out have switches of their
/// own, `PIN` and `DRAG_OUT`.)
pub const EXTRAS: bool = true;

/// Files can be dragged out of the library (see `dragout`).
pub const DRAG_OUT: bool = true;

/// Pictures can be pinned to the screen (see `crate::pin`).
pub const PIN: bool = true;

/// The selection overlay has a magnifier (see `crate::overlay`), which Settings can start hidden.
pub const MAGNIFIER: bool = true;

/// True if this is the only library window; otherwise brings the existing one to the front.
/// True if this is the only window of its kind (`name`, e.g. "Gallery"); otherwise brings the
/// existing one (found by `title`) to the front.
pub fn claim_single_instance(name: &str, title: &str) -> bool {
    let name = wide(&format!("Local\\RSnip.{name}"));
    // Held (never closed) for the life of the process.
    let _mutex = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
        return true;
    }
    let title = wide(title);
    unsafe {
        let hwnd = FindWindowW(null(), title.as_ptr());
        if !hwnd.is_null() {
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
    }
    false
}

/// Where another launch leaves its request for the window holding `claim_single_instance(name)`
/// (the user's own temporary folder).
pub fn request_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("rsnip-{}.request", name.to_lowercase()))
}

/// True if no other RSnip process holds the lock `name` (with no window, unlike
/// `claim_single_instance`); this one then holds it until it exits.
pub fn claim_lock(name: &str) -> bool {
    let name = wide(&format!("Local\\RSnip.{name}"));
    let mutex = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    if mutex.is_null() {
        return false;
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // Not kept: it would keep the lock there after its holder ends.
        unsafe { CloseHandle(mutex) };
        return false;
    }
    true
}

pub fn start_with_windows() -> bool {
    crate::settings::startup_enabled()
}

pub fn set_start_with_windows(on: bool) -> bool {
    crate::settings::set_startup(on)
}

fn tray_window() -> windows_sys::Win32::Foundation::HWND {
    let class = wide(crate::MAIN_CLASS);
    unsafe { FindWindowW(class.as_ptr(), null()) }
}

pub fn tray_running() -> bool {
    !tray_window().is_null()
}

pub fn tell_tray(request: TrayRequest) {
    let (msg, wparam) = match request {
        TrayRequest::SettingsChanged => (crate::WM_APP_SETTINGS_CHANGED, 0),
        TrayRequest::RecordShortcut(action) => (crate::WM_APP_RECORD_SHORTCUT, action.index()),
        TrayRequest::InstallUpdate => (crate::WM_APP_UPDATE_NOW, 0),
        // Only Linux's background icon is stopped from Settings.
        TrayRequest::Quit => return,
    };
    let tray = tray_window();
    if !tray.is_null() {
        unsafe { PostMessageW(tray, msg, wparam, 0) };
    }
}

fn spawn_self(args: &[&str]) {
    if let Ok(exe) = std::env::current_exe() {
        // Let the new window come to the front.
        unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        let _ = std::process::Command::new(exe).args(args).spawn();
    }
}

pub fn start_tray() {
    spawn_self(&[]);
}

/// Opens the library window.
pub fn open_library() {
    spawn_self(&["--gallery"]);
}

/// Runs a capture or recording (`--region`, `--record`, ...) in the tray app, starting it if it
/// isn't running.
pub fn start_capture(flag: &str) {
    spawn_self(&[flag]);
}

/// Opens the Settings window, on System info if `system_info`.
pub fn open_settings(system_info: bool) {
    spawn_self(if system_info { &["--settings", "--system-info"] } else { &["--settings"] });
}

/// Opens the Settings window on Recording.
pub fn open_recording_settings() {
    spawn_self(&["--settings", "--recording"]);
}

/// Opens the Settings window on Updates, checking for one.
pub fn open_update_settings() {
    spawn_self(&["--settings", "--updates"]);
}

/// Where the capture panel goes: where it was last moved to (`moved_to`, its top left), if that's
/// still on a screen; else by `at` (where the tray icon was clicked), else by the cursor. Either
/// way inside the work area of that screen.
pub fn flyout_anchor(at: Option<(i32, i32)>, moved_to: Option<(i32, i32)>) -> Option<Anchor> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    unsafe {
        // A screen that has since gone (unplugged, or the layout changed) puts it back by the tray.
        let moved_to = moved_to.map(|(x, y)| POINT { x, y }).filter(|&p| !MonitorFromPoint(p, MONITOR_DEFAULTTONULL).is_null());
        let mut cursor = POINT { x: 0, y: 0 };
        if let Some(point) = moved_to {
            cursor = point;
        } else if let Some((x, y)) = at {
            cursor = POINT { x, y };
        } else if GetCursorPos(&mut cursor) == 0 {
            return None;
        }
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
        let (mut dpi_x, mut dpi_y) = (96, 96);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let work = info.rcWork;
        Some(Anchor {
            cursor: Pos2::new(cursor.x as f32, cursor.y as f32),
            work: Rect::from_min_max(Pos2::new(work.left as f32, work.top as f32), Pos2::new(work.right as f32, work.bottom as f32)),
            scale: dpi_x as f32 / 96.0,
            moved: moved_to.is_some(),
        })
    }
}

/// Windows' own "Use the Print screen key to open screen capture" (Settings → Accessibility →
/// Keyboard).
pub fn snipping_key() -> bool {
    crate::settings::read_dword("Control Panel\\Keyboard", "PrintScreenKeyForSnippingEnabled") == Some(1)
}

pub fn installed() -> bool {
    crate::update::installed()
}

pub fn shortcut_name(key: u32) -> String {
    crate::hook::Hotkey::unpack(key).name()
}

pub fn screenshots_dir() -> PathBuf {
    crate::output::screenshots_dir()
}

pub fn legacy_save_folder() -> PathBuf {
    crate::output::legacy_save_folder()
}

pub fn setting(name: &str) -> Option<u32> {
    crate::settings::get(name)
}

pub fn set_setting(name: &str, value: u32) {
    crate::settings::set(name, value);
}

pub fn text_setting(name: &str) -> Option<String> {
    crate::settings::get_text(name)
}

pub fn set_text_setting(name: &str, value: &str) {
    crate::settings::set_text(name, value);
}

/// BGRA pixels for the Windows APIs, composited over white since they ignore transparency.
fn to_bgra(img: &RgbaImage) -> Image {
    let img = flatten(img);
    let (width, height) = (img.width() as i32, img.height() as i32);
    let data = img.into_raw().chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    Image { width, height, data }
}

pub fn copy_image(img: &RgbaImage) -> Result<(), String> {
    crate::output::copy_to_clipboard(null_mut(), &to_bgra(img))
}

pub fn copy_text(text: &str) -> Result<(), String> {
    crate::output::copy_text_to_clipboard(null_mut(), text)
}

/// The text on the clipboard, if it has some (and it can be read).
pub fn paste_text() -> Option<String> {
    crate::output::clipboard_text(null_mut()).ok().flatten()
}

/// The picture on the clipboard, if it has one.
pub fn paste_image() -> Result<Option<RgbaImage>, String> {
    let Some(bytes) = crate::output::clipboard_picture(null_mut())? else { return Ok(None) };
    let mut img = image::load_from_memory(&bytes).map_err(|e| format!("Can't read the picture on the clipboard: {e}"))?.to_rgba8();
    // A bitmap with every pixel see-through doesn't mean it: its fourth byte is simply unused.
    if img.pixels().all(|p| p[3] == 0) {
        img.pixels_mut().for_each(|p| p[3] = 255);
    }
    Ok(Some(img))
}

/// The files on the clipboard (copied in Explorer), if any.
pub fn paste_files() -> Vec<PathBuf> {
    crate::output::clipboard_files(null_mut()).unwrap_or_default()
}

/// A new file in `dir` named like captures: "Screenshot 2026-10-23 181500.png", with " (2)" and so
/// on if that's taken.
pub fn new_path(dir: &Path, kind: &str, ext: &str) -> PathBuf {
    crate::output::new_path_in(dir, kind, ext)
}

pub fn copy_files(paths: &[PathBuf]) -> Result<(), String> {
    crate::output::copy_files_to_clipboard(null_mut(), paths)
}

pub fn open(path: &Path) {
    crate::shell_open(path);
}

/// Opens `path` as `open` does; Windows always has something to open links with.
pub fn open_then(path: &Path, then: impl FnOnce(Result<(), String>) + Send + 'static) {
    open(path);
    then(Ok(()));
}

pub fn show_in_folder(path: &Path) {
    let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
}

/// Windows' folder picker, starting in `current`; `None` if it was cancelled.
pub fn pick_folder(title: &str, current: &Path) -> Result<Option<PathBuf>, String> {
    pick(title, Some(current), None)
}

/// Windows' file picker, offering the files matching `filter` (a name and a pattern like
/// "*.sxcu"); `None` if it was cancelled.
pub fn pick_file(title: &str, filter: (&str, &str)) -> Result<Option<PathBuf>, String> {
    pick(title, None, Some(filter))
}

/// A folder, or with `filter` a file.
fn pick(title: &str, current: Option<&Path>, filter: Option<(&str, &str)>) -> Result<Option<PathBuf>, String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
    unsafe {
        // Run on a thread of its own (see `Env::pick_folder`), so this is its COM setup.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        let options = dialog.GetOptions().map_err(|e| e.to_string())? | FOS_FORCEFILESYSTEM;
        dialog.SetOptions(if filter.is_some() { options } else { options | FOS_PICKFOLDERS }).map_err(|e| e.to_string())?;
        let _ = dialog.SetTitle(&HSTRING::from(title));
        if let Some((name, pattern)) = filter {
            let (name, pattern) = (HSTRING::from(name), HSTRING::from(pattern));
            let _ = dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(pattern.as_ptr()) }]);
        }
        if let Some(start) = current.and_then(|c| SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(c.as_os_str()), None).ok()) {
            let _ = dialog.SetFolder(&start);
        }
        // Fails when it's cancelled.
        if dialog.Show(None).is_err() {
            return Ok(None);
        }
        let name = dialog.GetResult().and_then(|item| item.GetDisplayName(SIGDN_FILESYSPATH)).map_err(|e| e.to_string())?;
        let path = name.to_string().map_err(|e| e.to_string());
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(|p| Some(PathBuf::from(p)))
    }
}

/// What deleted files go to, for Settings.
pub const RECYCLE_BIN: &str = "Recycle Bin";

/// Whether files in `dir` would go to the Recycle Bin: only a fixed drive's do. On a network or
/// removable drive Windows deletes them for good instead.
pub fn has_recycle_bin(dir: &Path) -> bool {
    // The drive's root, e.g. C:\ or \\nas\share\.
    let root: PathBuf = dir.components().take(2).collect();
    // DRIVE_FIXED
    unsafe { GetDriveTypeW(wide_os(root.as_os_str()).as_ptr()) == 3 }
}

/// Moves a file to the Recycle Bin.
pub fn recycle(path: &Path) -> bool {
    // pFrom must be double-null-terminated.
    let mut from = wide_os(path.as_os_str());
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: null_mut(),
        lpszProgressTitle: null(),
    };
    unsafe { SHFileOperationW(&mut op) == 0 && op.fAnyOperationsAborted == 0 }
}

/// Keeps a folder out of the way in Explorer.
pub fn hide(dir: &Path) {
    let wide = wide_os(dir.as_os_str());
    unsafe {
        let attrs = GetFileAttributesW(wide.as_ptr());
        if attrs != INVALID_FILE_ATTRIBUTES && attrs & FILE_ATTRIBUTE_HIDDEN == 0 {
            SetFileAttributesW(wide.as_ptr(), attrs | FILE_ATTRIBUTE_HIDDEN);
        }
    }
}

/// The font for text annotations.
pub fn font_bytes() -> Option<Vec<u8>> {
    std::fs::read(font_path()?).ok()
}

fn font_path() -> Option<PathBuf> {
    let fonts = std::env::var_os("WINDIR").map(|w| Path::new(&w).join("Fonts"))?;
    ["seguisb.ttf", "segoeui.ttf", "arial.ttf"].iter().map(|name| fonts.join(name)).find(|f| f.is_file())
}

/// What System info reports about this machine, from the registry.
pub fn host() -> Host {
    const NT: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let text = |name: &str| crate::settings::read_machine_string(NT, name);
    let os = system_info::windows_name(
        text("ProductName").as_deref(),
        text("DisplayVersion").as_deref(),
        text("CurrentBuild").as_deref(),
        crate::settings::read_machine_dword(NT, "UBR"),
    );
    let mut memory: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    memory.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let memory = (unsafe { GlobalMemoryStatusEx(&mut memory) } != 0).then_some(memory);
    Host {
        os,
        kernel: None,
        desktop: None,
        cpu: crate::settings::read_machine_string(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString"),
        threads: std::thread::available_parallelism().map_or(1, |n| n.get()),
        memory: memory.map(|m| m.ullTotalPhys),
        memory_available: memory.map(|m| m.ullAvailPhys),
        install: if installed() { "Installer" } else { "Standalone" }.into(),
        program: std::env::current_exe().ok(),
        home: std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()).map(PathBuf::from),
        settings: r"HKCU\Software\RSnip".into(),
        font: font_path(),
        helpers: Vec::new(),
    }
}

/// The local calendar date of `t` as (year, month, day).
pub fn local_date(t: SystemTime) -> (i32, u32, u32) {
    let (year, month, day, ..) = local_time(t);
    (year, month, day)
}

/// The local date and time of `t` as (year, month, day, hour, minute).
pub fn local_time(t: SystemTime) -> (i32, u32, u32, u32, u32) {
    // FILETIME counts 100 ns ticks since 1601.
    let since_1970 = t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let ticks = since_1970.as_nanos() as u64 / 100 + 116_444_736_000_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local): (SYSTEMTIME, SYSTEMTIME) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc) == 0 || SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) == 0 {
            local = utc;
        }
    }
    (local.wYear as i32, local.wMonth as u32, local.wDay as u32, local.wHour as u32, local.wMinute as u32)
}

pub fn pin(img: &RgbaImage) -> Result<(), String> {
    crate::pin::pin_image(&to_bgra(img))
}

pub fn pin_file(path: &Path) {
    crate::pin::spawn(path);
}

/// Why H.265 can't be chosen.
pub const HEVC_MISSING: &str = "H.265 needs an encoder this PC doesn't have; the HEVC Video Extensions from the Microsoft Store add one";

/// What's missing for recording, if anything: nothing, Windows has it all.
pub fn recording_problem(_hevc: bool) -> Option<String> {
    None
}

/// Whether recordings can be H.265 (see `encode::hevc_available`).
pub fn hevc_available() -> bool {
    crate::encode::hevc_available()
}

/// A microphone, or an output, to record from: the id the platform knows it by, and the name to
/// show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundDevice {
    pub id: String,
    pub name: String,
}

/// The microphones that are connected and turned on, to choose from.
pub fn microphones() -> Vec<SoundDevice> {
    crate::audio::microphones().into_iter().map(|(id, name)| SoundDevice { id, name }).collect()
}

/// The outputs (speakers, headphones, a mixer's channels) whose sound can be recorded.
pub fn outputs() -> Vec<SoundDevice> {
    crate::audio::outputs().into_iter().map(|(id, name)| SoundDevice { id, name }).collect()
}

/// What reads the text in screenshots, for Settings.
pub const TEXT_RECOGNITION: &str = "Windows' built-in text recognition";

/// Windows' text recognition on an image file, for search.
pub fn ocr() -> Option<super::super::env::Ocr> {
    Some(std::sync::Arc::new(|path: &Path| {
        let img = image::open(path).map_err(|e| e.to_string())?.to_rgba8();
        crate::ocr::recognize(&to_bgra(&img))
    }))
}

/// Windows' text recognition word by word, for copying text out of an image.
pub fn read_words() -> Option<super::super::env::ReadWords> {
    Some(std::sync::Arc::new(|img: &RgbaImage| crate::ocr::recognize_words(&to_bgra(img))))
}

pub fn drag_files(paths: &[PathBuf]) -> Result<(), String> {
    super::super::dragout::drag_files(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_fixed_drive_has_a_recycle_bin() {
        assert!(has_recycle_bin(&std::env::temp_dir()));
        // A network share (a UNC path: two backslashes, not one, which would be a folder at the
        // root of the current drive).
        let share = Path::new(r"\\nas.invalid\shots\RSnip");
        assert_eq!(share.components().take(2).collect::<PathBuf>(), Path::new(r"\\nas.invalid\shots\"), "the share is the root asked about");
        assert!(!has_recycle_bin(share));
    }
}
