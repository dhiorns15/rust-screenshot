//! Updating RSnip.app on macOS: download the release's zip of the app (checked against GitHub's
//! SHA-256), unpack it with `ditto` into a private folder beside the installed app, check that
//! what came out is RSnip, this version, for Apple Silicon and signed as the installed app is, and
//! only then swap it in. The running processes keep the old program open until they're restarted
//! (see `platform::relaunch_when_closed`).
//!
//! What a new app is held to depends on how the installed one is signed. One signed with a
//! certificate has a designated requirement (its certificate and bundle id): the new one must meet
//! it, so a copy signed by anyone else, or ad hoc, never replaces it. An ad-hoc signed app has no
//! identity beyond its own code's hash, which every new build changes, so there's nothing to hold
//! the new one to: then the SHA-256 GitHub gives over HTTPS is the check, as it is for the Linux
//! packages, along with the new app's own signature being whole.

use std::fs::File;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{fetch, sha256_hex, Release};

/// The bundle id every RSnip.app has (installer/macos/Info.plist).
pub const BUNDLE_ID: &str = "io.github.dhiorns15.RSnip";
/// What the release's zip holds, alone at its top (installer/macos/build.sh).
const APP: &str = "RSnip.app";
/// The start of the names of the folders an update works in beside the app. Hidden; anything left
/// with this name (by an update that was stopped halfway) is removed by the next one.
const WORK_PREFIX: &str = ".rsnip-update-";
/// The extended attribute macOS marks downloaded files with.
const QUARANTINE: &std::ffi::CStr = c"com.apple.quarantine";

/// Downloads `release`'s app and installs it over `app`, the installed RSnip.app (see
/// `platform::app_install`), holding the lock at `lock` meanwhile so that two updates never run at
/// once. Nothing is left behind, whether it's installed or not.
pub fn install(release: &Release, app: &Path, lock: &Path) -> Result<(), String> {
    let download = release.app.as_ref().ok_or_else(|| format!("RSnip {} has no macOS app to install; download it from the release page instead", release.version))?;
    let _lock = Lock::take(lock)?;
    remove_leftovers(app);
    let bytes = fetch(download, "app")?;
    let work = Work::new(app)?;
    let zip = work.save("RSnip.zip", &bytes)?;
    install_zip(app, &zip, download.sha256.as_deref().unwrap_or_default(), &release.version.to_string(), &work)
}

/// Installs the app zipped at `zip` over `app`, if the zip's SHA-256 is `sha256` and the app in it
/// is RSnip `version` (as its Info.plist's CFBundleVersion says: "0.11.0", "0.11.0-rc1"), checked
/// as the module says, unpacking it in `work`.
pub fn install_zip(app: &Path, zip: &Path, sha256: &str, version: &str, work: &Work) -> Result<(), String> {
    let bytes = std::fs::read(zip).map_err(|e| format!("Couldn't read the download: {}", why(&e)))?;
    if sha256.is_empty() || sha256_hex(&bytes) != sha256 {
        return Err("The download doesn't match the checksum GitHub gave for it: it was damaged or changed on the way. Try again".into());
    }
    drop(bytes);
    check_listing(zip)?;
    let unpacked = work.dir.join("unpacked");
    std::fs::create_dir(&unpacked).map_err(|e| format!("Couldn't unpack the update: {}", why(&e)))?;
    unpack(zip, &unpacked)?;
    let new = check_unpacked(&unpacked, version)?;
    remove_quarantine(&new);
    check_signature(&new)?;
    match signing(app)? {
        Signing::AdHoc => {}
        Signing::Certificate(requirement) => check_requirement(&new, &requirement)?,
    }
    swap(app, &new, &work.dir)
}

/// A folder an update works in, made only this user's (0700) with a name no one can guess, and
/// removed with all that's in it when dropped. Beside the app if it can be, on the same disk, so
/// the new app is moved into place by renaming it; else in the user's temp folder, and then it's
/// copied into place (see `swap`).
pub struct Work {
    pub dir: PathBuf,
}

impl Work {
    pub fn new(app: &Path) -> Result<Work, String> {
        let beside = app.parent().map(|parent| private_dir(parent, WORK_PREFIX));
        match beside {
            Some(Ok(dir)) => Ok(Work { dir }),
            _ => private_dir(&std::env::temp_dir(), "rsnip-update-").map(|dir| Work { dir }).map_err(|e| format!("Couldn't make a folder to download the update into: {}", why(&e))),
        }
    }

    /// Writes `bytes` to a new file `name` in the folder.
    pub fn save(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let path = self.dir.join(name);
        let written = File::options().write(true).create_new(true).mode(0o600).open(&path).and_then(|mut file| file.write_all(bytes));
        written.map_err(|e| format!("Couldn't save the download: {}", why(&e)))?;
        Ok(path)
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        remove_all(&self.dir);
    }
}

/// A new folder in `parent` named `prefix` and six random characters, only this user's (mkdtemp
/// makes it 0700).
fn private_dir(parent: &Path, prefix: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut template = parent.join(format!("{prefix}XXXXXX")).into_os_string().into_vec();
    template.push(0);
    // SAFETY: a NUL-terminated template, which mkdtemp fills in.
    if unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) }.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    template.pop();
    Ok(PathBuf::from(std::ffi::OsString::from_vec(template)))
}

