//! macOS's own picker of what to record (`SCContentSharingPicker`, from the menu bar's screen
//! sharing), for `rsnip --record-screen` and the icon's "Record screen or window…": one display or
//! one window. It's shown on the main thread, where AppKit runs (see `tray::on_main`), and an
//! observer sends what was picked, or that it was cancelled or couldn't open, back on a channel to
//! the background thread, which waits for it as Linux's waits for the desktop's dialog.

use std::cell::RefCell;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass, Message};
use objc2_foundation::NSError;
use objc2_screen_capture_kit::{SCContentFilter, SCContentSharingPicker, SCContentSharingPickerConfiguration, SCContentSharingPickerMode, SCContentSharingPickerObserver, SCStream};

/// How long a person has to pick something before RSnip stops waiting, and puts the picker away.
pub const WAIT: Duration = Duration::from_secs(5 * 60);

/// What the picker said.
enum Answer<T> {
    Picked(T),
    Cancelled,
    /// It couldn't open, and macOS's reason.
    Failed(String),
}

/// A filter handed from the picker's callback to the thread waiting for it.
struct Handed(Retained<SCContentFilter>);

// SAFETY: a content filter isn't changed once the picker has made it, and only the thread that
// waits for it uses it after it's handed over.
unsafe impl Send for Handed {}

/// Shows macOS's picker and waits up to `wait` for a display or a window to be picked: its filter,
/// for the recorder (see `recorder::Source::picked`), or `None` if it was cancelled. It fails if
/// AppKit isn't running on the main thread to show it, if the picker couldn't open, or if nothing
/// was picked in time. Afterwards the picker is put away either way.
pub fn pick(wait: Duration) -> Result<Option<Retained<SCContentFilter>>, String> {
    pick_on(|work| super::tray::on_main(move |_| work()), wait)
}

/// `pick`, running what has to be done on AppKit's thread through `run` (the tests run it on their
/// own).
fn pick_on(run: impl Fn(Box<dyn FnOnce() + Send>) -> Result<(), String>, wait: Duration) -> Result<Option<Retained<SCContentFilter>>, String> {
    let (tx, rx) = channel();
    run(Box::new(move || present(tx))).map_err(|why| not_shown(&why))?;
    let answer = match rx.recv_timeout(wait) {
        Ok(answer) => answer,
        Err(RecvTimeoutError::Timeout) => Answer::Failed(format!("nothing was picked in {} minutes", wait.as_secs() / 60)),
        Err(RecvTimeoutError::Disconnected) => Answer::Failed("it closed without saying what was picked".into()),
    };
    let _ = run(Box::new(put_away));
    understood(answer).map(|picked| picked.map(|Handed(filter)| filter))
}

/// `pick`, shown from this thread, for the tests run by hand (they have no AppKit on the main
/// thread; the picker is macOS's own window, in another process, all the same).
#[cfg(test)]
pub fn pick_here(wait: Duration) -> Result<Option<Retained<SCContentFilter>>, String> {
    pick_on(
        |work| {
            work();
            Ok(())
        },
        wait,
    )
}

/// What the background icon is told when the picker can't be shown at all.
fn not_shown(why: &str) -> String {
    format!("macOS's picker of what to record couldn't be shown: {why}.")
}

/// What an answer from the picker comes to: what was picked, `None` if it was cancelled, or why
/// nothing could be.
fn understood<T>(answer: Answer<T>) -> Result<Option<T>, String> {
    match answer {
        Answer::Picked(picked) => Ok(Some(picked)),
        Answer::Cancelled => Ok(None),
        Answer::Failed(why) => Err(format!("macOS's picker of what to record didn't work ({why}), so nothing was recorded.")),
    }
}

thread_local! {
    /// The observer of the picker while it's out (on the thread that showed it): the picker only
    /// holds on to it weakly.
    static WATCHING: RefCell<Option<Retained<Observer>>> = const { RefCell::new(None) };
}

