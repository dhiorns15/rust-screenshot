//! Settings → Shortcuts on macOS. Each action's key is recorded here, from the keys pressed in
//! this window, and kept in RSnip's own settings; the menu-bar icon registers them with macOS (see
//! `mac::hotkeys`), and picks up a change within a second.
//!
//! A key that's already a shortcut never reaches this window (macOS gives it to the icon), so
//! while a key is awaited the icon hands such keys over instead of acting on them (see
//! `shortcuts::mac::Relay`). The icon says there too which keys macOS refused it (another app has
//! the key), and the page warns of them.

use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Align, Color32, Layout, RichText, Ui};

use super::linux_shortcuts::first_column;
use super::{key_cap, warning, SettingsApp};
use crate::gallery::theme::{self, icon};
use crate::shortcuts::mac::{self as keys, Relay};
use crate::shortcuts::{self, Action};

/// How often the window says again that it's waiting for a key (see `keys::WAITING`).
const SAY_AGAIN: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct MacShortcuts {
    /// The action whose new key is being waited for, and when the window last said so.
    recording: Option<(Action, Instant)>,
}

impl SettingsApp {
    fn relay(&self) -> Relay {
        Relay::new(self.env.key_relay_dir.clone())
    }

    /// Stops waiting for a key, if it was.
    pub(super) fn stop_recording_key(&mut self) {
        if self.mac_keys.recording.take().is_some() {
            self.relay().stop();
        }
    }

    pub(super) fn mac_shortcuts(&mut self, ui: &mut Ui) {
        // Before the buttons, so a key pressed for a shortcut doesn't press one of them too.
        self.record_mac_key(ui);
        if !self.env.tray_running() {
            warning(ui, "RSnip isn't in the menu bar, so these shortcuts don't work until it is.", |ui| {
                if ui.button(theme::label(icon::PLAY, "Start RSnip")).clicked() {
                    self.env.start_tray();
                }
            });
        }
        let table = keys::load(|name| self.env.setting(name));
        let actions: Vec<Action> = Action::ALL.into_iter().filter(|&a| a != Action::Scroll || self.env.scroll_capture).collect();
        theme::card(ui, |ui| {
            for (i, &action) in actions.iter().enumerate() {
                if i > 0 {
                    ui.separator();
                }
                let key = shortcuts::get(&table, action);
                let recording = self.mac_keys.recording.is_some_and(|r| r.0 == action);
                ui.horizontal(|ui| {
                    first_column(ui, action.label());
                    if recording {
                        ui.label(RichText::new("Press the keys…").color(theme::ACCENT));
                    } else {
                        key_cap(ui, (key != 0).then(|| keys::name(key)).as_deref());
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add_enabled(key != 0 && !recording, egui::Button::new("Clear")).clicked() {
                            self.store(table, action, 0);
                            self.note = Some(format!("{} has no shortcut now.", action.label()));
                        }
                        if recording {
                            if ui.button("Cancel").clicked() {
                                self.stop_recording_key();
                                self.note = None;
                            }
                        } else {
                            let set = ui.button("Set…");
                            if set.clicked() {
                                // So Enter or Space, pressed for the shortcut, doesn't press it again.
                                set.surrender_focus();
                                self.relay().wait(SystemTime::now());
                                self.mac_keys.recording = Some((action, Instant::now()));
                                self.note = Some(format!("Press the new shortcut for {} (Esc cancels).", action.label().to_lowercase()));
                            }
                        }
                    });
                });
            }
        });
        for (a, b) in shortcuts::conflicts(&table) {
            let text = format!("{} is set for both {} and {}; only one of them will run.", keys::name(shortcuts::get(&table, a)), a.label(), b.label().to_lowercase());
            ui.label(RichText::new(text).color(Color32::from_rgb(255, 120, 110)));
        }
        // As the icon last held them; without it, the warning above says enough.
        let refused = if self.env.tray_running() { self.relay().refused() } else { Vec::new() };
        for &action in &actions {
            let key = shortcuts::get(&table, action);
            if key != 0 && refused.contains(&key) {
                let text = format!("{} is taken by another app or by macOS, so it doesn't run {}: give it another key.", keys::name(key), action.label().to_lowercase());
                ui.label(RichText::new(text).color(Color32::from_rgb(255, 120, 110)));
            }
        }
        let muted = theme::palette(ui).muted;
        ui.label(RichText::new("Shortcuts work while RSnip is in the menu bar, even with the library closed.").color(muted));
        let system = "Keys macOS keeps for itself don't reach RSnip: Shift-Command-3, Shift-Command-4 and Shift-Command-5 are \
                      its own screenshot keys, unless they're turned off in System Settings > Keyboard > Keyboard Shortcuts > \
                      Screenshots.";
        ui.label(RichText::new(system).color(muted));
    }

    /// While a shortcut is being recorded, takes this frame's key presses (so nothing else reacts
    /// to them), and any the menu-bar icon handed over, and saves the first that makes a shortcut;
    /// Esc cancels.
    fn record_mac_key(&mut self, ui: &mut Ui) {
        let Some((action, said)) = self.mac_keys.recording else { return };
        let relay = self.relay();
        if said.elapsed() >= SAY_AGAIN {
            relay.wait(SystemTime::now());
            self.mac_keys.recording = Some((action, Instant::now()));
        }
        // To look for a key handed over a few times a second.
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        let events = ui.input_mut(|i| {
            let keys: Vec<egui::Event> = i.events.iter().filter(|e| matches!(e, egui::Event::Key { .. })).cloned().collect();
            i.events.retain(|e| !matches!(e, egui::Event::Key { .. }));
            keys
        });
        let mut pressed: Vec<Result<u32, &str>> = Vec::new();
        for event in events {
            let egui::Event::Key { key, physical_key, pressed: down, repeat, modifiers } = event else { continue };
            use egui::Key::*;
            let modifier = matches!(key, ShiftLeft | ShiftRight | ControlLeft | ControlRight | AltLeft | AltRight | SuperLeft | SuperRight);
            if !down || repeat || modifier {
                continue;
            }
            if key == Escape && modifiers.is_none() {
                self.stop_recording_key();
                self.note = None;
                return;
            }
            pressed.push(keys::pressed(key, physical_key, modifiers));
        }
        // As if pressed here.
        if let Some(key) = relay.take() {
            pressed.push(keys::refusal(key).map_or(Ok(key), Err));
        }
        for key in pressed {
            match key {
                Err(why) => self.note = Some(why.to_owned()),
                Ok(key) => {
                    self.stop_recording_key();
                    let table = keys::load(|name| self.env.setting(name));
                    let (name, runs) = (keys::name(key), action.label().to_lowercase());
                    self.note = Some(match self.store(table, action, key) {
                        Some(before) => format!("{name} now runs {runs}, instead of {}.", before.label().to_lowercase()),
                        None => format!("{name} now runs {runs}."),
                    });
                    return;
                }
            }
        }
    }

    /// Gives `key` (or none) to `action`, taking it from the action that had it (returned), and
    /// stores all six, so the default doesn't come back.
    fn store(&self, mut table: shortcuts::Table, action: Action, key: u32) -> Option<Action> {
        let taken = shortcuts::assign(&mut table, action, key);
        for action in Action::ALL {
            self.env.set_setting(action.setting(), shortcuts::get(&table, action));
        }
        taken
    }
}
