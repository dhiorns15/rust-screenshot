//! The background icon on macOS: RSnip's mark in the menu bar (see `mac::tray`), with the Linux
//! icon's menu (see `tray_linux`). Clicking it opens the capture panel under it, or stops a
//! recording; right-click or Control-click opens the menu.
//!
//! AppKit runs on the main thread, so `background::run` goes on on a thread of its own beside it
//! (see `beside_app`): this is that thread's handle on the icon, and the icon's menu sends its
//! commands to the loop on `tx`, but for pausing a recording, which it asks of the recording
//! itself (see `record_mac::Pausing`). The icon holds RSnip's keyboard shortcuts too (see
//! `mac::hotkeys`): they work while it's in the menu bar, and send their commands the same way.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use super::super::platform;
use super::super::screenshot::{self, Capture};
use super::record_mac::{Pausing, PAUSING};
use super::Command;
use crate::mac::hotkeys::{self, Hotkeys};
use crate::mac::tray::{self as menu_bar, Click, Entry};
use crate::shortcuts::{self, mac::Relay, Action};

/// What to say after why there's no icon: there's always a menu bar, but only for a program started
/// in the session someone's signed in to on the Mac.
pub(super) const HINT: &str = " Start it in a session signed in on the Mac itself.";

/// How long the menu bar has to take the icon in, or take it away.
const ANSWER: Duration = Duration::from_secs(5);

/// Runs `work` (`background::run`) on a thread of its own while the main thread runs AppKit for
/// the icon, returning once it's done; false, having done nothing, if it can't be done so (off the
/// main thread, or with no window server), for `work` to be done here, without an icon.
pub(super) fn beside_app(work: impl FnOnce() + Send + 'static) -> bool {
    menu_bar::beside_app(work)
}

/// Puts the icon in the menu bar (see `background::run`): its menu and RSnip's shortcuts send
/// commands on `tx`, and `shown` says it's there. There's always a menu bar to put it in while
/// there's a window server.
pub(super) fn spawn(tx: Sender<Command>, shown: Arc<AtomicBool>, scroll: bool) -> Result<Handle, String> {
    shown.store(false, Ordering::Relaxed);
    let (answer, answered) = channel();
    let menu_tx = tx.clone();
    menu_bar::on_main(move |mtm| {
        let _ = answer.send(menu_bar::show(mtm, Box::new(Icon { tx: menu_tx, scroll, pausing: &PAUSING })));
    })?;
    answered.recv_timeout(ANSWER).map_err(|_| "the menu bar didn't take it in".to_owned())??;
    shown.store(true, Ordering::Relaxed);
    let relay = Relay::new(platform::runtime_dir());
    let read = || shortcuts::mac::load(platform::settings_now());
    let hotkeys = hotkeys::start(read, screenshot::scrolls(), move |action, key| {
        // Settings is waiting for a new shortcut, and this is the one pressed for it.
        if !relay.hand_over(key, SystemTime::now()) {
            let _ = tx.send(command(action));
        }
    });
    Ok(Handle { hotkeys })
}

/// What a shortcut for `action` asks the loop for. Recording again stops it (see `background::run`).
fn command(action: Action) -> Command {
    let capture = |mode| Command::Capture(Capture { mode, delay: 0 });
    match action {
        Action::Region => capture(screenshot::Mode::Region),
        Action::Full => capture(screenshot::Mode::Full),
        Action::Last => capture(screenshot::Mode::Last),
        Action::Scroll => capture(screenshot::Mode::Scroll),
        Action::Text => capture(screenshot::Mode::Text),
        Action::Record => Command::RecordArea,
    }
}

/// The icon, while it's in the menu bar, and the shortcuts it holds.
pub(super) struct Handle {
    hotkeys: Hotkeys,
}

impl Handle {
    /// Nothing takes the icon out of the menu bar but RSnip, so it's never closed for it.
    pub(super) fn is_closed(&self) -> bool {
        false
    }

    /// Shows whether RSnip is recording.
    pub(super) fn set_recording(&self, recording: bool) {
        let _ = menu_bar::on_main(move |mtm| menu_bar::set_recording(mtm, recording));
    }

    /// Takes the icon and its shortcuts away, waiting until they're gone (or the menu bar doesn't
    /// answer).
    pub(super) fn shutdown(self) {
        self.hotkeys.stop();
        let (done, gone) = channel();
        if menu_bar::on_main(move |mtm| {
            menu_bar::remove(mtm);
            let _ = done.send(());
        })
        .is_ok()
        {
            let _ = gone.recv_timeout(ANSWER);
        }
    }
}

