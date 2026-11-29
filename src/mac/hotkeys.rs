//! Global keyboard shortcuts through the `global-hotkey` crate, which registers them with macOS's
//! own hot keys (no Accessibility permission). The background icon holds them while it's in the
//! menu bar (see `gallery::background::tray_mac`); they're kept in RSnip's settings (see
//! `shortcuts::mac`), and a change there is picked up within a second, without a restart. Those
//! macOS refuses (another app has the key) are left out, and Settings → Shortcuts is told which
//! (see `shortcuts::mac::Relay`).
//!
//! macOS's hot keys are registered on the main thread and their presses come in as AppKit runs
//! there (see `tray::beside_app`), so they're registered through `tray::on_main`, while a thread of
//! their own watches the settings and passes presses on.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::mpsc::{channel, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use objc2::MainThreadMarker;

use super::tray;
use crate::shortcuts::mac::{self as keys, Relay, COMMAND, CONTROL, OPTION, SHIFT};
use crate::shortcuts::{Action, Table};

/// How often the settings are read again.
const CHECK: Duration = Duration::from_millis(500);

/// The shortcuts, while they're held.
pub struct Hotkeys {
    stop: Sender<()>,
    thread: JoinHandle<()>,
}

/// Holds the shortcuts `read` gives, reading them again twice a second and holding the new ones
/// when they change, and calls `pressed` with the action and key when one is pressed. Scrolling
/// capture's is held only if `scroll`.
pub fn start(read: impl Fn() -> Table + Send + 'static, scroll: bool, pressed: impl Fn(Action, u32) + Send + 'static) -> Hotkeys {
    let (stop, stopped) = channel();
    let thread = std::thread::Builder::new()
        .name("shortcuts".into())
        .spawn(move || {
            let events = GlobalHotKeyEvent::receiver();
            // Left from before, if the icon was taken away and came back.
            while events.try_recv().is_ok() {}
            let mut held: Option<Vec<(Action, u32)>> = None;
            let mut by_id = BTreeMap::new();
            let mut checked: Option<Instant> = None;
            loop {
                if checked.is_none_or(|at| at.elapsed() >= CHECK) {
                    checked = Some(Instant::now());
                    let wanted = wanted(&read(), scroll);
                    if held.as_ref() != Some(&wanted) {
                        // A key set twice (by hand) is the first action's, as macOS refuses it the second time.
                        by_id = wanted.iter().rev().filter_map(|&(action, key)| Some((hotkey(key)?.id(), (action, key)))).collect();
                        let to_hold = wanted.clone();
                        if tray::on_main(move |mtm| relay().set_refused(&hold(mtm, &to_hold))).is_err() {
                            return;
                        }
                        held = Some(wanted);
                    }
                }
                match stopped.try_recv() {
                    Err(TryRecvError::Empty) => {}
                    _ => return,
                }
                let wait = CHECK.saturating_sub(checked.map_or(CHECK, |at| at.elapsed()));
                match events.recv_timeout(wait) {
                    Ok(event) if event.state == HotKeyState::Pressed => {
                        if let Some(&(action, key)) = by_id.get(&event.id) {
                            pressed(action, key);
                        }
                    }
                    _ => {}
                }
            }
        })
        .expect("a thread for the shortcuts");
    Hotkeys { stop, thread }
}

impl Hotkeys {
    /// Lets the shortcuts go, waiting until they have (or AppKit has stopped).
    pub fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.thread.join();
        let (done, gone) = channel();
        if tray::on_main(move |mtm| {
            // None is held now, so none is refused: Settings mustn't warn of an icon that's gone.
            relay().set_refused(&hold(mtm, &[]));
            let _ = done.send(());
        })
        .is_ok()
        {
            let _ = gone.recv_timeout(Duration::from_secs(5));
        }
    }
}

/// Where the icon tells Settings → Shortcuts which keys macOS refused it (see `Relay`): the
/// runtime folder, as for the keys it hands over (see `background::tray_mac`).
fn relay() -> Relay {
    Relay::new(crate::gallery::runtime_dir())
}

/// The shortcuts to hold: those set, but scrolling capture's only if it can be taken.
fn wanted(table: &Table, scroll: bool) -> Vec<(Action, u32)> {
    Action::ALL.into_iter().filter(|&a| scroll || a != Action::Scroll).map(|a| (a, table[a.index()])).filter(|&(_, key)| key != 0).collect()
}

thread_local! {
    /// What registers the shortcuts, and those it has, on the main thread.
    static HELD: RefCell<Option<(GlobalHotKeyManager, Vec<HotKey>)>> = const { RefCell::new(None) };
}

