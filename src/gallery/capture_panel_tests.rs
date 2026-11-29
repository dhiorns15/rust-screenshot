//! The capture panel driven headlessly (egui_kittest), with sandboxed settings and a pretend tray
//! app, plus pixel snapshots of it on Linux.

use std::time::Duration;

use eframe::egui::accesskit::{Role, Toggled};
use eframe::egui::{Key, Pos2, Rect, Vec2, ViewportCommand, ViewportId};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;

use super::capture_panel::{CapturePanel, Moving, WIDTH};
use super::env::{Env, TrayRequest};
use super::platform::SoundDevice;
use super::tests;
use crate::options;

/// The panel as the tray app (Windows) has it, after `setup` has prepared the sandbox.
fn panel(name: &str, setup: impl FnOnce(&mut Env)) -> Harness<'static, CapturePanel> {
    let mut env = Env::sandbox(tests::sandbox_dir(name));
    env.tray_app = true;
    env.scroll_capture = true;
    setup(&mut env);
    // Tall, so everything shows; the real window is as high as its content.
    let mut h = Harness::builder().with_size(Vec2::new(WIDTH, 800.0)).build_eframe(move |cc| CapturePanel::new(&cc.egui_ctx, env, None, Default::default()));
    settle(&mut h);
    h
}

/// The panel as Linux has it, on Wayland unless `setup` says it's X11.
fn linux_panel(name: &str, setup: impl FnOnce(&mut Env)) -> Harness<'static, CapturePanel> {
    panel(name, |env| {
        env.tray_app = false;
        env.scroll_capture = false;
        setup(env);
    })
}