/// What the icon does.
struct Icon {
    tx: Sender<Command>,
    /// Scrolling captures can be taken.
    scroll: bool,
    /// The recording under way, to pause.
    pausing: &'static Pausing,
}

/// What clicking the icon does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Does {
    Menu,
    /// The capture panel, under the icon.
    Panel,
    Send(Command),
}

/// What clicking the icon `how` does: the menu for a right- or Control-click; else stopping the
/// recording, if there is one, or the capture panel, as on Linux.
fn does(how: Click, recording: bool) -> Does {
    match (how, recording) {
        (Click::Secondary, _) => Does::Menu,
        (Click::Plain, true) => Does::Send(Command::StopRecording),
        (Click::Plain, false) => Does::Panel,
    }
}

/// A scrolling capture, from the menu.
const SCROLL: Command = Command::Capture(Capture { mode: screenshot::Mode::Scroll, delay: 0 });

/// What choosing an item of the menu does: sends the loop a command, or pauses the recording or
/// carries on with it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    Send(Command),
    Pause,
    Resume,
}

/// Everything the menu's items can do, each item's by where it is here: the same whether RSnip is
/// recording or not, or paused, so an item chosen as that changes still does what it said.
const ACTS: [Act; 11] = [
    Act::Pause,
    Act::Resume,
    Act::Send(Command::StopRecording),
    Act::Send(Command::RecordScreen),
    Act::Send(Command::RecordArea),
    Act::Send(SCROLL),
    Act::Send(Command::OpenLibrary),
    Act::Send(Command::OpenFolder),
    Act::Send(Command::CapturePanel),
    Act::Send(Command::Settings),
    Act::Send(Command::Quit),
];

/// The menu's items (`None` for a line between them), as Linux's (see `tray_linux::menu`): what to
/// record, or pausing (as on Windows; `paused` says whether it is, and is `None` for a recording
/// that can't be) and stopping; then the library, folder, capture panel and Settings, then Quit.
fn entries(recording: bool, paused: Option<bool>, scroll: bool) -> Vec<Option<(&'static str, Act)>> {
    let send = |label, command| Some((label, Act::Send(command)));
    let mut items = if recording {
        let pause = match paused {
            Some(false) => Some(("Pause recording", Act::Pause)),
            Some(true) => Some(("Resume recording", Act::Resume)),
            None => None,
        };
        pause.into_iter().map(Some).chain([send("Stop recording", Command::StopRecording)]).collect()
    } else {
        let mut items = vec![send("Record screen or window…", Command::RecordScreen), send("Record an area…", Command::RecordArea)];
        if scroll {
            items.push(send("Scrolling capture…", SCROLL));
        }
        items
    };
    items.extend([
        None,
        send("Open library", Command::OpenLibrary),
        send("Open screenshots folder", Command::OpenFolder),
        send("Capture panel…", Command::CapturePanel),
        send("Settings", Command::Settings),
        None,
        send("Quit RSnip", Command::Quit),
    ]);
    items
}

impl menu_bar::Behaviour for Icon {
    fn clicked(&self, how: Click, recording: bool, under: (i32, i32)) -> bool {
        match does(how, recording) {
            Does::Menu => return true,
            // Here rather than through the loop, which opens it without knowing where the icon is.
            Does::Panel => platform::spawn_self(&["--capture-panel", "--at", &format!("{},{}", under.0, under.1)]),
            Does::Send(command) => {
                let _ = self.tx.send(command);
            }
        }
        false
    }

    fn menu(&self, recording: bool) -> Vec<Entry> {
        let which = |act| ACTS.iter().position(|&a| a == act).expect("everything the menu does is in ACTS");
        entries(recording, self.pausing.paused(), self.scroll).into_iter().map(|entry| entry.map_or(Entry::Separator, |(label, act)| Entry::Item(label, which(act)))).collect()
    }

    fn chose(&self, which: usize) {
        match ACTS.get(which) {
            Some(&Act::Send(command)) => {
                let _ = self.tx.send(command);
            }
            Some(Act::Pause) => self.pausing.set_paused(true),
            Some(Act::Resume) => self.pausing.set_paused(false),
            None => {}
        }
    }