/// Removes `path` and everything in it, without following links: what `remove_dir_all` does, but
/// it also gets through folders with no write permission (an app could hold some).
fn remove_all(path: &Path) {
    if std::fs::remove_dir_all(path).is_ok() || std::fs::symlink_metadata(path).is_err() {
        return;
    }
    fn writable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = std::fs::symlink_metadata(path) else { return };
        if meta.is_dir() {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(meta.permissions().mode() | 0o700));
            for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
                writable(&entry.path());
            }
        }
    }
    writable(path);
    let _ = std::fs::remove_dir_all(path);
}

/// Removes what updates stopped halfway left beside `app`: this user's own folders named
/// `WORK_PREFIX`. Only while holding the update lock, so never another update's.
fn remove_leftovers(app: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Some(parent) = app.parent() else { return };
    let uid = unsafe { libc::getuid() };
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let ours = entry.file_name().as_bytes().starts_with(WORK_PREFIX.as_bytes());
        if ours && std::fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_dir() && m.uid() == uid) {
            remove_all(&entry.path());
        }
    }
}

/// The update lock, held until dropped.
struct Lock(#[allow(dead_code)] File);

impl Lock {
    fn take(path: &Path) -> Result<Lock, String> {
        let file = File::options().create(true).truncate(false).write(true).open(path).map_err(|e| format!("Couldn't start the update: {}", why(&e)))?;
        match file.try_lock() {
            Ok(()) => Ok(Lock(file)),
            Err(std::fs::TryLockError::WouldBlock) => Err("Another update of RSnip is being installed. Wait for it to finish".into()),
            Err(std::fs::TryLockError::Error(e)) => Err(format!("Couldn't start the update: {}", why(&e))),
        }
    }
}

/// `e` in a few plain words, saying what to do where there's something to do.
fn why(e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::StorageFull => "there isn't enough room on the disk; free some space and try again".into(),
        ErrorKind::ReadOnlyFilesystem => "the disk it's on can't be changed".into(),
        ErrorKind::PermissionDenied => "you aren't allowed to change it; download the new version instead".into(),
        _ => e.to_string(),
    }
}

/// What a program RSnip ran said went wrong, or how it ended if it said nothing; with the
/// disk-full advice when that's what it was.
fn complaint(program: &str, out: &std::process::Output) -> String {
    let said = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if said.contains("No space left on device") {
        return "there isn't enough room on the disk; free some space and try again".into();
    }
    if said.is_empty() {
        format!("{program} failed ({})", out.status)
    } else {
        said
    }
}

/// Runs `program` with `args` (never through a shell) and returns what it printed.
fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<std::process::Output, String> {
    Command::new(program).args(args).output().map_err(|e| format!("Couldn't run {program}: {e}"))
}

/// Refuses a zip that would put anything outside the folder it's unpacked in (a name starting at
/// `/` or going up with `..`), or that holds links: RSnip.app has none, and a link unpacked first
/// could take what's unpacked after it anywhere.
fn check_listing(zip: &Path) -> Result<(), String> {
    let names = run("/usr/bin/zipinfo", &["-1".as_ref(), zip.as_os_str()])?;
    if !names.status.success() {
        return Err(format!("The download isn't a zip that can be read: {}", complaint("zipinfo", &names)));
    }
    let names = String::from_utf8_lossy(&names.stdout).into_owned();
    if let Some(name) = names.lines().find(|name| name.starts_with('/') || name.split('/').any(|part| part == "..")) {
        return Err(format!("The update would unpack outside its folder ({name}), so it isn't installed"));
    }
    let long = run("/usr/bin/zipinfo", &["-s".as_ref(), zip.as_os_str()])?;
    let long = String::from_utf8_lossy(&long.stdout).into_owned();
    if let Some(line) = long.lines().find(|line| is_link_entry(line)) {
        let name = line.split_whitespace().last().unwrap_or_default();
        return Err(format!("The update holds a link ({name}), which RSnip.app never has, so it isn't installed"));
    }
    Ok(())
}

/// Whether a line of `zipinfo -s` is a link's: its permissions are first, "lrwxr-xr-x".
fn is_link_entry(line: &str) -> bool {
    line.split_whitespace().next().is_some_and(|perms| perms.len() == 10 && perms.starts_with('l'))
}

/// Unpacks `zip` into the folder `into` with `ditto`, as it was packed, without marking what comes
/// out as downloaded (`--noqtn`).
fn unpack(zip: &Path, into: &Path) -> Result<(), String> {
    let out = run("/usr/bin/ditto", &["-x".as_ref(), "-k".as_ref(), "--noqtn".as_ref(), zip.as_os_str(), into.as_os_str()])?;
    if !out.status.success() {
        return Err(format!("Couldn't unpack the update: {}", complaint("ditto", &out)));
    }
    Ok(())
}