fn settle(h: &mut Harness<CapturePanel>) {
    for _ in 0..4 {
        h.step();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn click(h: &mut Harness<CapturePanel>, label: &str) {
    h.get_by_label(label).click();
    settle(h);
}

/// Opens a drop-down, which shows the one chosen as its value.
fn open_list(h: &mut Harness<CapturePanel>, chosen: &str) {
    h.get_by_value(chosen).click();
    settle(h);
}

fn toggle(h: &mut Harness<CapturePanel>, label: &str) {
    h.get_by_role_and_label(Role::CheckBox, label).click();
    settle(h);
}

fn is_on(h: &Harness<CapturePanel>, label: &str) -> bool {
    h.get_by_role_and_label(Role::CheckBox, label).accesskit_node().toggled() == Some(Toggled::True)
}

fn is_disabled(h: &Harness<CapturePanel>, label: &str) -> bool {
    h.get_by_role_and_label(Role::CheckBox, label).accesskit_node().is_disabled()
}

fn requests(h: &Harness<CapturePanel>) -> Vec<TrayRequest> {
    h.state().env.sandboxed().requests.clone()
}

fn mic(id: &str, name: &str) -> SoundDevice {
    SoundDevice { id: id.into(), name: name.into() }
}

fn setting(h: &Harness<CapturePanel>, option: options::Choice) -> u32 {
    option.read(|name| h.state().env.setting(name))
}

/// Tells the window it has the focus, or hasn't.
fn focus(h: &mut Harness<CapturePanel>, focused: bool) {
    h.input_mut().viewports.entry(ViewportId::ROOT).or_default().focused = Some(focused);
    settle(h);
}

/// What pressing Capture (or Enter) is asked to run, and whether the panel closes for it.
fn launched(h: &Harness<CapturePanel>) -> Option<&'static str> {
    h.state().launch.get()
}

#[test]
fn opens_on_image_and_the_tabs_switch_and_are_remembered() {
    let mut h = panel("panel-tabs", |_| {});
    assert_eq!(setting(&h, options::CAPTURE_PANEL_TAB), 0);
    assert!(h.query_by_label("Capture").is_some() && h.query_by_label("Record").is_none());
    assert!(h.query_by_role_and_label(Role::CheckBox, "Open in editor").is_some());
    assert!(h.query_by_role_and_label(Role::CheckBox, "Computer sound").is_none(), "that's on Video");

    click(&mut h, "Video");
    assert_eq!(setting(&h, options::CAPTURE_PANEL_TAB), 1);
    assert!(h.query_by_label("Record").is_some() && h.query_by_label("Capture").is_none(), "the button says what it does");
    assert!(h.query_by_role_and_label(Role::CheckBox, "Computer sound").is_some());
    assert!(h.query_by_role_and_label(Role::CheckBox, "Open in editor").is_none());

    click(&mut h, "Image");
    assert_eq!(setting(&h, options::CAPTURE_PANEL_TAB), 0);
    assert!(requests(&h).is_empty(), "the tray app has no use for it");

    // The next time it's opened, it's on the tab it was left on.
    let again = panel("panel-tabs-again", |env| env.set_setting(options::CAPTURE_PANEL_TAB.name, 1));
    assert!(again.query_by_label("Record").is_some());
}

#[test]
fn the_selections_are_chosen_from_drop_downs_and_remembered() {
    let mut h = panel("panel-selection", |_| {});
    assert!(h.query_by_label("Selection").is_some());
    open_list(&mut h, "Region");
    for choice in ["Region", "Full screen", "Last area", "Scrolling", "Text"] {
        assert!(h.query_by_label(choice).is_some(), "{choice}");
    }
    click(&mut h, "Last area");
    assert_eq!(setting(&h, options::CAPTURE_PANEL_IMAGE), 2);
    assert!(h.query_by_value("Last area").is_some());
    assert!(h.query_by_label("The same area as last time.").is_some(), "with what it does");

    // The video one is its own.
    click(&mut h, "Video");
    assert!(h.query_by_value("Area").is_some());
    assert_eq!(setting(&h, options::CAPTURE_PANEL_IMAGE), 2, "the image one is kept");

    let again = panel("panel-selection-again", |env| env.set_setting(options::CAPTURE_PANEL_IMAGE.name, 4));
    assert!(again.query_by_value("Text").is_some());
}

#[test]
fn wayland_does_not_scroll_and_only_linux_picks_a_screen_or_window() {
    let mut h = linux_panel("panel-linux-lists", |_| {});
    open_list(&mut h, "Region");
    assert!(h.query_by_label("Full screen").is_some());
    assert!(h.query_by_label("Scrolling").is_none(), "not on Wayland");
    click(&mut h, "Text");
    click(&mut h, "Video");
    open_list(&mut h, "Area");
    assert!(h.query_by_label("Screen or window").is_some());

    let mut h = panel("panel-windows-lists", |_| {});
    click(&mut h, "Video");
    open_list(&mut h, "Area");
    assert!(h.query_by_label("Screen or window").is_none());

    // A scrolling capture remembered somewhere else is a region capture here.
    let mut h = linux_panel("panel-linux-scrolling", |env| env.set_setting(options::CAPTURE_PANEL_IMAGE.name, 3));
    assert!(h.query_by_value("Region").is_some());
    h.key_press(Key::Enter);
    settle(&mut h);
    assert_eq!(launched(&h), Some("--region"));

    // On X11 it scrolls, as on Windows.
    let mut h = linux_panel("panel-x11-lists", |env| env.scroll_capture = true);
    open_list(&mut h, "Region");
    click(&mut h, "Scrolling");
    assert_eq!(setting(&h, options::CAPTURE_PANEL_IMAGE), 3);
    assert!(h.query_by_label("Drag over what scrolls, and RSnip scrolls it for you.").is_some());
    click(&mut h, "Capture");
    assert_eq!(launched(&h), Some("--scroll"));
}

#[test]
fn capture_closes_and_asks_for_what_is_chosen() {
    // Windows: each image selection, then the recording.
    for (index, flag) in [(0, "--region"), (1, "--full"), (2, "--last"), (3, "--scroll"), (4, "--text")] {
        let mut h = panel("panel-capture", |env| env.set_setting(options::CAPTURE_PANEL_IMAGE.name, index));
        assert_eq!(launched(&h), None);
        click(&mut h, "Capture");
        assert!(h.state().closing, "{flag}");
        assert_eq!(launched(&h), Some(flag));
    }
    let mut h = panel("panel-record", |env| env.set_setting(options::CAPTURE_PANEL_TAB.name, 1));
    click(&mut h, "Record");
    assert!(h.state().closing);
    assert_eq!(launched(&h), Some("--record"));

    // Linux on Wayland: no scrolling, and a screen or window to record.
    for (index, flag) in [(0, "--region"), (1, "--full"), (2, "--last"), (4, "--text")] {
        let mut h = linux_panel("panel-capture-linux", |env| env.set_setting(options::CAPTURE_PANEL_IMAGE.name, index));
        click(&mut h, "Capture");
        assert_eq!(launched(&h), Some(flag));
    }
    for (index, flag) in [(0, "--record"), (1, "--record-screen")] {
        let mut h = linux_panel("panel-record-linux", |env| {
            env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
            env.set_setting(options::CAPTURE_PANEL_VIDEO.name, index);
        });
        click(&mut h, "Record");
        assert!(h.state().closing);
        assert_eq!(launched(&h), Some(flag));
    }
}

#[test]
fn what_is_picked_here_is_what_capture_runs() {
    let mut h = linux_panel("panel-pick-then-capture", |_| {});
    click(&mut h, "Video");
    open_list(&mut h, "Area");
    click(&mut h, "Screen or window");
    assert_eq!(setting(&h, options::CAPTURE_PANEL_VIDEO), 1);
    click(&mut h, "Record");
    assert_eq!(launched(&h), Some("--record-screen"));
}

#[test]
fn enter_captures_too() {
    let mut h = panel("panel-enter", |env| env.set_setting(options::CAPTURE_PANEL_IMAGE.name, 1));
    h.key_press(Key::Enter);
    settle(&mut h);
    assert!(h.state().closing);
    assert_eq!(launched(&h), Some("--full"));
}

#[test]
fn enter_does_not_capture_while_a_list_is_open() {
    let mut h = panel("panel-enter-list", |_| {});
    open_list(&mut h, "Region");
    h.key_press(Key::Enter);
    settle(&mut h);
    assert_eq!(launched(&h), None);
    assert!(!h.state().closing);
}

#[test]
fn the_button_shows_the_shortcut_for_what_it_does() {
    // Print Screen is the region capture's by default.
    let mut h = panel("panel-shortcut", |_| {});
    assert!(h.query_by_label("PrtScn").is_some());
    open_list(&mut h, "Region");
    click(&mut h, "Full screen");
    assert!(h.query_by_label("PrtScn").is_none(), "the full capture has none");
    click(&mut h, "Video");
    assert!(h.query_by_label("PrtScn").is_none());

    let record = 0x52 | (1 | 2) << 16;
    let mut h = panel("panel-shortcut-record", |env| {
        env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
        env.set_setting("ShortcutRegion", crate::shortcuts::PRINT_SCREEN);
        env.set_setting("ShortcutRecord", record);
    });
    assert!(h.query_by_label("Ctrl+Shift+R").is_some());
    click(&mut h, "Image");
    assert!(h.query_by_label("PrtScn").is_some());

    // Linux has none.
    let h = linux_panel("panel-shortcut-linux", |_| {});
    assert!(h.query_by_label("PrtScn").is_none());
}

#[test]
fn switches_save_the_option_and_tell_the_tray_app() {
    let mut h = panel("panel-switches", |_| {});
    assert!(is_on(&h, "Save to folder"), "on by default");
    toggle(&mut h, "Save to folder");
    assert!(!is_on(&h, "Save to folder"));
    assert_eq!(h.state().env.setting(options::SAVE_TO_FOLDER.name), Some(0));
    assert_eq!(requests(&h), [TrayRequest::SettingsChanged]);

    assert!(!is_on(&h, "Open in editor"));
    toggle(&mut h, "Open in editor");
    assert_eq!(h.state().env.setting(options::OPEN_EDITOR.name), Some(1));
    toggle(&mut h, "Magnifier");
    assert_eq!(h.state().env.setting(options::SHOW_MAGNIFIER.name), Some(0));
    toggle(&mut h, "Hide RSnip while capturing");
    assert_eq!(h.state().env.setting(options::HIDE_WHILE_CAPTURING.name), Some(0));

    click(&mut h, "Video");
    assert!(is_on(&h, "Computer sound"), "on by default");
    toggle(&mut h, "Computer sound");
    assert_eq!(h.state().env.setting(options::RECORD_SOUND.name), Some(0));
    assert!(!is_on(&h, "Microphone"), "off by default");
    toggle(&mut h, "Microphone");
    assert_eq!(h.state().env.setting(options::RECORD_MICROPHONE.name), Some(1));
    assert_eq!(requests(&h).len(), 6);
    assert!(requests(&h).iter().all(|r| *r == TrayRequest::SettingsChanged));
    assert!(!h.state().closing, "switching doesn't close it");
}

#[test]
fn linux_has_no_magnifier_or_hiding_to_change() {
    let h = linux_panel("panel-linux-switches", |_| {});
    assert!(h.query_by_role_and_label(Role::CheckBox, "Save to folder").is_some());
    assert!(h.query_by_role_and_label(Role::CheckBox, "Open in editor").is_some());
    assert!(h.query_by_label("Hide RSnip while capturing").is_none());
    // macOS's picker has a magnifier, Linux's none.
    assert_eq!(h.query_by_role_and_label(Role::CheckBox, "Magnifier").is_some(), super::platform::MAGNIFIER);
}

#[test]
fn format_and_frame_rate_are_chosen_here() {
    let mut h = panel("panel-format", |_| {});
    click(&mut h, "Video");
    open_list(&mut h, "30 fps");
    click(&mut h, "60 fps");
    assert_eq!(h.state().env.setting(options::RECORD_FPS.name), Some(60));
    click(&mut h, "GIF");
    assert_eq!(h.state().env.setting(options::RECORD_GIF.name), Some(1));
    assert!(h.get_by_value("60 fps").accesskit_node().is_disabled(), "GIFs have their own frame rate");
    click(&mut h, "MP4");
    assert_eq!(h.state().env.setting(options::RECORD_GIF.name), Some(0));
    assert_eq!(requests(&h).len(), 3);
}

#[test]
fn sound_is_greyed_out_for_gifs() {
    let mut h = panel("panel-gif", |env| {
        env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
        env.set_setting(options::RECORD_MICROPHONE.name, 1);
    });
    assert!(h.query_by_label("GIFs have no sound").is_none());
    assert!(!is_disabled(&h, "Computer sound") && !is_disabled(&h, "Microphone"));
    click(&mut h, "GIF");
    assert!(h.query_by_label("GIFs have no sound").is_some());
    assert!(is_disabled(&h, "Computer sound") && is_disabled(&h, "Microphone"));
    assert!(h.get_by_value("Default microphone").accesskit_node().is_disabled(), "nor can a microphone be picked");
}

#[test]
fn the_microphone_is_picked_from_those_connected() {
    let mics = vec![mic("usb-1", "USB Microphone"), mic("array-2", "Laptop array")];
    let mut h = panel("panel-mic", |env| {
        env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
        env.sandboxed().microphones = mics;
    });
    assert!(h.query_by_value("Default microphone").is_none(), "only with the microphone on");
    toggle(&mut h, "Microphone");
    open_list(&mut h, "Default microphone");
    assert!(h.query_by_label("USB Microphone").is_some() && h.query_by_label("Laptop array").is_some());
    click(&mut h, "Laptop array");
    assert_eq!(h.state().env.text_setting(options::RECORD_MICROPHONE_DEVICE).as_deref(), Some("array-2"));
    assert!(h.query_by_value("Laptop array").is_some(), "shown by name");
    assert_eq!(requests(&h).len(), 2, "the switch and the choice");

    open_list(&mut h, "Laptop array");
    click(&mut h, "Default microphone");
    assert_eq!(h.state().env.text_setting(options::RECORD_MICROPHONE_DEVICE).as_deref(), Some(""));
}

#[test]
fn the_camera_is_turned_on_and_picked_here_even_for_gifs() {
    let mut h = panel("panel-camera", |env| {
        env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
        env.sandboxed().cameras = vec![mic("/dev/video2", "USB Camera")];
    });
    assert!(!is_on(&h, "Camera"), "off to begin with");
    assert!(h.query_by_value("First camera").is_none(), "only with the camera on");
    toggle(&mut h, "Camera");
    assert_eq!(h.state().env.setting(options::RECORD_CAMERA.name), Some(1));
    open_list(&mut h, "First camera");
    click(&mut h, "USB Camera");
    assert_eq!(h.state().env.text_setting(options::RECORD_CAMERA_DEVICE).as_deref(), Some("/dev/video2"));
    assert_eq!(requests(&h).len(), 2, "the switch and the choice");
    // It's on the screen, not in the video, so a GIF has it too.
    click(&mut h, "GIF");
    assert!(!is_disabled(&h, "Camera") && !h.get_by_value("USB Camera").accesskit_node().is_disabled());
}

/// The panel on Video with the camera on, and the sandbox's cameras.
fn panel_with_the_camera(name: &str, setup: impl FnOnce(&mut Env)) -> Harness<'static, CapturePanel> {
    panel(name, |env| {
        env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
        env.set_setting(options::RECORD_CAMERA.name, 1);
        env.sandboxed().cameras = vec![mic("/dev/video0", "Integrated Camera"), mic("/dev/video2", "USB Camera")];
        setup(env);
    })
}