    fn tool_tip(&self, recording: bool) -> &'static str {
        match (recording, self.pausing.paused()) {
            (true, Some(true)) => "RSnip: recording (paused). Click to stop",
            (true, _) => "RSnip: recording. Click to stop",
            (false, _) => "RSnip: click to take a screenshot or record",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gallery::recorder::PauseSwitch;
    use crate::mac::tray::Behaviour;
    use std::sync::mpsc::Receiver;

    /// An icon, what its menu sends, and where it finds the recording to pause (its own, so tests
    /// don't share it).
    fn icon(scroll: bool) -> (Icon, Receiver<Command>, &'static Pausing) {
        let (tx, rx) = channel();
        let pausing = Box::leak(Box::new(Pausing::new()));
        (Icon { tx, scroll, pausing }, rx, pausing)
    }

    /// The menu's labels (`-` for a line), and what choosing each sends, with no recording to pause.
    fn menu(recording: bool, scroll: bool) -> Vec<(&'static str, Option<Command>)> {
        let (icon, rx, _) = icon(scroll);
        icon.menu(recording)
            .into_iter()
            .map(|entry| match entry {
                Entry::Separator => ("-", None),
                Entry::Item(label, which) => {
                    icon.chose(which);
                    (label, rx.try_recv().ok())
                }
            })
            .collect()
    }

    #[test]
    fn the_menu_is_linuxs() {
        // As `tray_linux::Icon::menu` has it.
        let rest = [
            ("-", None),
            ("Open library", Some(Command::OpenLibrary)),
            ("Open screenshots folder", Some(Command::OpenFolder)),
            ("Capture panel…", Some(Command::CapturePanel)),
            ("Settings", Some(Command::Settings)),
            ("-", None),
            ("Quit RSnip", Some(Command::Quit)),
        ];
        let record = [("Record screen or window…", Some(Command::RecordScreen)), ("Record an area…", Some(Command::RecordArea))];
        assert_eq!(menu(false, false), [&record[..], &rest].concat());
        assert_eq!(menu(false, true), [&record[..], &[("Scrolling capture…", Some(SCROLL))], &rest].concat(), "with scrolling captures");
        let stop = [("Stop recording", Some(Command::StopRecording))];
        assert_eq!(menu(true, false), [&stop[..], &rest].concat(), "only stopping, while recording what can't be paused (a GIF)");
        assert_eq!(menu(true, true), [&stop[..], &rest].concat(), "and no scrolling capture");
    }

    /// The labels of `icon`'s menu, up to the first line.
    fn first_labels(icon: &Icon, recording: bool) -> Vec<&'static str> {
        icon.menu(recording).into_iter().map_while(|entry| if let Entry::Item(label, _) = entry { Some(label) } else { None }).collect()
    }

    /// Where `label` is in `icon`'s menu, to choose it.
    fn item(icon: &Icon, recording: bool, label: &str) -> usize {
        let menu = icon.menu(recording);
        let which = menu.iter().find_map(|entry| match *entry {
            Entry::Item(l, which) if l == label => Some(which),
            _ => None,
        });
        which.unwrap_or_else(|| panic!("no {label} in {menu:?}"))
    }

    #[test]
    fn while_recording_the_menu_pauses_and_resumes_it() {
        let (icon, rx, pausing) = icon(true);
        let switch = Arc::new(PauseSwitch::default());
        pausing.hold(Some(Arc::downgrade(&switch)));
        assert_eq!(first_labels(&icon, true), ["Pause recording", "Stop recording"], "as on Windows");
        assert_eq!(first_labels(&icon, false), ["Record screen or window…", "Record an area…", "Scrolling capture…"], "nothing to pause when it isn't recording");
        icon.chose(item(&icon, true, "Pause recording"));
        assert!(switch.paused());
        assert_eq!(first_labels(&icon, true), ["Resume recording", "Stop recording"]);
        icon.chose(item(&icon, true, "Resume recording"));
        assert!(!switch.paused());
        assert_eq!(first_labels(&icon, true), ["Pause recording", "Stop recording"]);
        assert!(rx.try_recv().is_err(), "the loop isn't told");
        // Stopping works the same, paused or not.
        switch.set_paused(true);
        icon.chose(item(&icon, true, "Stop recording"));
        assert_eq!(rx.try_recv(), Ok(Command::StopRecording));
        assert!(!icon.clicked(Click::Plain, true, (100, 24)), "clicking the icon stops it too");
        assert_eq!(rx.try_recv(), Ok(Command::StopRecording));
        // Gone with the recording.
        drop(switch);
        assert_eq!(first_labels(&icon, true), ["Stop recording"]);
    }

