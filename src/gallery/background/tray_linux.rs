//! The background icon on Linux: a StatusNotifierItem (see `background`), with its menu.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem};

use super::super::screenshot::{self, Capture};
use super::Command;

/// What to say after why there's no icon, on a desktop without a tray.
pub(super) const HINT: &str = " On GNOME, the AppIndicator extension adds them.";

/// Puts the icon in the panel's tray, whenever there's one (see `background::run`): its menu
/// sends commands on `tx`, and `shown` says whether it's in a tray now.
pub(super) fn spawn(tx: Sender<Command>, shown: Arc<AtomicBool>, scroll: bool) -> Result<Handle, String> {
    (Icon { tx, recording: false, shown, scroll }).assume_sni_available(true).spawn().map(Handle).map_err(|e| e.to_string())
}

/// The icon, while it's shown.
pub(super) struct Handle(ksni::blocking::Handle<Icon>);

impl Handle {
    /// The tray let go of it for good.
    pub(super) fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    /// Shows whether RSnip is recording.
    pub(super) fn set_recording(&self, recording: bool) {
        self.0.update(|i| i.recording = recording);
    }

    /// Takes the icon away, once the panel has let go of it.
    pub(super) fn shutdown(self) {
        self.0.shutdown().wait();
    }
}

struct Icon {
    tx: Sender<Command>,
    recording: bool,
    /// It's in the panel's tray: the tray (its StatusNotifierWatcher) is there and took it.
    shown: Arc<AtomicBool>,
    /// Scrolling captures can be taken (on X11).
    scroll: bool,
}

impl Icon {
    fn item(label: &str, command: Command) -> MenuItem<Icon> {
        let activate = Box::new(move |icon: &mut Icon| {
            let _ = icon.tx.send(command);
        });
        StandardItem { label: label.into(), activate, ..Default::default() }.into()
    }
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "rsnip".into()
    }

    fn title(&self) -> String {
        if self.recording { "RSnip: recording" } else { "RSnip" }.into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        [22, 32, 48, 64]
            .into_iter()
            .map(|size| {
                let mut bgra = crate::icon_art::render(size);
                if self.recording {
                    recording_dot(&mut bgra, size);
                }
                // ARGB, from the BGRA the art is drawn in.
                let data = bgra.chunks_exact(4).flat_map(|p| [p[3], p[2], p[1], p[0]]).collect();
                ksni::Icon { width: size, height: size, data }
            })
            .collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let description = if self.recording { "Recording. Click to stop" } else { "Click to take a screenshot or record" };
        ksni::ToolTip { title: "RSnip".into(), description: description.into(), ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(if self.recording { Command::StopRecording } else { Command::CapturePanel });
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let record = if self.recording {
            vec![Icon::item("Stop recording", Command::StopRecording)]
        } else {
            let mut items = vec![Icon::item("Record screen or window…", Command::RecordScreen), Icon::item("Record an area…", Command::RecordArea)];
            if self.scroll {
                items.push(Icon::item("Scrolling capture…", Command::Capture(Capture { mode: screenshot::Mode::Scroll, delay: 0 })));
            }
            items
        };
        record
            .into_iter()
            .chain([
                MenuItem::Separator,
                Icon::item("Open library", Command::OpenLibrary),
                Icon::item("Open screenshots folder", Command::OpenFolder),
                Icon::item("Capture panel…", Command::CapturePanel),
                Icon::item("Settings", Command::Settings),
                MenuItem::Separator,
                Icon::item("Quit RSnip", Command::Quit),
            ])
            .collect()
    }

    // ksni puts the icon in the tray again when it comes back.
    fn watcher_online(&self) {
        self.shown.store(true, Ordering::Relaxed);
    }

    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.shown.store(false, Ordering::Relaxed);
        true
    }
}

/// A red dot in the icon's corner while recording.
fn recording_dot(bgra: &mut [u8], size: i32) {
    let r = size as f32 * 0.22;
    let c = size as f32 - r - 1.0;
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
            let alpha = (r - d + 0.5).clamp(0.0, 1.0);
            if alpha > 0.0 {
                let i = (y * size + x) as usize * 4;
                for (k, v) in [0x30u8, 0x30, 0xE0, 0xFF].into_iter().enumerate() {
                    bgra[i + k] = (bgra[i + k] as f32 * (1.0 - alpha) + v as f32 * alpha) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::screenshot::Mode;
    use super::*;
    use std::sync::mpsc::channel;

    /// The menu's items, and what each asks for.
    fn menu(recording: bool, scroll: bool) -> Vec<(String, Option<Command>)> {
        let (tx, rx) = channel();
        let mut icon = Icon { tx, recording, shown: Arc::new(AtomicBool::new(true)), scroll };
        let items = ksni::Tray::menu(&icon);
        items
            .into_iter()
            .filter_map(|item| match item {
                MenuItem::Standard(item) => {
                    (item.activate)(&mut icon);
                    Some((item.label, rx.try_recv().ok()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_menu_has_a_scrolling_capture_on_x11() {
        let scroll = Command::Capture(Capture { mode: Mode::Scroll, delay: 0 });
        let items = menu(false, true);
        assert_eq!(items[..3], [("Record screen or window…".into(), Some(Command::RecordScreen)), ("Record an area…".into(), Some(Command::RecordArea)), ("Scrolling capture…".into(), Some(scroll))]);
        assert!(!menu(false, false).iter().any(|(_, c)| *c == Some(scroll)), "not on Wayland");
        assert_eq!(menu(true, true)[0], ("Stop recording".into(), Some(Command::StopRecording)));
        assert!(!menu(true, true).iter().any(|(_, c)| *c == Some(scroll)), "not while recording");
    }
}