/// Shows the picker, for one display or one window, with an observer that sends what comes of it
/// on `tx`. A picker that throws instead of opening says so on `tx` too.
fn present(tx: Sender<Answer<Handed>>) {
    put_away();
    let observer = Observer::new(tx.clone());
    let shown = objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
        // SAFETY: the shared picker and a configuration of its own, set up as ScreenCaptureKit
        // documents (macOS 14), with an observer that stays (in `WATCHING`) until it's put away.
        unsafe {
            let picker = SCContentSharingPicker::sharedPicker();
            let config = SCContentSharingPickerConfiguration::new();
            config.setAllowedPickerModes(SCContentSharingPickerMode::SingleDisplay | SCContentSharingPickerMode::SingleWindow);
            config.setAllowsChangingSelectedContent(false);
            picker.setDefaultConfiguration(&config);
            picker.addObserver(ProtocolObject::from_ref(&*observer));
            picker.setActive(true);
            picker.present();
        }
    }));
    WATCHING.with(|watching| *watching.borrow_mut() = Some(observer));
    if let Err(thrown) = shown {
        let _ = tx.send(Answer::Failed(thrown.map_or("macOS didn't say why".into(), |e| e.to_string())));
    }
}

/// Takes the observer off the picker and makes it inactive, so it isn't offered in the menu bar
/// once RSnip has what it wanted.
fn put_away() {
    let Some(observer) = WATCHING.with(|watching| watching.borrow_mut().take()) else { return };
    let _ = objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
        // SAFETY: the shared picker, and the observer that was added to it.
        unsafe {
            let picker = SCContentSharingPicker::sharedPicker();
            picker.removeObserver(ProtocolObject::from_ref(&*observer));
            picker.setActive(false);
        }
    }));
    // No more answers are sent from it.
    observer.ivars().lock().unwrap().take();
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this has no Drop.
    #[unsafe(super(NSObject))]
    #[name = "RSnipSharePickerObserver"]
    #[ivars = Mutex<Option<Sender<Answer<Handed>>>>]
    struct Observer;

    unsafe impl NSObjectProtocol for Observer {}

    unsafe impl SCContentSharingPickerObserver for Observer {
        #[unsafe(method(contentSharingPicker:didCancelForStream:))]
        fn cancelled(&self, _picker: &SCContentSharingPicker, _stream: Option<&SCStream>) {
            self.answer(Answer::Cancelled);
        }

        #[unsafe(method(contentSharingPicker:didUpdateWithFilter:forStream:))]
        fn picked(&self, _picker: &SCContentSharingPicker, filter: &SCContentFilter, _stream: Option<&SCStream>) {
            self.answer(Answer::Picked(Handed(filter.retain())));
        }

        #[unsafe(method(contentSharingPickerStartDidFailWithError:))]
        fn failed(&self, error: &NSError) {
            self.answer(Answer::Failed(error.localizedDescription().to_string()));
        }
    }
);

impl Observer {
    fn new(tx: Sender<Answer<Handed>>) -> Retained<Observer> {
        // SAFETY: NSObject's init, on an object with its ivars set.
        unsafe { msg_send![super(Observer::alloc().set_ivars(Mutex::new(Some(tx)))), init] }
    }

    /// Sends the first answer only: the picker is put away after it.
    fn answer(&self, answer: Answer<Handed>) {
        if let Some(tx) = self.ivars().lock().unwrap().take() {
            let _ = tx.send(answer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_pickers_answers_come_to() {
        assert_eq!(understood(Answer::Picked(7)), Ok(Some(7)));
        assert_eq!(understood::<u8>(Answer::Cancelled), Ok(None), "cancelled: nothing to record, and nothing to say");
        assert_eq!(
            understood::<u8>(Answer::Failed("The user declined TCCs for application, window, display capture".into())),
            Err("macOS's picker of what to record didn't work (The user declined TCCs for application, window, display capture), so nothing was recorded.".into())
        );
    }

    #[test]
    fn says_so_when_appkit_isnt_there_to_show_it() {
        let refused = pick_on(|_| Err("AppKit isn't running on the main thread for it".into()), Duration::from_secs(1));
        assert_eq!(refused.err().unwrap(), "macOS's picker of what to record couldn't be shown: AppKit isn't running on the main thread for it.");
        // Nothing else was asked of it, so it's left as it was.
        assert!(WATCHING.with(|w| w.borrow().is_none()));
    }

    /// Shows the picker for a person to pick a display or a window, or cancel: run by hand.
    #[test]
    #[ignore = "shows macOS's picker, for a person"]
    fn shows_the_picker() {
        match pick_here(Duration::from_secs(120)) {
            Ok(Some(filter)) => {
                // SAFETY: getters macOS 14 has, on a filter the picker made.
                let (rect, style) = unsafe { (filter.contentRect(), filter.style()) };
                eprintln!("picked {style:?} at {rect:?}");
            }
            other => eprintln!("{:?}", other.map(|f| f.is_some())),
        }
        assert!(WATCHING.with(|w| w.borrow().is_none()), "put away");
    }
}
