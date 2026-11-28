//! The library on Linux and other Unix desktops. Screenshots come from the desktop's screenshot
//! portal (see `screenshot`), or from another tool (the desktop's own, Flameshot or grim) whose
//! results RSnip opens and annotates too. What it shares with macOS is in `unix`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use image::RgbaImage;

use super::super::system_info::{self, Host};
use super::unix::{first_private, home, on_path, private_dir, program, reap, with_clipboard, Package, PACKAGED};

// There's no tray app here: no startup entry, global shortcuts or installer.
/// The autostart entry that starts RSnip's background icon when you sign in (freedesktop's
/// autostart, which GNOME, KDE and the rest follow).
fn autostart_file() -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    config.join("autostart").join("rsnip.desktop")
}

/// RSnip starts in the background when you sign in.
pub fn start_with_windows() -> bool {
    autostart_file().is_file()
}

/// False if it couldn't be changed.
pub fn set_start_with_windows(on: bool) -> bool {
    let file = autostart_file();
    if !on {
        return std::fs::remove_file(&file).is_ok() || !file.exists();
    }
    let exe = program();
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=RSnip\nComment=RSnip in the background, for screenshots and recordings\nExec={} --tray\nIcon=rsnip\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
        desktop_quote(&exe.to_string_lossy())
    );
    file.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) && std::fs::write(&file, entry).is_ok()
}

/// `arg` quoted for a desktop entry's `Exec` line: a `%` would start a field code (`%u`, say).
fn desktop_quote(arg: &str) -> String {
    let mut out = String::from('"');
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' | '\\' => out.push('\\'),
            '%' => out.push('%'),
            _ => {}
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// The folder for RSnip's lock files, the requests its processes leave each other, and passing
/// files: `rsnip` in the session's runtime folder (`$XDG_RUNTIME_DIR`, else `/run/user/<uid>`),
/// which is this user's alone. In a shared folder like /tmp, another user could leave a request
/// (to quit, say) that this one can't remove. Without a runtime folder, a folder of its own in
/// the temp folder, or in `~/.cache` if another user has that name.
pub fn runtime_dir() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    let absolute = |var| std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute());
    let runtime = absolute("XDG_RUNTIME_DIR").unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")));
    first_private(&[runtime.join("rsnip"), std::env::temp_dir().join(format!("rsnip-{uid}"))]).unwrap_or_else(|| {
        let cache = absolute("XDG_CACHE_HOME").unwrap_or_else(|| home().join(".cache"));
        let _ = std::fs::create_dir_all(&cache);
        let dir = cache.join("rsnip-run");
        let _ = private_dir(&dir);
        dir
    })
}

/// The desktop places the capture panel (there's no telling where the icon is, and Wayland doesn't
/// let windows place themselves).
pub fn flyout_anchor(_at: Option<(i32, i32)>, _moved_to: Option<(i32, i32)>) -> Option<super::super::capture_panel::Anchor> {
    None
}

/// The package this copy came from, if it's one (so updates can be installed the same way).
pub fn package() -> Option<Package> {
    // After an update replaces it, the old program reads as "/usr/bin/rsnip (deleted)".
    let program = std::env::current_exe().ok()?;
    if !program.to_string_lossy().starts_with(PACKAGED) {
        return None;
    }
    Some(if Path::new("/var/lib/dpkg/info/rsnip.list").exists() { Package::Deb } else { Package::Rpm })
}

/// How long `gsettings` has to answer: a stuck settings service shouldn't hold up Settings longer.
const GSETTINGS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Runs `gsettings` (GNOME's settings, for its keyboard shortcuts) with `args`: what it printed,
/// or why it failed.
pub fn gsettings(args: &[&str]) -> Result<String, String> {
    run_gsettings(Command::new("gsettings"), args)
}

/// `gsettings`, as `command` (tests give it settings of their own).
pub fn run_gsettings(mut command: Command, args: &[&str]) -> Result<String, String> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "gsettings isn't installed".to_owned(),
        _ => format!("Couldn't run gsettings: {e}"),
    })?;
    // Read as it comes, so a long answer can't fill the pipe and stop it finishing.
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut out);
            }
            String::from_utf8_lossy(&out).into_owned()
        })
    };
    let stdout = read(child.stdout.take().map(|p| Box::new(p) as _));
    let stderr = read(child.stderr.take().map(|p| Box::new(p) as _));
    let deadline = std::time::Instant::now() + GSETTINGS_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("gsettings didn't answer".to_owned());
            }
        }
    };
    let (out, err) = (stdout.join().unwrap_or_default(), stderr.join().unwrap_or_default());
    match status.success() {
        true => Ok(out),
        false if err.trim().is_empty() => Err(format!("gsettings failed ({status})")),
        false => Err(err.trim().to_owned()),
    }
}

