//! Shortcuts on macOS, as far as every system can build and test them: the keys Settings →
//! Shortcuts can record, what they're called, and how the Settings window and the menu-bar icon
//! pass a key between them while one is being recorded, and which keys macOS refused the icon
//! (see `Relay`). Registering them with macOS is `mac::hotkeys`'s.
//!
//! They're stored as Windows' are (see `shortcuts`), with Windows' key codes, and Win meaning
//! Command, Ctrl Control and Alt Option.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui::{Key, Modifiers};
use egui_phosphor::regular as icon;

use super::{valid, Action, Table, COUNT};

pub const CONTROL: u32 = 1 << 16;
pub const SHIFT: u32 = 2 << 16;
pub const OPTION: u32 = 4 << 16;
pub const COMMAND: u32 = 8 << 16;

/// Shift-Command-2, the one shortcut RSnip has from the start: a region capture, beside macOS's
/// own Shift-Command-3, 4 and 5.
pub const REGION: u32 = 0x32 | SHIFT | COMMAND;

/// The modifiers in the order Apple writes them: each as drawn, and in words. They're drawn with
/// RSnip's icon font (Phosphor), as egui's text fonts have no ⌃ or ⌥: all four alike.
const MODIFIERS: [(u32, &str, &str); 4] =
    [(CONTROL, icon::CONTROL, "Control"), (OPTION, icon::OPTION, "Option"), (SHIFT, icon::ARROW_FAT_UP, "Shift"), (COMMAND, icon::COMMAND, "Command")];

/// The arrow keys, drawn with the icon font too.
const ARROWS: [(u32, &str); 4] = [(0x25, icon::ARROW_LEFT), (0x26, icon::ARROW_UP), (0x27, icon::ARROW_RIGHT), (0x28, icon::ARROW_DOWN)];

/// Every key a shortcut can have here: its Windows key code (as stored), egui's name for the key
/// at its place on the keyboard (US layout's: so `Quote` is the key right of L), and what it's
/// called on a Mac. Esc isn't one: it cancels.
pub const KEYS: [(u32, Key, &str); 80] = [
    (0x41, Key::A, "A"),
    (0x42, Key::B, "B"),
    (0x43, Key::C, "C"),
    (0x44, Key::D, "D"),
    (0x45, Key::E, "E"),
    (0x46, Key::F, "F"),
    (0x47, Key::G, "G"),
    (0x48, Key::H, "H"),
    (0x49, Key::I, "I"),
    (0x4A, Key::J, "J"),
    (0x4B, Key::K, "K"),
    (0x4C, Key::L, "L"),
    (0x4D, Key::M, "M"),
    (0x4E, Key::N, "N"),
    (0x4F, Key::O, "O"),
    (0x50, Key::P, "P"),
    (0x51, Key::Q, "Q"),
    (0x52, Key::R, "R"),
    (0x53, Key::S, "S"),
    (0x54, Key::T, "T"),
    (0x55, Key::U, "U"),
    (0x56, Key::V, "V"),
    (0x57, Key::W, "W"),
    (0x58, Key::X, "X"),
    (0x59, Key::Y, "Y"),
    (0x5A, Key::Z, "Z"),
    (0x30, Key::Num0, "0"),
    (0x31, Key::Num1, "1"),
    (0x32, Key::Num2, "2"),
    (0x33, Key::Num3, "3"),
    (0x34, Key::Num4, "4"),
    (0x35, Key::Num5, "5"),
    (0x36, Key::Num6, "6"),
    (0x37, Key::Num7, "7"),
    (0x38, Key::Num8, "8"),
    (0x39, Key::Num9, "9"),
    (0x70, Key::F1, "F1"),
    (0x71, Key::F2, "F2"),
    (0x72, Key::F3, "F3"),
    (0x73, Key::F4, "F4"),
    (0x74, Key::F5, "F5"),
    (0x75, Key::F6, "F6"),
    (0x76, Key::F7, "F7"),
    (0x77, Key::F8, "F8"),
    (0x78, Key::F9, "F9"),
    (0x79, Key::F10, "F10"),
    (0x7A, Key::F11, "F11"),
    (0x7B, Key::F12, "F12"),
    (0x7C, Key::F13, "F13"),
    (0x7D, Key::F14, "F14"),
    (0x7E, Key::F15, "F15"),
    (0x7F, Key::F16, "F16"),
    (0x80, Key::F17, "F17"),
    (0x81, Key::F18, "F18"),
    (0x82, Key::F19, "F19"),
    (0x83, Key::F20, "F20"),
    (0x20, Key::Space, "Space"),
    (0x0D, Key::Enter, "Return"),
    (0x09, Key::Tab, "Tab"),
    // A Mac's delete key, and fn-delete.
    (0x08, Key::Backspace, "Delete"),
    (0x2E, Key::Delete, "Forward Delete"),
    (0x24, Key::Home, "Home"),
    (0x23, Key::End, "End"),
    (0x21, Key::PageUp, "Page Up"),
    (0x22, Key::PageDown, "Page Down"),
    (0x25, Key::ArrowLeft, "Left Arrow"),
    (0x26, Key::ArrowUp, "Up Arrow"),
    (0x27, Key::ArrowRight, "Right Arrow"),
    (0x28, Key::ArrowDown, "Down Arrow"),
    (0xBD, Key::Minus, "-"),
    (0xBB, Key::Equals, "="),
    (0xDB, Key::OpenBracket, "["),
    (0xDD, Key::CloseBracket, "]"),
    (0xDC, Key::Backslash, "\\"),
    (0xBA, Key::Semicolon, ";"),
    (0xDE, Key::Quote, "'"),
    (0xBC, Key::Comma, ","),
    (0xBE, Key::Period, "."),
    (0xBF, Key::Slash, "/"),
    (0xC0, Key::Backtick, "`"),
];