/// Holds just `wanted`, letting go of the rest, and returns the keys macOS refused, which doesn't
/// keep the others from being held (each said on stderr too). With none wanted, lets go of the lot.
fn hold(_mtm: MainThreadMarker, wanted: &[(Action, u32)]) -> Vec<u32> {
    HELD.with(|held| {
        let mut held = held.borrow_mut();
        if let Some((manager, keys)) = held.as_mut() {
            for hotkey in keys.drain(..) {
                let _ = manager.unregister(hotkey);
            }
        }
        if wanted.is_empty() {
            // Dropping it takes its handler out of AppKit's events.
            *held = None;
            return Vec::new();
        }
        if held.is_none() {
            match GlobalHotKeyManager::new() {
                Ok(manager) => *held = Some((manager, Vec::new())),
                Err(e) => {
                    eprintln!("RSnip can't have keyboard shortcuts: {e}");
                    // None of them works.
                    return wanted.iter().map(|&(_, key)| key).collect();
                }
            }
        }
        let Some((manager, keys)) = held.as_mut() else { return Vec::new() };
        let mut refused = Vec::new();
        for &(action, key) in wanted {
            let refusal = match hotkey(key) {
                // Set twice by hand: it's held for the first action already (and Settings says so).
                Some(hotkey) if keys.contains(&hotkey) => None,
                Some(hotkey) => manager.register(hotkey).map(|()| keys.push(hotkey)).err().map(|e| e.to_string()),
                None => Some("it isn't a key macOS has".to_owned()),
            };
            if let Some(e) = refusal {
                eprintln!("RSnip couldn't use {} for {}: {e}", keys::words(key), action.label().to_lowercase());
                refused.push(key);
            }
        }
        refused
    })
}

/// A stored shortcut as `global-hotkey` has it.
fn hotkey(key: u32) -> Option<HotKey> {
    let held = [(CONTROL, Modifiers::CONTROL), (OPTION, Modifiers::ALT), (SHIFT, Modifiers::SHIFT), (COMMAND, Modifiers::META)];
    let modifiers = held.into_iter().filter(|h| key & h.0 != 0).fold(Modifiers::empty(), |all, h| all | h.1);
    Some(HotKey::new(Some(modifiers), code(key & 0xFFFF)?))
}

/// The key at the place on the keyboard Windows' key code `code` is for (as
/// `shortcuts::mac::KEYS`).
fn code(code: u32) -> Option<Code> {
    use Code::*;
    const LETTERS: [Code; 26] = [KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ];
    const DIGITS: [Code; 10] = [Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9];
    const FUNCTION: [Code; 20] = [F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20];
    Some(match code {
        0x41..=0x5A => LETTERS[(code - 0x41) as usize],
        0x30..=0x39 => DIGITS[(code - 0x30) as usize],
        0x70..=0x83 => FUNCTION[(code - 0x70) as usize],
        0x20 => Space,
        0x0D => Enter,
        0x09 => Tab,
        0x08 => Backspace,
        0x2E => Delete,
        0x24 => Home,
        0x23 => End,
        0x21 => PageUp,
        0x22 => PageDown,
        0x25 => ArrowLeft,
        0x26 => ArrowUp,
        0x27 => ArrowRight,
        0x28 => ArrowDown,
        0xBD => Minus,
        0xBB => Equal,
        0xDB => BracketLeft,
        0xDD => BracketRight,
        0xDC => Backslash,
        0xBA => Semicolon,
        0xDE => Quote,
        0xBC => Comma,
        0xBE => Period,
        0xBF => Slash,
        0xC0 => Backquote,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_settings_can_record_can_be_held() {
        // Every code here is one `global-hotkey` gives macOS a key for (its `key_to_scancode`).
        let mut seen = Vec::new();
        for (vk, key, name) in keys::KEYS {
            let code = code(vk).unwrap_or_else(|| panic!("{name} ({key:?})"));
            assert!(!seen.contains(&code), "{name}: one place, one key");
            seen.push(code);
            // The same place as egui's key: `Num2` is `Digit2`, `A` is `KeyA`, and so on.
            let place = match format!("{key:?}") {
                letter if letter.len() == 1 => format!("Key{letter}"),
                digit if digit.starts_with("Num") => digit.replace("Num", "Digit"),
                other => match other.as_str() {
                    "Equals" => "Equal".into(),
                    "OpenBracket" => "BracketLeft".into(),
                    "CloseBracket" => "BracketRight".into(),
                    "Backtick" => "Backquote".into(),
                    _ => other,
                },
            };
            assert_eq!(format!("{code:?}"), place, "{name}");
        }
        assert_eq!(code(0x2C), None, "Print Screen, which a Mac hasn't");
    }

    #[test]
    fn modifiers_are_macs() {
        let hotkey = hotkey(keys::REGION).unwrap();
        assert_eq!(hotkey, HotKey::new(Some(Modifiers::SHIFT | Modifiers::META), Code::Digit2), "Shift-Command-2");
        assert_eq!(super::hotkey(0x74 | CONTROL | OPTION).unwrap(), HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::F5));
        assert_eq!(super::hotkey(0x74).unwrap(), HotKey::new(None, Code::F5));
        assert_eq!(super::hotkey(0x2C | COMMAND), None);
    }

    #[test]
    fn holds_those_set_and_scrolling_captures_only_where_it_can_be_taken() {
        let table = [keys::REGION, 0, 0, 0x53 | COMMAND | SHIFT, 0x52 | COMMAND | SHIFT, 0];
        assert_eq!(wanted(&table, true), [(Action::Region, keys::REGION), (Action::Scroll, 0x53 | COMMAND | SHIFT), (Action::Record, 0x52 | COMMAND | SHIFT)]);
        assert_eq!(wanted(&table, false), [(Action::Region, keys::REGION), (Action::Record, 0x52 | COMMAND | SHIFT)]);
        assert!(wanted(&[0; 6], true).is_empty());
    }

    #[test]
    fn nothing_is_held_without_appkit() {
        // Tests run off the main thread, where AppKit isn't started: the watcher gives up at once,
        // having registered nothing.
        let hotkeys = start(keys::defaults, true, |_, _| unreachable!("no key was held"));
        hotkeys.stop();
    }
}