/// The bubbles the panel has shown, by camera.
fn bubbles(h: &Harness<CapturePanel>) -> Vec<Option<String>> {
    h.state().env.sandboxed().bubbles_shown.iter().map(|launch| launch.device.clone()).collect()
}

/// Steps until egui's clock has moved on `seconds`.
fn wait(h: &mut Harness<CapturePanel>, seconds: f64) {
    let time = |h: &Harness<CapturePanel>| h.ctx.input(|i| i.time);
    let until = time(h) + seconds;
    while time(h) < until {
        h.step();
    }
}

#[test]
fn with_the_camera_on_video_shows_its_bubble_to_set_it_up() {
    let mut h = panel_with_the_camera("panel-bubble", |_| {});
    wait(&mut h, 0.5);
    assert_eq!(bubbles(&h), [None], "the first camera, once the panel's in place");
    let shown = h.state().env.sandboxed().bubbles_shown[0].clone();
    assert!(!shown.recording && shown.area.is_none(), "by itself, with its buttons: {shown:?}");
    settle(&mut h);
    assert_eq!(bubbles(&h).len(), 1, "once");

    // Another camera shows that one instead.
    open_list(&mut h, "First camera");
    click(&mut h, "USB Camera");
    assert_eq!(bubbles(&h), [None, Some("/dev/video2".into())]);
    assert_eq!(h.state().camera.as_ref().unwrap().device.as_deref(), Some("/dev/video2"));

    // Only on Video, with the camera on.
    click(&mut h, "Image");
    assert!(h.state().camera.is_none());
    click(&mut h, "Video");
    assert_eq!(bubbles(&h).len(), 3);
    toggle(&mut h, "Camera");
    assert!(h.state().camera.is_none());

    // Where it was last dragged to, if it has been.
    let mut h = panel_with_the_camera("panel-bubble-placed", |env| env.set_text_setting(options::RECORD_CAMERA_PLACE, "900,700"));
    wait(&mut h, 0.5);
    assert_eq!(h.state().env.sandboxed().bubbles_shown[0].corner, Some((900, 700)));

    // Not at all with the camera off.
    let mut h = panel("panel-bubble-off", |env| env.set_setting(options::CAPTURE_PANEL_TAB.name, 1));
    wait(&mut h, 0.5);
    assert!(bubbles(&h).is_empty());
}