/// The key with the code `code`.
fn known(code: u32) -> Option<(u32, Key, &'static str)> {
    KEYS.into_iter().find(|k| k.0 == code)
}

pub fn defaults() -> Table {
    let mut table = [0; COUNT];
    table[Action::Region.index()] = REGION;
    table
}

/// The stored shortcuts, or the defaults before any were. One whose key can't be a shortcut here
/// (one copied from Windows, say) is none.
pub fn load(get: impl Fn(&str) -> Option<u32>) -> Table {
    super::stored(&get).map_or_else(defaults, |table| table.map(|key| if valid(key) != 0 && known(key & 0xFFFF).is_some() { key } else { 0 }))
}

fn is_function_key(code: u32) -> bool {
    (0x70..=0x83).contains(&code)
}

/// Why `key` can't be a global shortcut, if it can't: it needs Command, Control or Option (with
/// only Shift, or nothing, it's typing), unless it's a function key, which does nothing by itself.
pub fn refusal(key: u32) -> Option<&'static str> {
    let code = key & 0xFFFF;
    if known(code).is_none() || valid(key) == 0 {
        return Some("That key can't be a shortcut; try another.");
    }
    if is_function_key(code) || key & (COMMAND | CONTROL | OPTION) != 0 {
        return None;
    }
    if key & SHIFT != 0 {
        Some("Shift and a key is only typing: hold Command, Control or Option too.")
    } else {
        Some("Hold Command, Control or Option with that key; only function keys work on their own.")
    }
}

/// A shortcut's name as macOS draws them, ⇧⌘2 or ⌘Space, with the modifiers and arrows from
/// RSnip's icon font: for its windows only (see `words` for anywhere else).
pub fn name(key: u32) -> String {
    let code = key & 0xFFFF;
    let mut name: String = MODIFIERS.iter().filter(|m| key & m.0 != 0).map(|m| m.1).collect();
    match ARROWS.iter().find(|a| a.0 == code) {
        Some((_, arrow)) => name.push_str(arrow),
        None => name.push_str(&key_words(code)),
    }
    name
}

/// A shortcut's name as Apple writes it out: `Shift-Command-2`, `Command-Left Arrow` (for the
/// menu-bar icon's messages, which only macOS has).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn words(key: u32) -> String {
    let modifiers = MODIFIERS.iter().filter(|m| key & m.0 != 0).map(|m| m.2.to_owned());
    modifiers.chain([key_words(key & 0xFFFF)]).collect::<Vec<_>>().join("-")
}

/// The key `code` is, in words.
fn key_words(code: u32) -> String {
    known(code).map_or_else(|| format!("Key 0x{code:02X}"), |k| k.2.to_owned())
}

