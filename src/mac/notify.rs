//! Notifications. For now AppleScript's `display notification`, which shows them as the app RSnip
//! was started from; P8 adds `UNUserNotificationCenter` for when it runs as RSnip.app.

/// Shows a notification titled `summary`, saying `body`; nothing if it can't be shown.
pub fn show(summary: &str, body: &str) {
    // AppleScript is given the words as arguments, so nothing in them is read as script.
    let script = ["on run argv", "display notification (item 2 of argv) with title (item 1 of argv)", "end run"];
    let mut osascript = std::process::Command::new("osascript");
    osascript.args(script.iter().flat_map(|line| ["-e", line])).args([summary, body]);
    let _ = osascript.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
}