#[test]
fn its_bubble_goes_before_a_recording_and_is_back_after_one_kept_open() {
    let mut h = panel_with_the_camera("panel-bubble-record", |_| {});
    wait(&mut h, 0.5);
    click(&mut h, "Record");
    assert!(h.state().closing && h.state().camera.is_none(), "gone, so the camera is free for the recording's");

    // Kept open, the tray app hides it while it records, and it's back after.
    let mut h = panel_with_the_camera("panel-bubble-record-pinned", |env| env.set_setting(options::CAPTURE_PANEL_KEEP_OPEN.name, 1));
    wait(&mut h, 0.5);
    click(&mut h, "Record");
    assert_eq!(h.state().env.sandboxed().captures_started, ["--record"]);
    assert!(!h.state().closing && h.state().camera.is_none());
    wait(&mut h, 1.0);
    assert!(h.state().camera.is_none(), "not while the tray app is taking the panel down");
    wait(&mut h, 1.5);
    assert!(h.state().camera.is_some(), "back with the pointer on the panel");
    assert_eq!(bubbles(&h).len(), 2);
}

#[test]
fn losing_the_focus_to_its_bubble_doesnt_close_it() {
    let mut h = panel_with_the_camera("panel-bubble-focus", |env| env.tray_app = false);
    wait(&mut h, 0.5);
    focus(&mut h, true);
    h.state().camera.as_ref().unwrap().bubble.touch();
    focus_once(&mut h, false);
    assert!(!h.state().closing, "the bubble has it");
    settle(&mut h);
    assert!(!h.state().closing);
    // It takes it back once the bubble's let go of (a moment after, by the clock).
    std::thread::sleep(Duration::from_millis(1600));
    let asked = |h: &Harness<CapturePanel>| h.output().viewport_output[&ViewportId::ROOT].commands.contains(&ViewportCommand::Focus);
    let mut was_asked = false;
    let time = |h: &Harness<CapturePanel>| h.ctx.input(|i| i.time);
    let until = time(&h) + 3.0;
    while !was_asked && time(&h) < until {
        h.step();
        was_asked = asked(&h);
    }
    assert!(was_asked, "it asks for the focus back");
    assert!(!h.state().closing);
    focus(&mut h, true);
    assert!(!h.state().closing);

    // Otherwise losing it closes the panel, as ever.
    focus(&mut h, false);
    assert!(h.state().closing);
}