/// A key pressed in the Settings window, with the modifiers held, as a shortcut, or why it can't
/// be one. The key is taken by its place on the keyboard (`physical`), as macOS registers
/// shortcuts by place: so Shift-2 is 2, not @ or ".
pub fn pressed(key: Key, physical: Option<Key>, modifiers: Modifiers) -> Result<u32, &'static str> {
    let place = |key: Key| KEYS.into_iter().find(|k| k.1 == key).map(|k| k.0);
    let Some(code) = physical.and_then(place).or_else(|| place(key)) else { return Err("That key can't be a shortcut; try another.") };
    let held = [(modifiers.ctrl, CONTROL), (modifiers.alt, OPTION), (modifiers.shift, SHIFT), (modifiers.mac_cmd, COMMAND)];
    let key = held.into_iter().filter(|h| h.0).fold(code, |key, h| key | h.1);
    refusal(key).map_or(Ok(key), Err)
}

/// How long the Settings window counts as waiting for a key after it last said so: long enough to
/// say so once a second, short enough that one which crashed doesn't keep shortcuts from working.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const WAITING: Duration = Duration::from_secs(3);

/// How the Settings window, while it waits for a key, gets one that's already a shortcut: macOS
/// gives such a key to the menu-bar icon, which holds it, and never to the window. So the window
/// keeps saying it's waiting (`wait`), and the icon, while it is (`waiting`), hands the key over
/// in a file (`hand_over`) instead of doing what it's for, for the window to take (`take`).
///
/// The icon also says there which shortcuts macOS wouldn't let it hold (`set_refused`), as
/// nothing else would show it, for the window to warn of (`refused`).
pub struct Relay {
    dir: PathBuf,
}

impl Relay {
    /// The files in `dir` (RSnip's runtime folder).
    pub fn new(dir: PathBuf) -> Relay {
        Relay { dir }
    }

    fn waiting_file(&self) -> PathBuf {
        self.dir.join("shortcut-waiting")
    }

    fn pressed_file(&self) -> PathBuf {
        self.dir.join("shortcut-pressed")
    }

    /// Says the window is waiting for a key, as of `now`: said again every second or so.
    pub fn wait(&self, now: SystemTime) {
        let millis = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let _ = std::fs::write(self.waiting_file(), millis.to_string());
    }

    /// The window has stopped waiting, and wants no key it hasn't taken.
    pub fn stop(&self) {
        let _ = std::fs::remove_file(self.waiting_file());
        let _ = std::fs::remove_file(self.pressed_file());
    }

    /// The key handed over, if there is one, which is then gone.
    pub fn take(&self) -> Option<u32> {
        let key = std::fs::read_to_string(self.pressed_file()).ok()?;
        let _ = std::fs::remove_file(self.pressed_file());
        key.trim().parse().ok()
    }

    /// Where the icon says which shortcuts macOS refused: one key a line, as stored.
    fn refused_file(&self) -> PathBuf {
        self.dir.join("shortcuts-refused")
    }

    /// The shortcuts macOS refused the icon when it last held them (another app has the key, say),
    /// for the window to warn of: none if the icon held them all, or has let them go.
    pub fn refused(&self) -> Vec<u32> {
        let said = std::fs::read_to_string(self.refused_file()).unwrap_or_default();
        said.lines().filter_map(|line| line.trim().parse().ok()).collect()
    }
}

/// The menu-bar icon's side, which only macOS has.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Relay {
    /// The window was waiting for a key as of `now`.
    pub fn waiting(&self, now: SystemTime) -> bool {
        let said = std::fs::read_to_string(self.waiting_file()).ok().and_then(|t| t.trim().parse::<u64>().ok());
        said.is_some_and(|millis| fresh(UNIX_EPOCH + Duration::from_millis(millis), now))
    }

    /// Gives `key` to the window, if it's waiting for one as of `now`; false if it isn't.
    pub fn hand_over(&self, key: u32, now: SystemTime) -> bool {
        if !self.waiting(now) {
            return false;
        }
        // Whole or not at all, as the window may look at any moment.
        let part = self.dir.join("shortcut-pressed.part");
        std::fs::write(&part, key.to_string()).and_then(|_| std::fs::rename(&part, self.pressed_file())).is_ok()
    }

    /// Says macOS refused the icon `keys` as it held the shortcuts just now: written each time it
    /// holds them, and with none (no file) when it held them all or let them go.
    pub fn set_refused(&self, keys: &[u32]) {
        if keys.is_empty() {
            let _ = std::fs::remove_file(self.refused_file());
            return;
        }
        // Whole or not at all, as the window may look at any moment.
        let part = self.dir.join("shortcuts-refused.part");
        let said: String = keys.iter().map(|key| format!("{key}\n")).collect();
        let _ = std::fs::write(&part, said).and_then(|_| std::fs::rename(&part, self.refused_file()));
    }
}