/// `~/Pictures/Screenshots`, or wherever the desktop's Pictures folder is: where RSnip saved before
/// there was a choice.
/// It's also where the desktop's screenshot tool saves (see `bring_in`). Asked once, as the
/// folder is looked up every frame in Settings.
pub fn legacy_save_folder() -> PathBuf {
    static FOLDER: OnceLock<PathBuf> = OnceLock::new();
    FOLDER
        .get_or_init(|| {
            let pictures = Command::new("xdg-user-dir")
                .arg("PICTURES")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| PathBuf::from(s.trim()))
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home().join("Pictures"));
            pictures.join("Screenshots")
        })
        .clone()
}

pub(super) fn settings_path() -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    config.join("rsnip").join("settings.json")
}

/// Puts files on the clipboard, to paste into a folder, chat or email: as GNOME's Files does where
/// that reaches the apps, else as `text/uri-list`.
pub fn copy_files(paths: &[PathBuf]) -> Result<(), String> {
    if super::super::file_clipboard::usable() && super::super::file_clipboard::copy(paths).is_ok() {
        return Ok(());
    }
    with_clipboard(|c| c.set().file_list(paths))
}

pub fn open(path: &Path) {
    reap(Command::new("xdg-open").arg(path).spawn());
}

/// Opens `path` as `open` does, then tells `then` (on another thread) whether xdg-open managed to:
/// it's missing, or fails when there's no browser, over xrdp say.
pub fn open_then(path: &Path, then: impl FnOnce(Result<(), String>) + Send + 'static) {
    match Command::new("xdg-open").arg(path).spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                then(match child.wait() {
                    Ok(status) if status.success() => Ok(()),
                    Ok(status) => Err(format!("xdg-open failed, {status}")),
                    Err(e) => Err(format!("xdg-open: {e}")),
                })
            });
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => then(Err("xdg-open isn't installed".into())),
        Err(e) => then(Err(format!("couldn't run xdg-open: {e}"))),
    }
}

/// Opens the file manager on `path`'s folder with it selected, where the file manager can (GNOME's
/// Files, Dolphin, Nemo and Caja answer `org.freedesktop.FileManager1`), else just the folder.
pub fn show_in_folder(path: &Path) {
    let (path, folder) = (path.to_owned(), path.parent().unwrap_or(path).to_owned());
    std::thread::spawn(move || {
        let shown = zbus::blocking::Connection::session().is_ok_and(|conn| {
            let (uris, startup_id) = (vec![file_uri(&path)], "");
            conn.call_method(Some("org.freedesktop.FileManager1"), "/org/freedesktop/FileManager1", Some("org.freedesktop.FileManager1"), "ShowItems", &(uris, startup_id)).is_ok()
        });
        if !shown {
            open(&folder);
        }
    });
}

/// `path` as a file:// URI, with anything but letters, digits and `/-._~` percent-encoded.
pub(in crate::gallery) fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

/// The desktop's folder chooser, starting in `current`; `None` if it was cancelled.
pub fn pick_folder(title: &str, current: &Path) -> Result<Option<PathBuf>, String> {
    super::super::portal::pick_folder(title, current)
}

/// The desktop's file chooser, offering the files matching `filter` (a name and a pattern).
pub fn pick_file(title: &str, filter: (&str, &str)) -> Result<Option<PathBuf>, String> {
    super::super::portal::pick_file(title, filter)
}

/// The font for text annotations.
pub fn font_bytes() -> Option<Vec<u8>> {
    std::fs::read(font_path()?).ok()
}