/// The app unpacked into `dir`, if it's what an update should be: `dir` holds RSnip.app and
/// nothing else, a folder with no links in it, whose Info.plist has RSnip's bundle id and
/// `version`, and whose program is RSnip's, for Apple Silicon.
fn check_unpacked(dir: &Path, version: &str) -> Result<PathBuf, String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).map_err(|e| format!("Couldn't read the unpacked update: {}", why(&e)))?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    if names != [APP] {
        let held = if names.is_empty() { "nothing".to_owned() } else { names.join(", ") };
        return Err(format!("The update should hold RSnip.app alone, but holds {held}, so it isn't installed"));
    }
    let app = dir.join(APP);
    if !std::fs::symlink_metadata(&app).is_ok_and(|m| m.is_dir()) {
        return Err("The update's RSnip.app isn't a folder, so it isn't installed".into());
    }
    if let Some(link) = first_link(&app) {
        let inside = link.strip_prefix(dir).unwrap_or(&link);
        return Err(format!("The update holds a link ({}), which RSnip.app never has, so it isn't installed", inside.display()));
    }
    let plist = app.join("Contents").join("Info.plist");
    if !std::fs::symlink_metadata(&plist).is_ok_and(|m| m.is_file()) {
        return Err("The update's RSnip.app has no Info.plist, so it isn't installed".into());
    }
    let id = plist_value(&plist, "CFBundleIdentifier").unwrap_or_default();
    if id != BUNDLE_ID {
        let id = if id.is_empty() { "none".to_owned() } else { id };
        return Err(format!("The update isn't RSnip (its bundle id is {id}, not {BUNDLE_ID}), so it isn't installed"));
    }
    let found = plist_value(&plist, "CFBundleVersion").unwrap_or_default();
    if found != version {
        let found = if found.is_empty() { "unknown".to_owned() } else { found };
        return Err(format!("The update is version {found}, not {version} as GitHub says, so it isn't installed"));
    }
    if plist_value(&plist, "CFBundleExecutable").as_deref() != Some("rsnip") {
        return Err("The update's RSnip.app doesn't start RSnip's program, so it isn't installed".into());
    }
    let program = app.join("Contents").join("MacOS").join("rsnip");
    let executable = std::fs::symlink_metadata(&program).is_ok_and(|m| {
        use std::os::unix::fs::PermissionsExt;
        m.is_file() && m.permissions().mode() & 0o100 != 0
    });
    if !executable {
        return Err("The update's RSnip.app has no program in it (Contents/MacOS/rsnip), so it isn't installed".into());
    }
    let mut head = [0u8; 4096];
    let read = File::open(&program).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).unwrap_or(0);
    if !arm64(&head[..read]) {
        return Err("The update's program isn't for Apple Silicon (arm64), so it isn't installed".into());
    }
    Ok(app)
}

/// The first link in the folder `dir` or anywhere under it.
fn first_link(dir: &Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_symlink() => return Some(path),
            Ok(m) if m.is_dir() => {
                if let Some(link) = first_link(&path) {
                    return Some(link);
                }
            }
            _ => {}
        }
    }
    None
}

/// The text of `key` in the property list at `plist`, as `plutil` reads it.
fn plist_value(plist: &Path, key: &str) -> Option<String> {
    let out = run("/usr/bin/plutil", &["-extract".as_ref(), key.as_ref(), "raw".as_ref(), "-o".as_ref(), "-".as_ref(), plist.as_os_str()]).ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_owned())
}

/// The Mach-O CPU type of Apple Silicon.
const CPU_TYPE_ARM64: u32 = 0x0100_000c;

/// Whether `head`, the start of a program, is a Mach-O program for Apple Silicon: one for arm64
/// alone, or a universal one with an arm64 part.
fn arm64(head: &[u8]) -> bool {
    let word = |at: usize, big: bool| -> Option<u32> {
        let bytes: [u8; 4] = head.get(at..at + 4)?.try_into().ok()?;
        Some(if big { u32::from_be_bytes(bytes) } else { u32::from_le_bytes(bytes) })
    };
    match word(0, true) {
        // MH_MAGIC_64, little-endian, then the CPU type.
        Some(0xcffa_edfe) => word(4, false) == Some(CPU_TYPE_ARM64),
        // FAT_MAGIC and FAT_MAGIC_64 (big-endian): how many parts, then each part's CPU type
        // first in its 20 or 32 bytes.
        Some(magic @ (0xcafe_babe | 0xcafe_babf)) => {
            let size = if magic == 0xcafe_babe { 20 } else { 32 };
            let parts = word(4, true).unwrap_or(0).min(64) as usize;
            (0..parts).any(|i| word(8 + i * size, true) == Some(CPU_TYPE_ARM64))
        }
        _ => false,
    }
}

/// Takes macOS's "downloaded" mark off everything in `app`, without following links, so it opens
/// without Gatekeeper's first-open check moving it elsewhere: it was checked here instead.
fn remove_quarantine(app: &Path) {
    let Ok(path) = std::ffi::CString::new(app.as_os_str().as_bytes()) else { return };
    // SAFETY: NUL-terminated strings; a missing attribute is an error that's ignored.
    unsafe { libc::removexattr(path.as_ptr(), QUARANTINE.as_ptr(), libc::XATTR_NOFOLLOW) };
    if std::fs::symlink_metadata(app).is_ok_and(|m| m.is_dir()) {
        for entry in std::fs::read_dir(app).into_iter().flatten().flatten() {
            remove_quarantine(&entry.path());
        }
    }
}

/// Whether `codesign` finds `app`'s signature whole and strictly valid, nested code included.
fn check_signature(app: &Path) -> Result<(), String> {
    let out = run("/usr/bin/codesign", &["--verify".as_ref(), "--deep".as_ref(), "--strict".as_ref(), app.as_os_str()])?;
    if !out.status.success() {
        return Err(format!("The new RSnip.app's signature doesn't check out, so it was changed after it was signed and isn't installed: {}", complaint("codesign", &out)));
    }
    Ok(())
}