    #[test]
    fn an_item_does_what_it_said_after_recording_starts() {
        let (icon, rx, pausing) = icon(true);
        let Entry::Item("Record an area…", which) = icon.menu(false)[1] else { panic!("{:?}", icon.menu(false)) };
        // Opened before recording started, chosen after.
        let switch = Arc::new(PauseSwitch::default());
        pausing.hold(Some(Arc::downgrade(&switch)));
        let _ = icon.menu(true);
        icon.chose(which);
        assert_eq!(rx.try_recv(), Ok(Command::RecordArea));
        assert!(!switch.paused());
        icon.chose(ACTS.len());
        assert!(rx.try_recv().is_err(), "nothing for an item there isn't");
    }

    #[test]
    fn pause_and_resume_do_what_they_said_after_it_changed() {
        let (icon, rx, pausing) = icon(false);
        let switch = Arc::new(PauseSwitch::default());
        pausing.hold(Some(Arc::downgrade(&switch)));
        // Opened while it wasn't paused, chosen once it was: it stays paused.
        let pause = item(&icon, true, "Pause recording");
        switch.set_paused(true);
        icon.chose(pause);
        assert!(switch.paused());
        // Opened while it was paused, chosen once it wasn't: it carries on.
        let resume = item(&icon, true, "Resume recording");
        switch.set_paused(false);
        icon.chose(resume);
        assert!(!switch.paused());
        // Chosen once the recording has gone: nothing to do, and nothing sent.
        drop(switch);
        icon.chose(pause);
        icon.chose(resume);
        assert!(rx.try_recv().is_err());
        assert_eq!(pausing.paused(), None);
    }

    #[test]
    fn the_tip_says_whether_it_is_paused() {
        let (icon, _rx, pausing) = icon(false);
        assert_eq!(icon.tool_tip(false), "RSnip: click to take a screenshot or record");
        assert_eq!(icon.tool_tip(true), "RSnip: recording. Click to stop", "a recording that can't be paused");
        let switch = Arc::new(PauseSwitch::default());
        pausing.hold(Some(Arc::downgrade(&switch)));
        assert_eq!(icon.tool_tip(true), "RSnip: recording. Click to stop");
        icon.chose(item(&icon, true, "Pause recording"));
        assert_eq!(icon.tool_tip(true), "RSnip: recording (paused). Click to stop", "as Windows' says");
        assert_eq!(icon.tool_tip(false), "RSnip: click to take a screenshot or record", "once the icon no longer shows it recording");
    }

    #[test]
    fn a_click_opens_the_panel_or_stops_and_a_right_click_the_menu() {
        assert_eq!(does(Click::Plain, false), Does::Panel);
        assert_eq!(does(Click::Plain, true), Does::Send(Command::StopRecording), "as on Linux");
        assert_eq!(does(Click::Secondary, false), Does::Menu);
        assert_eq!(does(Click::Secondary, true), Does::Menu, "with Stop recording in it");
        let (icon, rx, _) = icon(false);
        assert!(icon.clicked(Click::Secondary, false, (100, 24)), "the menu opens");
        assert!(rx.try_recv().is_err(), "and nothing's sent");
        assert!(!icon.clicked(Click::Plain, true, (100, 24)));
        assert_eq!(rx.try_recv(), Ok(Command::StopRecording));
    }

    #[test]
    fn shortcuts_ask_for_their_capture_or_a_recording() {
        let capture = |mode| Command::Capture(Capture { mode, delay: 0 });
        assert_eq!(command(Action::Region), capture(screenshot::Mode::Region));
        assert_eq!(command(Action::Full), capture(screenshot::Mode::Full));
        assert_eq!(command(Action::Last), capture(screenshot::Mode::Last));
        assert_eq!(command(Action::Scroll), SCROLL);
        assert_eq!(command(Action::Text), capture(screenshot::Mode::Text));
        assert_eq!(command(Action::Record), Command::RecordArea, "an area, as on Windows; or stopping, while recording");
    }

    #[test]
    fn says_why_there_is_no_icon_without_appkit() {
        // Tests run off the main thread, where AppKit isn't started.
        let shown = Arc::new(AtomicBool::new(true));
        let e = spawn(channel().0, shown.clone(), false).err().expect("no icon");
        assert!(e.contains("AppKit"), "{e}");
        assert!(!shown.load(Ordering::Relaxed));
    }
}