/// Said at `said`, it's still so at `now`: less than `WAITING` before (or after, for a clock set
/// back).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn fresh(said: SystemTime, now: SystemTime) -> bool {
    match now.duration_since(said) {
        Ok(ago) => ago < WAITING,
        Err(ahead) => ahead.duration() < WAITING,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_region_capture_by_default_and_nothing_from_older_rsnips() {
        let none = |_: &str| None;
        assert_eq!(load(none), [REGION, 0, 0, 0, 0, 0]);
        assert_eq!(words(REGION), "Shift-Command-2");
        assert_eq!(load(|name| (name == "Hotkey").then_some(0x58 | COMMAND)), defaults(), "Windows' old single hotkey isn't taken");
    }

    #[test]
    fn once_one_is_stored_they_all_are_and_the_default_stays_away() {
        let full = 0x46 | OPTION | COMMAND;
        assert_eq!(load(|name| (name == "ShortcutFull").then_some(full)), [0, full, 0, 0, 0, 0]);
        assert_eq!(load(|name| (name == "ShortcutRegion").then_some(0)), [0; COUNT], "cleared");
        // Junk, and keys Windows has but a Mac doesn't (Print Screen), are none.
        let stored = |name: &str| match name {
            "ShortcutRegion" => Some(0x2C),
            "ShortcutFull" => Some(0x41 | 1 << 20),
            "ShortcutText" => Some(0x54 | CONTROL | SHIFT),
            _ => None,
        };
        assert_eq!(load(stored), [0, 0, 0, 0, 0, 0x54 | CONTROL | SHIFT]);
    }

    #[test]
    fn a_shortcut_needs_command_control_or_option_unless_its_a_function_key() {
        for usable in [REGION, 0x41 | COMMAND, 0x41 | CONTROL, 0x41 | OPTION, 0x20 | COMMAND, 0x74, 0x74 | SHIFT, 0x83, 0x25 | CONTROL | OPTION] {
            assert_eq!(refusal(usable), None, "{}", name(usable));
        }
        assert!(refusal(0x41).unwrap().contains("only function keys work on their own"), "A");
        assert!(refusal(0x20).is_some(), "Space");
        assert!(refusal(0x0D).is_some(), "Enter");
        assert!(refusal(0x32 | SHIFT).unwrap().contains("typing"), "Shift-2 is @");
        assert!(refusal(0x2C | COMMAND).unwrap().contains("can't be a shortcut"), "no Print Screen on a Mac");
        assert!(refusal(0x84 | COMMAND).is_some(), "F21: macOS has none");
        assert!(refusal(0).is_some());
    }

    #[test]
    fn names_are_macs() {
        let (ctrl, opt, shift, cmd) = (icon::CONTROL, icon::OPTION, icon::ARROW_FAT_UP, icon::COMMAND);
        assert_eq!(name(0x74 | CONTROL | OPTION), format!("{ctrl}{opt}F5"));
        assert_eq!(name(0x20 | COMMAND), format!("{cmd}Space"));
        assert_eq!(name(0x41 | COMMAND | SHIFT | OPTION | CONTROL), format!("{ctrl}{opt}{shift}{cmd}A"), "in Apple's order");
        assert_eq!(name(0x25 | COMMAND), format!("{cmd}{}", icon::ARROW_LEFT));
        assert_eq!(name(0x28 | OPTION), format!("{opt}{}", icon::ARROW_DOWN));
        assert_eq!(name(0x08 | COMMAND), format!("{cmd}Delete"));
        assert_eq!(name(0x0D | COMMAND), format!("{cmd}Return"));
        assert_eq!(name(0xBF | COMMAND), format!("{cmd}/"));
        assert_eq!(name(0x2C), "Key 0x2C");
    }

    #[test]
    fn names_in_words_are_apples() {
        assert_eq!(words(REGION), "Shift-Command-2");
        assert_eq!(words(0x74 | CONTROL | OPTION), "Control-Option-F5");
        assert_eq!(words(0x25 | COMMAND), "Command-Left Arrow");
        assert_eq!(words(0x41 | COMMAND | SHIFT | OPTION | CONTROL), "Control-Option-Shift-Command-A");
        assert_eq!(words(0x74), "F5");
        assert!(KEYS.iter().all(|k| words(k.0 | CONTROL | OPTION | SHIFT | COMMAND).is_ascii()), "for a terminal");
    }

    #[test]
    fn keys_are_taken_by_their_place() {
        // Shift-2 is @ (or " on some layouts): egui has the key at its place as `physical_key`.
        assert_eq!(pressed(Key::Quote, Some(Key::Num2), Modifiers::SHIFT | Modifiers::MAC_CMD), Ok(REGION));
        assert_eq!(pressed(Key::Num2, None, Modifiers::SHIFT | Modifiers::MAC_CMD), Ok(REGION), "without a place, the key");
        assert_eq!(pressed(Key::F5, Some(Key::F5), Modifiers::CTRL | Modifiers::ALT), Ok(0x74 | CONTROL | OPTION));
        assert_eq!(pressed(Key::F5, Some(Key::F5), Modifiers::NONE), Ok(0x74));
        assert_eq!(pressed(Key::A, Some(Key::A), Modifiers::SHIFT), Err(refusal(0x41 | SHIFT).unwrap()));
        assert!(pressed(Key::Escape, Some(Key::Escape), Modifiers::MAC_CMD).is_err(), "Esc cancels instead");
        // `command` is Command only on a Mac, where egui sets `mac_cmd` too.
        assert_eq!(pressed(Key::A, Some(Key::A), Modifiers::CTRL), Ok(0x41 | CONTROL));
    }

    #[test]
    fn every_key_has_one_code_and_one_name() {
        for (i, a) in KEYS.iter().enumerate() {
            assert!(KEYS[i + 1..].iter().all(|b| a.0 != b.0 && a.1 != b.1 && a.2 != b.2), "{a:?}");
            assert_eq!(pressed(a.1, Some(a.1), Modifiers::MAC_CMD), Ok(a.0 | COMMAND), "{a:?}");
        }
    }

    #[test]
    fn waiting_is_fresh_for_three_seconds_either_way() {
        let said = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        assert!(fresh(said, said));
        assert!(fresh(said, said + Duration::from_millis(2_900)));
        assert!(!fresh(said, said + WAITING), "the window crashed, say");
        assert!(fresh(said, said - Duration::from_secs(1)), "the clock went back a little");
        assert!(!fresh(said, said - Duration::from_secs(60)));
    }

    #[test]
    fn a_key_is_handed_over_only_while_the_window_waits() {
        let dir = std::env::temp_dir().join(format!("rsnip-relay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let relay = Relay::new(dir.clone());
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        relay.stop();
        assert!(!relay.waiting(now));
        assert!(!relay.hand_over(REGION, now), "not waiting: the shortcut does what it's for");
        relay.wait(now);
        assert!(relay.waiting(now + Duration::from_secs(1)));
        assert!(!relay.waiting(now + Duration::from_secs(10)), "a window that stopped saying so");
        assert!(!relay.hand_over(REGION, now + Duration::from_secs(10)));
        assert!(relay.hand_over(REGION, now + Duration::from_secs(1)));
        assert_eq!(relay.take(), Some(REGION));
        assert_eq!(relay.take(), None, "taken once");
        relay.hand_over(REGION, now);
        relay.stop();
        assert_eq!(relay.take(), None, "stopping drops what wasn't taken");
        assert!(!relay.waiting(now));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_icon_says_which_shortcuts_macos_refused_until_it_holds_them_all() {
        let dir = std::env::temp_dir().join(format!("rsnip-refused-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let relay = Relay::new(dir.clone());
        relay.set_refused(&[]);
        assert!(relay.refused().is_empty(), "no icon has said anything");
        let full = 0x46 | OPTION | COMMAND;
        relay.set_refused(&[REGION, full]);
        assert_eq!(relay.refused(), [REGION, full]);
        assert!(!dir.join("shortcuts-refused.part").exists(), "written whole");
        relay.set_refused(&[full]);
        assert_eq!(relay.refused(), [full], "each time it holds them, afresh");
        relay.set_refused(&[]);
        assert!(relay.refused().is_empty(), "all held, or let go");
        assert!(!dir.join("shortcuts-refused").exists());
        std::fs::write(dir.join("shortcuts-refused"), "junk\n42\n").unwrap();
        assert_eq!(relay.refused(), [42], "a line it can't read is none");
        let _ = std::fs::remove_dir_all(dir);
    }
}