/// Whether `app` meets `requirement`, the installed app's designated requirement (see `signing`).
fn check_requirement(app: &Path, requirement: &str) -> Result<(), String> {
    let requirement = format!("={requirement}");
    let out = run("/usr/bin/codesign", &["--verify".as_ref(), "--deep".as_ref(), "--strict".as_ref(), "-R".as_ref(), requirement.as_ref(), app.as_os_str()])?;
    match out.status.code() {
        Some(0) => Ok(()),
        // "failed to satisfy specified code requirement(s)"
        Some(3) => Err("The new RSnip.app isn't signed as this one is (by the same developer), so it won't replace it. If you trust it, download it from the release page instead".into()),
        _ => Err(format!("Couldn't check how the new RSnip.app is signed: {}", complaint("codesign", &out))),
    }
}

/// How an app is signed, as far as what an update must match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signing {
    /// Ad hoc (or not at all): known only by its code's hash.
    AdHoc,
    /// With a certificate: its designated requirement, which a new app must meet.
    Certificate(String),
}

/// How the app at `app` is signed, from `codesign -dv -r-`.
pub fn signing(app: &Path) -> Result<Signing, String> {
    let out = run("/usr/bin/codesign", &["-d".as_ref(), "-v".as_ref(), "-r-".as_ref(), app.as_os_str()])?;
    parse_signing(out.status.success(), &String::from_utf8_lossy(&out.stdout), &String::from_utf8_lossy(&out.stderr))
}

/// `signing`, from whether `codesign -dv -r-` succeeded and what it printed: the details go to
/// stderr ("Signature=adhoc" when ad hoc), the designated requirement to stdout ("designated =>
/// …", or "# designated => cdhash …" when it's only implied, as it is for ad hoc).
fn parse_signing(ok: bool, out: &str, err: &str) -> Result<Signing, String> {
    if !ok {
        // An app that isn't signed at all can only be held to its hash, as an ad-hoc one.
        if err.contains("not signed at all") {
            return Ok(Signing::AdHoc);
        }
        return Err(format!("Couldn't tell how this copy of RSnip is signed: {}", err.trim()));
    }
    if err.lines().any(|line| line.trim() == "Signature=adhoc") {
        return Ok(Signing::AdHoc);
    }
    match out.lines().chain(err.lines()).find_map(|line| line.trim().strip_prefix("designated => ")) {
        Some(requirement) if !requirement.trim().is_empty() => Ok(Signing::Certificate(requirement.trim().to_owned())),
        _ => Err("Couldn't tell how this copy of RSnip is signed: codesign gave no designated requirement".into()),
    }
}

/// Renames `from` to `to`, unless something is at `to` already (never replacing it).
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| std::io::Error::from(ErrorKind::InvalidInput));
    let (from, to) = (c(from)?, c(to)?);
    // SAFETY: NUL-terminated paths.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Puts the app `new` in the place of the installed `app`: the installed one is moved aside, the
/// new one moved in, and only then the old one removed. If the new one can't be moved in, the old
/// one goes back. `work` is the update's own folder: beside the app, on its disk, the old one is
/// moved into it and the new one moved (renamed) out of it; in the temp folder, on another disk,
/// the old one is moved aside in its own folder under a hidden name and the new one is copied.
pub fn swap(app: &Path, new: &Path, work: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let name = app.file_name().map_or_else(|| APP.into(), |n| n.to_string_lossy().into_owned());
    let parent = app.parent().ok_or("RSnip.app isn't in a folder")?;
    let same_disk = matches!((std::fs::metadata(parent), std::fs::metadata(work)), (Ok(p), Ok(w)) if p.dev() == w.dev());
    let aside = if same_disk {
        work.join("old.app")
    } else {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        parent.join(format!("{WORK_PREFIX}old-{}-{nanos}", std::process::id()))
    };
    if !std::fs::symlink_metadata(app).is_ok_and(|m| m.is_dir()) {
        return Err(format!("{} isn't there any more: it was moved or renamed after RSnip was opened. Quit RSnip and open it again, then update", app.display()));
    }
    rename_new(app, &aside).map_err(|e| format!("Couldn't move the installed {name} aside to replace it: {}", why(&e)))?;
    let moved_in = if same_disk { rename_new(new, app) } else { copy_new(new, app) };
    if let Err(e) = moved_in {
        return match rename_new(&aside, app) {
            Ok(()) => Err(format!("Couldn't put the new {name} in place ({}); the installed one is as it was", why(&e))),
            Err(back) => Err(format!("Couldn't put the new {name} in place ({}), nor the installed one back ({}): it's at {}. Move it back to {} yourself", why(&e), why(&back), aside.display(), app.display())),
        };
    }
    remove_all(&aside);
    Ok(())
}