#[test]
fn a_microphone_plugged_in_later_shows_when_the_list_opens() {
    let mut h = panel("panel-mic-later", |env| {
        env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
        env.set_setting(options::RECORD_MICROPHONE.name, 1);
        env.sandboxed().microphones = vec![mic("usb-1", "USB Microphone")];
    });
    open_list(&mut h, "Default microphone");
    assert!(h.query_by_label("USB Microphone").is_some() && h.query_by_label("Headset").is_none());
    open_list(&mut h, "Default microphone");
    assert!(h.query_by_label("USB Microphone").is_none(), "closed");
    h.state().env.sandboxed().microphones.push(mic("headset-2", "Headset"));
    open_list(&mut h, "Default microphone");
    assert_eq!(h.state().env.sandboxed().sound_device_lookups.len(), 3, "when it showed, and each time it opened");
    click(&mut h, "Headset");
    assert_eq!(h.state().env.text_setting(options::RECORD_MICROPHONE_DEVICE).as_deref(), Some("headset-2"));
}

#[test]
fn a_microphone_that_is_gone_is_said_to_be_not_connected() {
    let h = panel("panel-mic-gone", |env| {
        env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
        env.set_setting(options::RECORD_MICROPHONE.name, 1);
        env.set_text_setting(options::RECORD_MICROPHONE_DEVICE, "unplugged-3");
    });
    assert!(h.query_by_value("unplugged-3 (not connected)").is_some());
    assert!(requests(&h).is_empty(), "looking at it changes nothing");
}

#[test]
fn the_footer_opens_the_library() {
    let mut h = panel("panel-library", |_| {});
    h.get_by_label_contains("Open library").click();
    settle(&mut h);
    assert_eq!(h.state().env.sandboxed().library_opened, 1);
    assert!(h.state().closing);
    assert_eq!(launched(&h), None, "that's not a capture");
}

#[test]
fn the_gear_opens_settings_and_on_video_settings_on_recording() {
    let mut h = panel("panel-gear", |_| {});
    click(&mut h, "Settings");
    assert_eq!(h.state().env.sandboxed().settings_opened, 1);
    assert_eq!(h.state().env.sandboxed().recording_settings_opened, 0);
    assert!(h.state().closing);

    let mut h = panel("panel-gear-video", |env| env.set_setting(options::CAPTURE_PANEL_TAB.name, 1));
    click(&mut h, "Settings");
    assert_eq!(h.state().env.sandboxed().recording_settings_opened, 1);
    assert_eq!(h.state().env.sandboxed().settings_opened, 0, "not Settings on its first section");
    assert!(h.state().closing);
}

#[test]
fn esc_closes_it() {
    let mut h = panel("panel-esc", |_| {});
    assert!(!h.state().closing);
    h.key_press(Key::Escape);
    settle(&mut h);
    assert!(h.state().closing);
    assert_eq!(launched(&h), None);
}

#[test]
fn esc_closes_a_list_first() {
    let mut h = panel("panel-esc-list", |_| {});
    open_list(&mut h, "Region");
    assert!(h.query_by_label("Full screen").is_some());
    h.key_press(Key::Escape);
    settle(&mut h);
    assert!(h.query_by_label("Full screen").is_none(), "the list closed");
    assert!(!h.state().closing, "but not the panel");
}