/// The desktop's sans-serif, or a common one.
fn font_path() -> Option<PathBuf> {
    let matched = Command::new("fc-match")
        .args(["-f", "%{file}", "sans-serif:semibold"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .filter(|f| f.ends_with(".ttf") || f.ends_with(".otf"));
    let common = [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    ];
    matched.into_iter().chain(common.map(String::from)).map(PathBuf::from).find(|f| f.is_file())
}

/// The programs RSnip runs: opening files and links, finding Pictures and the annotation font,
/// checking for updates (curl or wget), and pushing over SFTP and SMB.
const HELPERS: [&str; 9] = ["xdg-open", "xdg-user-dir", "fc-match", "curl", "wget", "tesseract", "gst-launch-1.0", "sftp", "smbclient"];

/// What System info reports about this machine, from `/etc/os-release`, `/proc` and the session.
pub fn host() -> Host {
    let read = |path: &str| std::fs::read_to_string(path).ok();
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let os = read("/etc/os-release").or_else(|| read("/usr/lib/os-release")).and_then(|t| system_info::os_release_name(&t));
    let desktop = match (var("XDG_CURRENT_DESKTOP"), var("XDG_SESSION_TYPE")) {
        (Some(d), Some(t)) => Some(format!("{d}, {t}")),
        (d, t) => d.or(t),
    };
    let meminfo = read("/proc/meminfo").unwrap_or_default();
    let home = home();
    let install = match package() {
        Some(Package::Deb) => ".deb package",
        Some(Package::Rpm) => ".rpm package",
        // installer/linux/install.sh copies it here.
        None if std::env::current_exe().is_ok_and(|p| p.parent() == Some(home.join(".local/bin").as_path())) => "install.sh",
        None => "Standalone",
    };
    Host {
        os: os.unwrap_or_else(|| std::env::consts::OS.to_string()),
        kernel: read("/proc/sys/kernel/osrelease").map(|k| k.trim().to_string()).filter(|k| !k.is_empty()),
        desktop,
        cpu: read("/proc/cpuinfo").and_then(|t| system_info::cpuinfo_model(&t)),
        threads: std::thread::available_parallelism().map_or(1, |n| n.get()),
        memory: system_info::meminfo(&meminfo, "MemTotal"),
        memory_available: system_info::meminfo(&meminfo, "MemAvailable"),
        install: install.into(),
        program: std::env::current_exe().ok(),
        settings: system_info::tidy_path(&settings_path(), Some(&home)),
        font: font_path(),
        helpers: HELPERS.map(|h| (h, on_path(h))).to_vec(),
        home: Some(home),
    }
}

/// Why H.265 can't be chosen.
pub const HEVC_MISSING: &str = "H.265 needs GStreamer's x265 encoder (gstreamer1.0-plugins-bad on Debian and Ubuntu, gst-plugins-bad on Arch)";

/// What reads the text in screenshots, for Settings.
pub const TEXT_RECOGNITION: &str = "Tesseract";

/// Tesseract's text recognition on an image file, for search, if it's installed. It reads the
/// whole library in the background, so at the lowest priority.
pub fn ocr() -> Option<super::super::env::Ocr> {
    on_path("tesseract").then(|| {
        std::sync::Arc::new(|path: &Path| {
            let img = image::open(path).map_err(|e| e.to_string())?.to_rgba8();
            tesseract(&img, true).map(|words| super::super::words::text(&words))
        }) as super::super::env::Ocr
    })
}

/// Tesseract's text recognition word by word, for copying text out of an image, if it's installed
/// (the `tesseract-ocr` package, or `tesseract` on some distributions).
pub fn read_words() -> Option<super::super::env::ReadWords> {
    on_path("tesseract").then(|| std::sync::Arc::new(|img: &RgbaImage| tesseract(img, false)) as super::super::env::ReadWords)
}

fn tesseract(img: &RgbaImage, background: bool) -> Result<Vec<super::super::words::Word>, String> {
    // It reads small UI text far better enlarged; the boxes are scaled back afterwards.
    let scale = if img.width().max(img.height()) <= 2000 { 2 } else { 1 };
    let big;
    let img = if scale == 1 {
        img
    } else {
        big = image::imageops::resize(img, img.width() * scale, img.height() * scale, image::imageops::FilterType::CatmullRom);
        &big
    };
    let mut png = Vec::new();
    let rgb = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
    rgb.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).map_err(|e| e.to_string())?;
    let mut command = Command::new("tesseract");
    // On one core it's several times faster: on several, its threads mostly spin waiting for each
    // other, worst on a virtual machine (0.15 s rather than 0.58 s, on all four of one's cores).
    command.env("OMP_THREAD_LIMIT", "1");
    if background {
        use std::os::unix::process::CommandExt;
        // SAFETY: only setpriority, which is async-signal-safe, between fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::setpriority(libc::PRIO_PROCESS, 0, 19);
                Ok(())
            });
        }
    }
    let out = command
        .args(["stdin", "-", "tsv"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            // It reads the whole image before writing anything, so this can't block on its output.
            child.stdin.take().expect("piped").write_all(&png)?;
            child.wait_with_output()
        });
    let out = out.map_err(|e| format!("Couldn't run Tesseract: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Tesseract couldn't read the text: {}", why.lines().last().unwrap_or("").trim()));
    }
    Ok(super::super::words::from_tesseract_tsv(&String::from_utf8_lossy(&out.stdout), 1.0 / scale as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_files_for_the_file_manager() {
        let path = Path::new("/home/a/RSnip/Recording 2026-10-24 091500 (trimmed)#1.mp4");
        assert_eq!(file_uri(path), "file:///home/a/RSnip/Recording%202026-10-24%20091500%20%28trimmed%29%231.mp4");
        assert_eq!(file_uri(Path::new("/tmp/café.png")), "file:///tmp/caf%C3%A9.png");
    }

    #[test]
    fn quotes_paths_for_the_autostart_entry() {
        assert_eq!(desktop_quote("/home/a b/.local/bin/rsnip"), r#""/home/a b/.local/bin/rsnip""#);
        assert_eq!(desktop_quote(r#"/x/$y"z\w"#), r#""/x/\$y\"z\\w""#);
        assert_eq!(desktop_quote("/opt/100%/rsnip"), r#""/opt/100%%/rsnip""#, "a % would be a field code");
    }
}
