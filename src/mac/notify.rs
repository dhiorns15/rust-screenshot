//! Notifications. Run as RSnip.app, they come from RSnip, with its icon, through
//! `UNUserNotificationCenter`, once the user has allowed them (macOS asks the first time). Run as a
//! bare program (`cargo run`), which the notification centre can't take them from, or with them
//! refused, they're shown through AppleScript's `display notification`, as from Script Editor.
//! Without a sound, as on Windows.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::Once;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread};
use objc2_foundation::{NSBundle, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification, UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationSettings, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};

/// RSnip.app's bundle id (see installer/macos).
const BUNDLE_ID: &str = "io.github.dhiorns15.RSnip";

/// How long the notification centre has to answer.
const ANSWER: Duration = Duration::from_secs(5);
/// How long the user has to answer whether RSnip may notify, the first time.
const ASKING: Duration = Duration::from_secs(60);

/// Shows a notification titled `summary`, saying `body`; nothing if it can't be shown.
pub fn show(summary: &str, body: &str) {
    if way(bundle_id().as_deref()) == Way::Centre {
        match post(summary, body) {
            Ok(()) => return,
            Err(e) => eprintln!("RSnip's notification is shown through AppleScript instead: {e}."),
        }
    }
    display_notification(summary, body);
}

/// How a notification is shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Way {
    /// From RSnip, through the notification centre.
    Centre,
    /// Through AppleScript, as from Script Editor.
    AppleScript,
}

/// How notifications are shown by a program with the bundle id `bundle_id`: only RSnip.app can
/// use the notification centre (it raises an Objective-C exception for a program without a bundle).
fn way(bundle_id: Option<&str>) -> Way {
    if bundle_id == Some(BUNDLE_ID) { Way::Centre } else { Way::AppleScript }
}

/// This program's bundle id: RSnip.app's, or none for a bare program.
fn bundle_id() -> Option<String> {
    NSBundle::mainBundle().bundleIdentifier().map(|id| id.to_string())
}

/// Posts a notification through the notification centre, asking the user first if they haven't
/// said whether RSnip may; Err if it can't, saying why.
fn post(summary: &str, body: &str) -> Result<(), String> {
    let centre = UNUserNotificationCenter::currentNotificationCenter();
    keep_showing_when_in_front(&centre);
    allowed(&centre)?;
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(summary));
    content.setBody(&NSString::from_str(body));
    let id = format!("rsnip-{}-{:?}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default());
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(&id), &content, None);
    let (tx, rx) = channel();
    let done = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: the error, if there is one, is the notification centre's, alive for the call.
        let _ = tx.send(unsafe { error.as_ref() }.map_or(Ok(()), |e| Err(e.localizedDescription().to_string())));
    });
    centre.addNotificationRequest_withCompletionHandler(&request, Some(&done));
    rx.recv_timeout(ANSWER).map_err(|_| "the notification centre didn't answer".to_owned())?
}

/// Whether RSnip may notify; Err saying why not. The first time, macOS asks the user, which is
/// waited for once a process: asked again while that's still open, it isn't (AppleScript shows that
/// one).
fn allowed(centre: &UNUserNotificationCenter) -> Result<(), String> {
    static ASKED: AtomicBool = AtomicBool::new(false);
    let (tx, rx) = channel();
    let answer = RcBlock::new(move |settings: std::ptr::NonNull<UNNotificationSettings>| {
        // SAFETY: the settings are the notification centre's, alive for the call.
        let _ = tx.send(unsafe { settings.as_ref() }.authorizationStatus());
    });
    centre.getNotificationSettingsWithCompletionHandler(&answer);
    let status = rx.recv_timeout(ANSWER).map_err(|_| "the notification centre didn't say whether RSnip may notify".to_owned())?;
    match status {
        UNAuthorizationStatus::Authorized | UNAuthorizationStatus::Provisional | UNAuthorizationStatus::Ephemeral => Ok(()),
        UNAuthorizationStatus::NotDetermined if !ASKED.swap(true, Ordering::Relaxed) => {
            let (tx, rx) = channel();
            let answer = RcBlock::new(move |granted: Bool, _error: *mut NSError| {
                let _ = tx.send(granted.as_bool());
            });
            centre.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert, &answer);
            match rx.recv_timeout(ASKING) {
                Ok(true) => Ok(()),
                Ok(false) => Err("they weren't allowed when macOS asked".into()),
                Err(_) => Err("macOS is still asking whether to allow them".into()),
            }
        }
        UNAuthorizationStatus::NotDetermined => Err("macOS is still asking whether to allow them".into()),
        UNAuthorizationStatus::Denied => Err("they're turned off for RSnip in System Settings, Notifications".into()),
        other => Err(format!("the notification centre says {other:?}")),
    }
}

define_class!(
    // SAFETY: NSObject has nothing a subclass must do, and `ShowInFront` doesn't implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "RSnipNotificationDelegate"]
    /// Has notifications shown while RSnip is the app in front, as they are while it isn't.
    struct ShowInFront;

    unsafe impl NSObjectProtocol for ShowInFront {}

    unsafe impl UNUserNotificationCenterDelegate for ShowInFront {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(&self, _centre: &UNUserNotificationCenter, _notification: &UNNotification, show: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>) {
            show.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,));
        }
    }
);

/// macOS doesn't show a notification from the app in front (the library, say) unless its delegate
/// asks: this one does, for as long as the process lasts.
fn keep_showing_when_in_front(centre: &UNUserNotificationCenter) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: NSObject's `init`, on the object just made.
        let delegate: Retained<ShowInFront> = unsafe { msg_send![ShowInFront::alloc(), init] };
        centre.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // The centre only keeps a weak reference to it.
        std::mem::forget(delegate);
    });
}

/// Shows the notification through AppleScript, which any program may; nothing if it can't.
fn display_notification(summary: &str, body: &str) {
    // AppleScript is given the words as arguments, so nothing in them is read as script.
    let script = ["on run argv", "display notification (item 2 of argv) with title (item 1 of argv)", "end run"];
    let mut osascript = std::process::Command::new("osascript");
    osascript.args(script.iter().flat_map(|line| ["-e", line])).args([summary, body]);
    let _ = osascript.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_rsnip_app_uses_the_notification_centre() {
        assert_eq!(way(Some("io.github.dhiorns15.RSnip")), Way::Centre);
        assert_eq!(way(None), Way::AppleScript, "a bare program, as `cargo run` makes");
        assert_eq!(way(Some("com.apple.Terminal")), Way::AppleScript, "another app's bundle");
        // The tests are a bare program: the notification centre would raise an exception here.
        assert_eq!(way(bundle_id().as_deref()), Way::AppleScript);
    }
}