#[test]
fn closes_when_it_loses_the_focus_but_not_before_it_has_had_it() {
    let mut h = panel("panel-focus", |_| {});
    // Not focused yet, as when it's just opened.
    focus(&mut h, false);
    assert!(!h.state().closing);
    focus(&mut h, true);
    assert!(!h.state().closing);
    focus(&mut h, false);
    assert!(h.state().closing);
    assert_eq!(launched(&h), None);
}

#[test]
fn pinned_it_stays_open_when_another_window_is_clicked() {
    let mut h = panel("panel-pin", |_| {});
    assert!(!h.state().keep_open());
    click(&mut h, "Keep open");
    assert!(h.state().keep_open(), "remembered");
    focus(&mut h, true);
    focus(&mut h, false);
    assert!(!h.state().closing);
    // Its × still closes it.
    click(&mut h, "Close");
    assert!(h.state().closing);

    let mut h = panel("panel-unpin", |env| env.set_setting(options::CAPTURE_PANEL_KEEP_OPEN.name, 1));
    click(&mut h, "Keep open");
    assert!(!h.state().keep_open());
    focus(&mut h, true);
    focus(&mut h, false);
    assert!(h.state().closing);
}

/// Somewhere on the panel with nothing on it: in the footer, between the library's link and the
/// buttons on the right (the window is as high as its content).
fn empty(h: &Harness<CapturePanel>) -> Pos2 {
    let link = h.get_by_label_contains("Open library").rect();
    Pos2::new(WIDTH / 2.0, link.center().y)
}

/// Tells the window it has the focus, or hasn't, for one frame.
fn focus_once(h: &mut Harness<CapturePanel>, focused: bool) {
    h.input_mut().viewports.entry(ViewportId::ROOT).or_default().focused = Some(focused);
    h.step();
}

/// Clicks at `at` as a hand does, pressing and letting go in different frames (checked straight
/// after, as a move would be given up on a second later).
fn press_and_release(h: &mut Harness<CapturePanel>, at: Pos2) {
    h.hover_at(at);
    h.drag_at(at);
    h.step();
    h.drop_at(at);
    h.step();
}

/// Presses on an empty part of the panel and moves the mouse, still pressed.
fn start_moving(h: &mut Harness<CapturePanel>) {
    let empty = empty(h);
    h.hover_at(empty);
    h.drag_at(empty);
    h.step();
    h.hover_at(empty + Vec2::new(30.0, 0.0));
    h.step();
}

#[test]
fn clicking_it_does_not_move_it() {
    // A move takes the focus away on X11, which closed the panel at every click, even the pin's.
    let mut h = linux_panel("panel-click", |_| {});
    focus(&mut h, true);
    let pin = h.get_by_label("Keep open").rect().center();
    press_and_release(&mut h, pin);
    assert!(h.state().keep_open());
    assert_eq!(h.state().moving, Moving::No);
    let empty = empty(&h);
    press_and_release(&mut h, empty);
    assert_eq!(h.state().moving, Moving::No, "nor a click on an empty part of it");
}

#[test]
fn moving_it_does_not_close_it_while_the_desktop_has_the_focus() {
    let mut h = linux_panel("panel-move", |_| {});
    focus(&mut h, true);
    start_moving(&mut h);
    assert!(matches!(h.state().moving, Moving::Started(_)));
    // On X11 the desktop takes the focus while it moves the window, and the button's release
    // never comes.
    focus_once(&mut h, false);
    assert_eq!(h.state().moving, Moving::LostFocus);
    settle(&mut h);
    assert!(!h.state().closing);
    focus_once(&mut h, true);
    assert_eq!(h.state().moving, Moving::No);
    focus(&mut h, false);
    assert!(h.state().closing, "clicking elsewhere after still closes it");
}

#[test]
fn moved_on_windows_it_still_closes_when_another_window_is_clicked() {
    // Windows keeps the focus while it moves the window, and may not say when the button's let go.
    let mut h = panel("panel-move-windows", |_| {});
    focus(&mut h, true);
    start_moving(&mut h);
    assert!(matches!(h.state().moving, Moving::Started(_)));
    settle(&mut h);
    assert_eq!(h.state().moving, Moving::No);
    focus(&mut h, false);
    assert!(h.state().closing);
}

/// It asked for the focus in the last frame, or to be drawn again soon for it.
fn asks_for_the_focus(h: &Harness<CapturePanel>) -> bool {
    let output = &h.output().viewport_output[&ViewportId::ROOT];
    output.commands.iter().any(|c| matches!(c, ViewportCommand::Focus)) || output.repaint_delay <= Duration::from_millis(100)
}