/// Copies the app `new` to `to`, where nothing may be yet, with `ditto` (which keeps its signature
/// and attributes); what it copied is removed again if it fails.
fn copy_new(new: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(ErrorKind::AlreadyExists.into());
    }
    if !std::fs::symlink_metadata(new).is_ok_and(|m| m.is_dir()) {
        return Err(ErrorKind::NotFound.into());
    }
    let out = Command::new("/usr/bin/ditto").arg(new).arg(to).output()?;
    if out.status.success() {
        return Ok(());
    }
    remove_all(to);
    let said = String::from_utf8_lossy(&out.stderr);
    Err(if said.contains("No space left on device") { ErrorKind::StorageFull.into() } else { std::io::Error::other(said.trim().to_owned()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of the test's own in the temp folder, removed when dropped: every bundle these
    /// tests make or replace is in one.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("rsnip-app-update-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Temp(dir.canonicalize().unwrap())
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            remove_all(&self.0);
        }
    }

    /// The smallest arm64 program, built once with the C compiler (the Command Line Tools'),
    /// linker-signed ad hoc as every arm64 program is.
    fn program(dir: &Path) -> PathBuf {
        let source = dir.join("main.c");
        std::fs::write(&source, "int main(void) { return 0; }\n").unwrap();
        let program = dir.join("program");
        let built = Command::new("cc").arg("-o").arg(&program).arg(&source).status().unwrap();
        assert!(built.success());
        program
    }

    /// A fake RSnip.app at `at` with `id` and `version`, its program `program`, signed ad hoc.
    fn bundle(at: &Path, id: &str, version: &str, program: &Path) {
        std::fs::create_dir_all(at.join("Contents/MacOS")).unwrap();
        std::fs::copy(program, at.join("Contents/MacOS/rsnip")).unwrap();
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{id}</string>
<key>CFBundleExecutable</key><string>rsnip</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>{version}</string>
</dict></plist>
"#
        );
        std::fs::write(at.join("Contents/Info.plist"), plist).unwrap();
        let signed = Command::new("codesign").args(["--force", "--sign", "-", "--identifier", id]).arg(at).output().unwrap();
        assert!(signed.status.success(), "{}", String::from_utf8_lossy(&signed.stderr));
    }

    /// Zips the folder `app` as installer/macos/build.sh does.
    fn zip(app: &Path, to: &Path) {
        let zipped = Command::new("ditto").args(["-c", "-k", "--keepParent"]).arg(app).arg(to).status().unwrap();
        assert!(zipped.success());
    }

    fn sha256_of(path: &Path) -> String {
        sha256_hex(&std::fs::read(path).unwrap())
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn checks_the_unpacked_app_before_anything_is_replaced() {
        let t = Temp::new("check");
        let program = program(&t.0);
        let make = |name: &str| {
            let dir = t.0.join(name);
            std::fs::create_dir(&dir).unwrap();
            dir
        };

        let good = make("good");
        bundle(&good.join(APP), BUNDLE_ID, "0.11.0-rc1", &program);
        assert_eq!(check_unpacked(&good, "0.11.0-rc1").unwrap(), good.join(APP));
        assert_eq!(check_unpacked(&good, "0.11.0").unwrap_err(), "The update is version 0.11.0-rc1, not 0.11.0 as GitHub says, so it isn't installed");

        let other = make("other-id");
        bundle(&other.join(APP), "com.example.Other", "0.11.0", &program);
        assert_eq!(check_unpacked(&other, "0.11.0").unwrap_err(), "The update isn't RSnip (its bundle id is com.example.Other, not io.github.dhiorns15.RSnip), so it isn't installed");

        let no_program = make("no-program");
        bundle(&no_program.join(APP), BUNDLE_ID, "0.11.0", &program);
        std::fs::remove_file(no_program.join("RSnip.app/Contents/MacOS/rsnip")).unwrap();
        assert_eq!(check_unpacked(&no_program, "0.11.0").unwrap_err(), "The update's RSnip.app has no program in it (Contents/MacOS/rsnip), so it isn't installed");

        let not_arm = make("not-arm64");
        bundle(&not_arm.join(APP), BUNDLE_ID, "0.11.0", &program);
        std::fs::write(not_arm.join("RSnip.app/Contents/MacOS/rsnip"), "#!/bin/sh\n").unwrap();
        assert_eq!(check_unpacked(&not_arm, "0.11.0").unwrap_err(), "The update's program isn't for Apple Silicon (arm64), so it isn't installed");

        let two = make("two");
        bundle(&two.join(APP), BUNDLE_ID, "0.11.0", &program);
        std::fs::create_dir(two.join("Other.app")).unwrap();
        assert_eq!(check_unpacked(&two, "0.11.0").unwrap_err(), "The update should hold RSnip.app alone, but holds Other.app, RSnip.app, so it isn't installed");
        assert_eq!(check_unpacked(&make("empty"), "0.11.0").unwrap_err(), "The update should hold RSnip.app alone, but holds nothing, so it isn't installed");

        // A link at the top, to an app somewhere else, isn't taken for one.
        let link = make("link");
        std::os::unix::fs::symlink(good.join(APP), link.join(APP)).unwrap();
        assert_eq!(check_unpacked(&link, "0.11.0-rc1").unwrap_err(), "The update's RSnip.app isn't a folder, so it isn't installed");
        // Nor one inside it.
        let inner = make("inner-link");
        bundle(&inner.join(APP), BUNDLE_ID, "0.11.0", &program);
        std::os::unix::fs::symlink("/etc", inner.join("RSnip.app/Contents/etc")).unwrap();
        assert_eq!(check_unpacked(&inner, "0.11.0").unwrap_err(), "The update holds a link (RSnip.app/Contents/etc), which RSnip.app never has, so it isn't installed");
    }

    #[test]
    fn refuses_a_zip_that_reaches_outside_its_folder_or_holds_links() {
        let t = Temp::new("listing");
        let program = program(&t.0);
        bundle(&t.0.join("ok/RSnip.app"), BUNDLE_ID, "0.11.0", &program);
        zip(&t.0.join("ok/RSnip.app"), &t.0.join("ok.zip"));
        check_listing(&t.0.join("ok.zip")).unwrap();

        std::fs::create_dir_all(t.0.join("link/RSnip.app")).unwrap();
        std::os::unix::fs::symlink("/etc", t.0.join("link/RSnip.app/etc")).unwrap();
        zip(&t.0.join("link/RSnip.app"), &t.0.join("link.zip"));
        assert_eq!(check_listing(&t.0.join("link.zip")).unwrap_err(), "The update holds a link (RSnip.app/etc), which RSnip.app never has, so it isn't installed");
        // A link at the top, too.
        std::os::unix::fs::symlink(t.0.join("ok/RSnip.app"), t.0.join("RSnip.app")).unwrap();
        let zipped = Command::new("zip").args(["-q", "-y"]).arg(t.0.join("top.zip")).arg("RSnip.app").current_dir(&t.0).status().unwrap();
        assert!(zipped.success());
        assert!(check_listing(&t.0.join("top.zip")).unwrap_err().starts_with("The update holds a link (RSnip.app)"));

        // zip stores the names it's given, ".." and all.
        std::fs::write(t.0.join("evil"), "x").unwrap();
        std::fs::create_dir(t.0.join("sub")).unwrap();
        let zipped = Command::new("zip").args(["-q"]).arg(t.0.join("up.zip")).arg("../evil").current_dir(t.0.join("sub")).status().unwrap();
        assert!(zipped.success());
        assert_eq!(check_listing(&t.0.join("up.zip")).unwrap_err(), "The update would unpack outside its folder (../evil), so it isn't installed");

        std::fs::write(t.0.join("not.zip"), "not a zip").unwrap();
        assert!(check_listing(&t.0.join("not.zip")).unwrap_err().starts_with("The download isn't a zip that can be read"));
        assert!(is_link_entry("lrwxr-xr-x  2.1 unx        4 b- stor 26-Nov-28 13:49 x/evil") && !is_link_entry("drwxr-xr-x  2.1 unx        0 bx stor 26-Nov-28 13:49 RSnip.app/"));
    }

    #[test]
    fn knows_an_apple_silicon_program() {
        let thin = [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0x00, 0x00, 0x01];
        assert!(arm64(&thin));
        let intel = [0xcf, 0xfa, 0xed, 0xfe, 0x07, 0x00, 0x00, 0x01];
        assert!(!arm64(&intel));
        // Universal: two parts, x86_64 then arm64.
        let mut fat = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2];
        fat.extend([0x01, 0, 0, 0x07].iter().chain(&[0; 16]));
        fat.extend([0x01, 0, 0, 0x0c].iter().chain(&[0; 16]));
        assert!(arm64(&fat));
        assert!(!arm64(&fat[..28]), "the arm64 part cut off");
        assert!(!arm64(b"#!/bin/sh\n") && !arm64(b""));
        assert!(arm64(&std::fs::read(std::env::current_exe().unwrap()).unwrap()[..4096]), "this test's own program");
    }

    #[test]
    fn reads_how_an_app_is_signed() {
        let adhoc_err = "Executable=/A/RSnip.app/Contents/MacOS/rsnip\nIdentifier=io.github.dhiorns15.RSnip\nFormat=app bundle with Mach-O thin (arm64)\nCodeDirectory v=20400 size=274 flags=0x2(adhoc) hashes=2+3 location=embedded\nSignature=adhoc\nTeamIdentifier=not set\n";
        let adhoc_out = "# designated => cdhash H\"eaef3632383b5fb5d7361ac81609164ca96ecb70\"\n";
        assert_eq!(parse_signing(true, adhoc_out, adhoc_err), Ok(Signing::AdHoc));
        // As a Developer ID signed app prints it.
        let signed_err = "Executable=/A/RSnip.app/Contents/MacOS/rsnip\nIdentifier=io.github.dhiorns15.RSnip\nCodeDirectory v=20500 size=1234 flags=0x10000(runtime) hashes=28+7 location=embedded\nSignature size=9000\nAuthority=Developer ID Application: Someone (ABCDE12345)\nAuthority=Developer ID Certification Authority\nAuthority=Apple Root CA\nTeamIdentifier=ABCDE12345\n";
        let requirement = r#"identifier "io.github.dhiorns15.RSnip" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] /* exists */ and certificate leaf[field.1.2.840.113635.100.6.1.13] /* exists */ and certificate leaf[subject.OU] = ABCDE12345"#;
        assert_eq!(parse_signing(true, &format!("designated => {requirement}\n"), signed_err), Ok(Signing::Certificate(requirement.into())));
        assert_eq!(parse_signing(false, "", "/A/RSnip.app: code object is not signed at all\n"), Ok(Signing::AdHoc));
        assert!(parse_signing(false, "", "/A/RSnip.app: No such file or directory\n").unwrap_err().starts_with("Couldn't tell how this copy of RSnip is signed"));
        assert!(parse_signing(true, "", signed_err).is_err(), "a certificate but no requirement isn't taken for ad hoc");
    }

    #[test]
    fn holds_a_new_app_to_the_installed_ones_signature() {
        let t = Temp::new("signature");
        let program = program(&t.0);
        let new = t.0.join("new/RSnip.app");
        bundle(&new, BUNDLE_ID, "0.11.0", &program);
        check_signature(&new).unwrap();
        assert_eq!(signing(&new), Ok(Signing::AdHoc));

        // No certificate can be made here without a keychain prompt, so the installed app's
        // requirement is one as a certificate-signed RSnip has: an ad-hoc app never meets it.
        let developer = r#"identifier "io.github.dhiorns15.RSnip" and anchor apple generic and certificate leaf[subject.OU] = ABCDE12345"#;
        assert_eq!(check_requirement(&new, developer).unwrap_err(), "The new RSnip.app isn't signed as this one is (by the same developer), so it won't replace it. If you trust it, download it from the release page instead");
        // One it does meet, to show the requirement is what's checked.
        check_requirement(&new, r#"identifier "io.github.dhiorns15.RSnip""#).unwrap();
        assert!(check_requirement(&new, "not a requirement").unwrap_err().starts_with("Couldn't check how the new RSnip.app is signed"));
        // A real certificate-signed app's requirement, read as the installed app's is (only read).
        let calculator = Path::new("/System/Applications/Calculator.app");
        if calculator.exists() {
            let Ok(Signing::Certificate(apple)) = signing(calculator) else { panic!("Calculator is signed by Apple") };
            assert_eq!(apple, r#"identifier "com.apple.calculator" and anchor apple"#);
            check_requirement(calculator, &apple).unwrap();
            assert!(check_requirement(&new, &apple).unwrap_err().starts_with("The new RSnip.app isn't signed as this one is"));
        }

        // Changed after signing.
        std::fs::write(new.join("Contents/MacOS/extra"), "added").unwrap();
        let e = check_signature(&new).unwrap_err();
        assert!(e.starts_with("The new RSnip.app's signature doesn't check out, so it was changed after it was signed and isn't installed: "), "{e}");
    }

    #[test]
    fn swaps_the_app_and_puts_the_old_one_back_if_the_new_one_cant_go_in() {
        let t = Temp::new("swap");
        let app = t.0.join("Applications/RSnip.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(app.join("Contents/version"), "old").unwrap();
        let work = Work::new(&app).unwrap();
        assert_eq!(work.dir.parent(), app.parent(), "beside the app");
        assert!(work.dir.file_name().unwrap().to_string_lossy().starts_with(WORK_PREFIX));
        let new = work.dir.join("unpacked/RSnip.app");
        std::fs::create_dir_all(new.join("Contents")).unwrap();
        std::fs::write(new.join("Contents/version"), "new").unwrap();

        // The new one isn't there to move in: the old one is put back.
        let missing = work.dir.join("unpacked/Missing.app");
        let e = swap(&app, &missing, &work.dir).unwrap_err();
        assert!(e.starts_with("Couldn't put the new RSnip.app in place (") && e.ends_with("); the installed one is as it was"), "{e}");
        assert_eq!(read(&app.join("Contents/version")), "old");
        assert!(!work.dir.join("old.app").exists());

        swap(&app, &new, &work.dir).unwrap();
        assert_eq!(read(&app.join("Contents/version")), "new");
        assert!(!new.exists() && !work.dir.join("old.app").exists(), "the old one is gone");
        drop(work);
        let left: Vec<_> = std::fs::read_dir(t.0.join("Applications")).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, ["RSnip.app"], "nothing left beside it");

        // Not there at all (moved since RSnip was opened).
        let gone = t.0.join("Applications/Gone.app");
        let work = Work::new(&app).unwrap();
        assert!(swap(&gone, &new, &work.dir).unwrap_err().contains("was moved or renamed after RSnip was opened"));
    }

    #[test]
    fn copies_the_app_in_when_its_work_folder_is_on_another_disk() {
        let t = Temp::new("copy");
        let app = t.0.join("RSnip.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(app.join("Contents/version"), "old").unwrap();
        let new = t.0.join("elsewhere/RSnip.app");
        std::fs::create_dir_all(new.join("Contents")).unwrap();
        std::fs::write(new.join("Contents/version"), "new").unwrap();
        copy_new(&new, &t.0.join("Copy.app")).unwrap();
        assert_eq!(read(&t.0.join("Copy.app/Contents/version")), "new");
        assert_eq!(copy_new(&new, &app).unwrap_err().kind(), ErrorKind::AlreadyExists, "never over something");
        assert_eq!(read(&app.join("Contents/version")), "old");
        assert_eq!(copy_new(&t.0.join("missing"), &t.0.join("Other.app")).unwrap_err().kind(), ErrorKind::NotFound);
        assert!(!t.0.join("Other.app").exists());
    }

    #[test]
    fn one_update_at_a_time() {
        let t = Temp::new("lock");
        let lock = t.0.join("update.lock");
        let held = Lock::take(&lock).unwrap();
        // A second open of the file is refused while the first holds it, in this process too.
        assert_eq!(Lock::take(&lock).err().unwrap(), "Another update of RSnip is being installed. Wait for it to finish");
        drop(held);
        // Free again, once any program another test is starting has let go of its copy of the
        // file (a child holds it from fork until exec closes it).
        let start = std::time::Instant::now();
        while Lock::take(&lock).is_err() {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "never let go of");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn removes_what_an_update_left_halfway_and_nothing_else() {
        let t = Temp::new("leftovers");
        let app = t.0.join("RSnip.app");
        std::fs::create_dir_all(&app).unwrap();
        let left = private_dir(&t.0, WORK_PREFIX).unwrap();
        std::fs::create_dir_all(left.join("old.app/Contents")).unwrap();
        // A folder that can't be written to, as an app could hold.
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(left.join("old.app/Contents"), std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        std::fs::create_dir(t.0.join("Other.app")).unwrap();
        let target = t.0.join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("keep"), "keep").unwrap();
        std::os::unix::fs::symlink(&target, t.0.join(format!("{WORK_PREFIX}link"))).unwrap();
        remove_leftovers(&app);
        let mut names: Vec<_> = std::fs::read_dir(&t.0).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, [format!("{WORK_PREFIX}link"), "Other.app".into(), "RSnip.app".into(), "target".into()], "a link with the name is left, and what it leads to");
        assert_eq!(read(&target.join("keep")), "keep");
    }

    #[test]
    fn installs_a_zip_over_the_app_after_checking_it() {
        let t = Temp::new("zip");
        let program = program(&t.0);
        let app = t.0.join("Applications/RSnip.app");
        bundle(&app, BUNDLE_ID, "0.10.0", &program);
        bundle(&t.0.join("release/RSnip.app"), BUNDLE_ID, "0.11.0", &program);
        let zipped = t.0.join("rsnip-v0.11.0-macos-arm64.zip");
        zip(&t.0.join("release/RSnip.app"), &zipped);
        let sha256 = sha256_of(&zipped);
        let attempt = |sha256: &str, version: &str| {
            let work = Work::new(&app).unwrap();
            let zip = work.save("RSnip.zip", &std::fs::read(&zipped).unwrap()).unwrap();
            install_zip(&app, &zip, sha256, version, &work)
        };
        let version = |app: &Path| plist_value(&app.join("Contents/Info.plist"), "CFBundleVersion").unwrap();

        assert_eq!(attempt(&"0".repeat(64), "0.11.0").unwrap_err(), "The download doesn't match the checksum GitHub gave for it: it was damaged or changed on the way. Try again");
        assert!(attempt("", "0.11.0").is_err(), "never without a checksum");
        assert!(attempt(&sha256, "0.12.0").unwrap_err().starts_with("The update is version 0.11.0, not 0.12.0"));
        assert_eq!(version(&app), "0.10.0", "untouched");

        attempt(&sha256, "0.11.0").unwrap();
        assert_eq!(version(&app), "0.11.0");
        check_signature(&app).unwrap();
        let left: Vec<_> = std::fs::read_dir(t.0.join("Applications")).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, ["RSnip.app"], "nothing left beside it");
    }

    /// The whole update, without the network: two apps made by installer/macos/build.sh from the
    /// debug program at two versions, the newer installed over the older through `install_zip`
    /// with the real zip and its SHA-256. Slow (it builds RSnip and two disk images):
    /// `cargo test --bin rsnip -- --ignored updates_a_built_app`.
    #[test]
    #[ignore]
    fn updates_a_built_app_from_its_release_zip() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let built = Command::new(env!("CARGO")).args(["build", "--locked", "--bin", "rsnip"]).current_dir(root).status().unwrap();
        assert!(built.success());
        let rsnip = root.join("target/debug/rsnip");
        let t = Temp::new("built");
        let build = |version: &str, out: &Path| {
            let made = Command::new(root.join("installer/macos/build.sh")).arg(&rsnip).arg(out).env("RSNIP_VERSION", version).env_remove("CODESIGN_IDENTITY").output().unwrap();
            assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        };
        let installed = t.0.join("Applications");
        build("v0.10.0", &installed);
        let release = t.0.join("release");
        build("v0.11.0-rc1", &release);
        for extra in ["rsnip-v0.10.0-macos-arm64.dmg", "rsnip-v0.10.0-macos-arm64.zip"] {
            std::fs::remove_file(installed.join(extra)).unwrap();
        }
        let app = installed.join("RSnip.app");
        let zipped = release.join("rsnip-v0.11.0-rc1-macos-arm64.zip");
        let sha256 = sha256_of(&zipped);
        assert_eq!(signing(&app), Ok(Signing::AdHoc));

        let work = Work::new(&app).unwrap();
        let zip = work.save("RSnip.zip", &std::fs::read(&zipped).unwrap()).unwrap();
        install_zip(&app, &zip, &sha256, "0.11.0-rc1", &work).unwrap();
        drop(work);

        let plist = app.join("Contents/Info.plist");
        assert_eq!(plist_value(&plist, "CFBundleVersion").as_deref(), Some("0.11.0-rc1"));
        assert_eq!(plist_value(&plist, "CFBundleShortVersionString").as_deref(), Some("0.11.0"));
        assert_eq!(std::fs::read(app.join("Contents/MacOS/rsnip")).unwrap(), std::fs::read(release.join("RSnip.app/Contents/MacOS/rsnip")).unwrap());
        check_signature(&app).unwrap();
        let left: Vec<_> = std::fs::read_dir(&installed).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, ["RSnip.app"], "nothing left beside it");
        // The new app runs, and knows it's an app it can update.
        let out = Command::new(app.join("Contents/MacOS/rsnip")).arg("--system-info").output().unwrap();
        let info = String::from_utf8_lossy(&out.stdout);
        println!("{info}");
        assert!(info.lines().any(|line| line.split_whitespace().eq(["Install", "RSnip.app"])), "{info}");
    }
}