#[test]
fn it_stops_asking_for_the_focus_that_never_comes() {
    // GNOME may keep it from taking the focus; asking again every frame kept drawing it for ever.
    // Straight from its first frames (`panel` settles for a while).
    let mut env = Env::sandbox(tests::sandbox_dir("panel-focus-never"));
    env.tray_app = false;
    let mut h = Harness::builder().with_size(Vec2::new(WIDTH, 800.0)).build_eframe(move |cc| CapturePanel::new(&cc.egui_ctx, env, None, Default::default()));
    focus_once(&mut h, false);
    assert!(asks_for_the_focus(&h), "it asks at first");
    let time = |h: &Harness<CapturePanel>| h.ctx.input(|i| i.time);
    while asks_for_the_focus(&h) && time(&h) < 10.0 {
        h.step();
    }
    assert!((2.0..3.0).contains(&time(&h)), "it stopped asking after a couple of seconds, at {}", time(&h));
    settle(&mut h);
    assert!(!asks_for_the_focus(&h), "for good");
    assert!(!h.state().closing);
    // Clicking it gives it the focus, so clicking elsewhere after closes it.
    focus(&mut h, true);
    assert!(!h.state().closing);
    focus(&mut h, false);
    assert!(h.state().closing);

    // And Esc reaches it once it's clicked.
    let mut h = linux_panel("panel-focus-never-esc", |_| {});
    focus(&mut h, false);
    settle(&mut h);
    focus(&mut h, true);
    h.key_press(Key::Escape);
    settle(&mut h);
    assert!(h.state().closing);
}

#[test]
fn only_windows_remembers_where_it_was_moved_to() {
    // Linux lets the desktop place it, so the place was written to the settings file for nothing,
    // as often as the window moved.
    for (mut h, remembered) in [(panel("panel-place", |_| {}), Some("300,200")), (linux_panel("panel-place-linux", |_| {}), None)] {
        focus(&mut h, true);
        start_moving(&mut h);
        h.input_mut().viewports.entry(ViewportId::ROOT).or_default().outer_rect = Some(Rect::from_min_size(Pos2::new(300.0, 200.0), Vec2::new(WIDTH, 240.0)));
        settle(&mut h);
        assert_eq!(h.state().env.text_setting(options::CAPTURE_PANEL_PLACE).as_deref(), remembered);
    }
}

#[test]
fn pinned_on_windows_it_captures_straight_away_and_stays() {
    let mut h = panel("panel-pin-capture", |env| env.set_setting(options::CAPTURE_PANEL_KEEP_OPEN.name, 1));
    click(&mut h, "Capture");
    assert_eq!(h.state().env.sandboxed().captures_started, ["--region"], "the tray app hides it while it captures");
    assert!(!h.state().closing);
    assert_eq!(launched(&h), None);
    // Opening the library or Settings leaves it open too.
    h.get_by_label_contains("Open library").click();
    settle(&mut h);
    click(&mut h, "Settings");
    assert!(!h.state().closing);
}

#[test]
fn pinned_on_linux_it_still_closes_to_capture() {
    // Nothing would bring it back after the capture, which it would be in.
    let mut h = linux_panel("panel-pin-linux", |env| env.set_setting(options::CAPTURE_PANEL_KEEP_OPEN.name, 1));
    click(&mut h, "Capture");
    assert_eq!(launched(&h), Some("--region"));
    assert!(h.state().closing);
    assert!(h.state().env.sandboxed().captures_started.is_empty());
}

/// macOS records what the Mac plays without choosing an output, so there's only the switch, and the
/// microphone's list is in its place under the switches.
#[cfg(target_os = "macos")]
#[test]
fn on_a_mac_the_computers_sound_is_only_a_switch() {
    let h = panel("panel-mac-sound", |env| {
        env.tray_app = false;
        env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
        env.set_setting(options::RECORD_MICROPHONE.name, 1);
        env.sandboxed().outputs = vec![mic("speakers", "Speakers")];
        env.sandboxed().microphones = vec![mic("built-in", "MacBook Air Microphone")];
        env.set_text_setting(options::RECORD_MICROPHONE_DEVICE, "built-in");
    });
    assert!(h.query_by_value("Default output").is_none() && h.query_by_value("Speakers").is_none(), "no output to choose");
    let microphone = h.get_by_value("MacBook Air Microphone").rect();
    assert!(microphone.left() > h.get_by_label("Frame rate").rect().right(), "under the switches: {microphone:?}");
    assert!(h.get_by_label("Record").rect().right() <= WIDTH - 14.0);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_long_device_name_does_not_push_the_button_off_the_panel() {
    let long = "Headphones (2- Arctis Nova Pro Wireless) via a rather long driver name";
    let h = panel("panel-long-output", |env| {
        env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
        env.set_setting(options::RECORD_MICROPHONE.name, 1);
        env.sandboxed().outputs = vec![mic("arctis", long)];
        env.sandboxed().microphones = vec![mic("motiv", "MOTIV Mix Virtual Input (Shure Virtual Audio)")];
        env.set_text_setting(options::RECORD_SOUND_DEVICE, "arctis");
        env.set_text_setting(options::RECORD_MICROPHONE_DEVICE, "motiv");
    });
    let record = h.get_by_label("Record").rect();
    assert!(record.right() <= WIDTH - 14.0, "the button is inside the panel: {record:?}");
    assert!(h.get_by_label("Close").rect().right() <= WIDTH, "and so is the ×");
    // Both are on the line under the switches, the output's under the options.
    let (output, microphone) = (h.get_by_value(long).rect(), h.get_by_value("MOTIV Mix Virtual Input (Shure Virtual Audio)").rect());
    assert!((output.top() - microphone.top()).abs() < 2.0 && output.right() < microphone.left(), "{output:?} {microphone:?}");
    assert!(output.top() > h.get_by_label("Frame rate").rect().bottom());
}

#[test]
fn is_as_high_as_its_content() {
    let mut h = panel("panel-height", |_| {});
    let image = h.state().height;
    assert!((150.0..400.0).contains(&image), "{image}");
    // Less to show on Linux, where there's no magnifier or hiding.
    let linux = linux_panel("panel-height-linux", |_| {});
    assert!(linux.state().height <= image);
    // Video fits the same, as the options beside the microphone chooser are as tall.
    click(&mut h, "Video");
    let video = h.state().height;
    toggle(&mut h, "Microphone");
    assert!((h.state().height - video).abs() < 40.0, "{video}");
}

/// On a real X server: what the desktop reads from the panel's window when it's shown.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs desktop services: run ci/desktop-test.sh"]
fn desktop_the_panel_stays_off_the_taskbar_and_on_top() {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, WindowClass};
    use x11rb::wrapper::ConnectionExt as _;
    let _server = super::desktop_tests::XServer::start(74);
    let (conn, screen) = x11rb::connect(None).unwrap();
    let root = conn.setup().roots[screen].root;
    // Made but not shown yet, as eframe has it when the panel starts.
    let window = conn.generate_id().unwrap();
    conn.create_window(0, window, root, 0, 0, 650, 240, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new()).unwrap();
    conn.sync().unwrap();
    super::capture_panel::keep_off_the_taskbar(window).unwrap();
    let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
    let state = conn.get_property(false, window, atom("_NET_WM_STATE"), AtomEnum::ATOM, 0, 16).unwrap().reply().unwrap();
    let state: Vec<u32> = state.value32().unwrap().collect();
    assert_eq!(state, ["_NET_WM_STATE_SKIP_TASKBAR", "_NET_WM_STATE_SKIP_PAGER", "_NET_WM_STATE_ABOVE"].map(atom));
}

/// Pixel snapshots (Linux only, like Settings').
#[cfg(target_os = "linux")]
mod snapshots {
    use super::*;
    use crate::gallery::theme::Appearance;

    fn rendered(name: &str, setup: impl FnOnce(&mut Env)) -> Harness<'static, CapturePanel> {
        let mut env = Env::sandbox(tests::sandbox_dir(name));
        env.tray_app = true;
        env.scroll_capture = true;
        setup(&mut env);
        let mut h = Harness::builder()
            .with_size(Vec2::new(WIDTH, 800.0))
            .with_pixels_per_point(1.0)
            .wgpu()
            .build_eframe(move |cc| CapturePanel::new(&cc.egui_ctx, env, None, Default::default()));
        settle(&mut h);
        // As high as the window would be.
        let height = h.state().height;
        h.set_size(Vec2::new(WIDTH, height));
        settle(&mut h);
        h
    }

    fn snapshot(h: &mut Harness<CapturePanel>, name: &str) {
        h.remove_cursor();
        settle(h);
        h.snapshot(name);
    }

    #[test]
    fn the_image_tab() {
        let _gpu = tests::gpu();
        let mut h = rendered("snap-panel-image", |_| {});
        snapshot(&mut h, "capture_panel_image");
    }

    /// Linux on X11, with a scrolling capture chosen.
    #[test]
    fn scrolling_on_x11() {
        let _gpu = tests::gpu();
        let mut h = rendered("snap-panel-scrolling", |env| {
            env.tray_app = false;
            env.scroll_capture = true;
            env.set_setting(options::CAPTURE_PANEL_IMAGE.name, 3);
        });
        snapshot(&mut h, "capture_panel_scrolling_x11");
    }

    #[test]
    fn the_video_tab() {
        let _gpu = tests::gpu();
        let mut h = rendered("snap-panel-video", |env| {
            env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
            env.set_setting(options::RECORD_MICROPHONE.name, 1);
            env.sandboxed().microphones = vec![mic("usb-1", "USB Microphone")];
            // A long name, cut short.
            env.sandboxed().outputs = vec![mic("arctis", "Headphones (2- Arctis Nova Pro Wireless)")];
            env.set_text_setting(options::RECORD_SOUND_DEVICE, "arctis");
            env.set_setting(options::RECORD_CAMERA.name, 1);
            env.sandboxed().cameras = vec![mic("/dev/video0", "Integrated Camera: Integrated C")];
            env.set_text_setting(options::RECORD_CAMERA_DEVICE, "/dev/video0");
        });
        snapshot(&mut h, "capture_panel_video");
    }

    #[test]
    fn light_with_a_gif() {
        let _gpu = tests::gpu();
        let mut h = rendered("snap-panel-light", |env| {
            env.set_setting(Appearance::SETTING, Appearance::Light.to_setting());
            env.set_setting(options::CAPTURE_PANEL_TAB.name, 1);
            env.set_setting(options::RECORD_GIF.name, 1);
            env.set_setting("ShortcutRegion", 0);
            env.set_setting("ShortcutRecord", 0x52 | (1 | 2) << 16);
        });
        snapshot(&mut h, "capture_panel_light");
    }
}
