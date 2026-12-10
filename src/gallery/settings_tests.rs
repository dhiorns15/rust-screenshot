//! The Settings window driven headlessly (egui_kittest), with sandboxed settings and a pretend
//! tray app, plus pixel snapshots of its sections on Linux.

use std::path::Path;
use std::time::Duration;

use eframe::egui::Vec2;
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;

use super::describer::Event;
use super::env::{Env, SoundDeviceLists, TrayRequest};
use super::platform::{gnome_keys, SoundDevice};
use super::settings_window::{Section, SettingsApp};
use super::theme::Appearance;
use super::{tests, Dock};
use crate::crash;
use crate::describe::{Model, Provider};
use crate::options;
use crate::push::{self, Destination, Kind};
use crate::shortcuts::{self, Action};

pub const SIZE: Vec2 = Vec2::new(800.0, 580.0);

/// The window with all sections (as on Windows), after `setup` has prepared the sandbox.
pub fn settings(name: &str, setup: impl FnOnce(&mut Env)) -> Harness<'static, SettingsApp> {
    let mut env = Env::sandbox(tests::sandbox_dir(name));
    env.tray_app = true;
    setup(&mut env);
    let mut h = Harness::builder().with_size(SIZE).build_eframe(move |cc| SettingsApp::new(&cc.egui_ctx, env));
    settle(&mut h);
    h
}

pub fn settle(h: &mut Harness<SettingsApp>) {
    for _ in 0..4 {
        h.step();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn open(h: &mut Harness<SettingsApp>, section: Section) {
    h.get_by_label_contains(section.title()).click();
    settle(h);
    assert_eq!(h.state().section, section);
}

fn click(h: &mut Harness<SettingsApp>, label: &str) {
    h.get_by_label(label).click();
    settle(h);
}

/// Flips the switch named `label` (the row's text has the same name).
fn toggle(h: &mut Harness<SettingsApp>, label: &str) {
    h.get_by_role_and_label(eframe::egui::accesskit::Role::CheckBox, label).click();
    settle(h);
}

fn is_on(h: &Harness<SettingsApp>, label: &str) -> bool {
    h.get_by_role_and_label(eframe::egui::accesskit::Role::CheckBox, label).accesskit_node().toggled() == Some(eframe::egui::accesskit::Toggled::True)
}

fn requests(h: &Harness<SettingsApp>) -> Vec<TrayRequest> {
    h.state().env.sandboxed().requests.clone()
}

#[test]
fn shows_every_section_but_the_tray_apps_options_only_where_there_is_one() {
    let h = settings("settings-sections", |_| {});
    assert_eq!(h.state().sections().len(), 9);
    let h = settings("settings-sections-linux", |env| env.tray_app = false);
    assert_eq!(h.state().sections().len(), 9, "Linux has shortcuts of its own");
    assert!(h.query_by_label("Start with Windows").is_none(), "only the theme in General");
}

#[test]
fn linux_capture_settings_are_saving_and_the_editor() {
    let mut h = settings("settings-capture-linux", |env| env.tray_app = false);
    open(&mut h, Section::Capture);
    assert!(is_on(&h, "Save screenshots to the folder"));
    assert!(!is_on(&h, "Open the editor after capture"));
    assert!(h.query_by_label("Hide RSnip while capturing").is_none());
    // macOS's picker has a magnifier, Linux's none.
    assert_eq!(h.query_by_role_and_label(eframe::egui::accesskit::Role::CheckBox, "Show the magnifier").is_some(), super::platform::MAGNIFIER);
    if super::platform::MAGNIFIER {
        assert!(is_on(&h, "Show the magnifier"), "on by default");
        toggle(&mut h, "Show the magnifier");
        assert_eq!(h.state().env.setting(options::SHOW_MAGNIFIER.name), Some(0));
    }
}

#[test]
fn switches_save_the_option_and_tell_the_tray_app() {
    let mut h = settings("settings-switches", |_| {});
    assert!(is_on(&h, "Show notifications"), "on by default");
    toggle(&mut h, "Show notifications");
    assert!(!is_on(&h, "Show notifications"));
    assert_eq!(h.state().env.setting(options::NOTIFY.name), Some(0));
    assert_eq!(requests(&h), [TrayRequest::SettingsChanged]);

    toggle(&mut h, "Start with Windows");
    assert!(h.state().env.sandboxed().start_with_windows);

    open(&mut h, Section::Capture);
    toggle(&mut h, "Open the editor after capture");
    assert_eq!(h.state().env.setting(options::OPEN_EDITOR.name), Some(1));
    assert!(is_on(&h, "Show the magnifier"), "on by default");
    toggle(&mut h, "Show the magnifier");
    assert_eq!(h.state().env.setting(options::SHOW_MAGNIFIER.name), Some(0));
    assert!(is_on(&h, "Hide RSnip while capturing"), "on by default");
    toggle(&mut h, "Hide RSnip while capturing");
    assert_eq!(h.state().env.setting(options::HIDE_WHILE_CAPTURING.name), Some(0));
}

#[test]
fn linux_keeps_rsnip_in_the_background_and_starts_it_at_sign_in() {
    let mut h = settings("settings-background", |env| env.tray_app = false);
    assert!(is_on(&h, "Keep RSnip in the background"), "on by default");
    assert!(h.query_by_label_contains("The icon isn't showing").is_none(), "the sandbox's icon is running");
    toggle(&mut h, "Start when you sign in");
    assert!(h.state().env.sandboxed().start_with_windows);

    toggle(&mut h, "Keep RSnip in the background");
    assert_eq!(h.state().env.setting(options::RUN_IN_BACKGROUND.name), Some(0));
    assert_eq!(requests(&h), [TrayRequest::Quit]);
    assert!(h.get_by_role_and_label(eframe::egui::accesskit::Role::CheckBox, "Start when you sign in").accesskit_node().is_disabled());
    toggle(&mut h, "Keep RSnip in the background");
    assert_eq!(h.state().env.sandboxed().trays_started, 1);

    h.state().env.sandboxed().tray_running = false;
    settle(&mut h);
    assert!(h.query_by_label_contains("The icon isn't showing").is_some());
}

#[test]
fn theme_choice_is_saved_and_shown_at_once() {
    let mut h = settings("settings-theme", |_| {});
    click(&mut h, "Light");
    assert_eq!(h.state().env.setting(Appearance::SETTING), Some(Appearance::Light.to_setting()));
    assert_eq!(h.ctx.theme(), eframe::egui::Theme::Light);
    click(&mut h, "Dark");
    assert_eq!(h.ctx.theme(), eframe::egui::Theme::Dark);
}

#[test]
fn shortcuts_are_changed_by_the_tray_app_and_cleared_here() {
    let mut h = settings("settings-shortcuts", |_| {});
    open(&mut h, Section::Shortcuts);
    // One Change button per action, in order.
    h.get_all_by_label("Change").nth(Action::Record.index()).unwrap().click();
    settle(&mut h);
    assert_eq!(requests(&h), [TrayRequest::RecordShortcut(Action::Record)]);

    // Region has Print Screen by default; clearing it stores every action, so it stays cleared.
    h.get_all_by_label("Clear").next().unwrap().click();
    settle(&mut h);
    let table = shortcuts::load(|name| h.state().env.setting(name));
    assert_eq!(table, [0; shortcuts::COUNT]);
    assert_eq!(requests(&h).last(), Some(&TrayRequest::SettingsChanged));
}

#[test]
fn shortcut_problems_are_flagged() {
    let mut h = settings("settings-shortcut-problems", |env| {
        env.set_setting(Action::Region.setting(), shortcuts::PRINT_SCREEN);
        env.set_setting(Action::Full.setting(), shortcuts::PRINT_SCREEN);
        let mut sandbox = env.sandboxed();
        sandbox.snipping_key = true;
        sandbox.tray_running = false;
    });
    open(&mut h, Section::Shortcuts);
    assert!(h.query_by_label_contains("is set for both").is_some(), "the conflict");
    assert!(h.query_by_label_contains("Windows also opens its own screen capture").is_some());
    assert!(h.query_by_label_contains("RSnip isn't running").is_some());
    assert!(h.get_all_by_label("Change").all(|b| b.accesskit_node().is_disabled()), "nothing can record a key");
    h.get_by_label_contains("Start RSnip").click();
    settle(&mut h);
    assert_eq!(h.state().env.sandboxed().trays_started, 1);
}

#[test]
fn recording_format_and_library_position() {
    let mut h = settings("settings-format", |_| {});
    open(&mut h, Section::Recording);
    click(&mut h, "GIF");
    assert_eq!(h.state().env.setting(options::RECORD_GIF.name), Some(1));

    open(&mut h, Section::Library);
    click(&mut h, "Bottom");
    assert_eq!(h.state().env.setting(Dock::SETTING), Some(Dock::Bottom.to_setting()));
    toggle(&mut h, "Drop shadow");
    assert_eq!(h.state().env.setting("ExportShadow"), Some(1));
    assert!(is_on(&h, "Read text in screenshots for search"), "on by default");
    toggle(&mut h, "Read text in screenshots for search");
    assert_eq!(h.state().env.setting(super::search::SETTING), Some(0));
}

#[test]
fn a_watermark_is_text_or_a_picture_with_a_preview() {
    let mut h = settings("settings-watermark", |_| {});
    // Tall enough to show the whole card without scrolling.
    h.set_size(Vec2::new(SIZE.x, 1400.0));
    open(&mut h, Section::Library);
    assert!(h.query_by_label("Watermark preview").is_none(), "none to start with");
    click(&mut h, "Text");
    assert_eq!(h.state().env.setting("WatermarkKind"), Some(1));
    assert!(h.query_by_label("Type the text to put on").is_some());
    click(&mut h, "Watermark text");
    h.get_by_label("Watermark text").type_text("© RSnip");
    settle(&mut h);
    assert_eq!(h.state().env.text_setting("WatermarkText").as_deref(), Some("© RSnip"));
    assert!(h.query_by_label("Watermark preview").is_some());
    click(&mut h, "Top left");
    assert_eq!(h.state().env.setting("WatermarkCorner"), Some(0));
    assert!(h.query_by_label("Watermark opacity").is_some() && h.query_by_label("Watermark size").is_some());

    // A picture that isn't there: nothing is added, and Settings says so.
    click(&mut h, "Picture");
    assert!(h.query_by_label("Choose a picture to put on").is_some());
    let gone = h.state().env.dir.join("logo.png");
    h.state().env.sandboxed().picked_file = Some(gone.clone());
    click(&mut h, "Choose…");
    settle(&mut h);
    assert_eq!(h.state().env.text_setting("WatermarkImage"), Some(gone.to_string_lossy().into_owned()));
    assert!(h.query_by_label("logo.png isn't there any more, so no watermark is added").is_some());
    image::RgbaImage::from_pixel(40, 20, image::Rgba([255, 0, 0, 255])).save(&gone).unwrap();
    settle(&mut h);
    assert!(h.query_by_label_contains("no watermark is added").is_none(), "seen once it's there");

    click(&mut h, "None");
    assert_eq!(h.state().env.setting("WatermarkKind"), Some(0));
    assert!(h.query_by_label("Watermark preview").is_none());
    assert_eq!(h.state().env.text_setting("WatermarkText").as_deref(), Some("© RSnip"), "kept for next time");
}

#[test]
fn frame_rate_and_codec_are_for_mp4s_and_h265_needs_an_encoder() {
    let mut h = settings("settings-video", |_| {});
    open(&mut h, Section::Recording);
    click(&mut h, "60");
    assert_eq!(h.state().env.setting(options::RECORD_FPS.name), Some(60));
    assert!(h.get_by_label("H.265").accesskit_node().is_disabled(), "no encoder in the sandbox");

    let mut h = settings("settings-video-hevc", |env| env.sandboxed().hevc = true);
    open(&mut h, Section::Recording);
    click(&mut h, "H.265");
    assert_eq!(h.state().env.setting(options::RECORD_HEVC.name), Some(1));
    click(&mut h, "GIF");
    assert!(h.get_by_label("60").accesskit_node().is_disabled(), "GIFs have their own frame rate");
}

#[test]
fn recording_has_a_sound_card_with_the_computer_and_a_microphone() {
    let mut h = settings("settings-sound", |_| {});
    open(&mut h, Section::Recording);
    assert!(is_on(&h, "Computer sound"), "on by default");
    assert!(h.query_by_label_contains(if cfg!(target_os = "macos") { "What the Mac plays" } else { "What the computer plays" }).is_some());
    assert!(!is_on(&h, "Microphone"), "off by default");
    assert!(h.query_by_value("Default microphone").is_none(), "no list until the microphone is on");

    toggle(&mut h, "Computer sound");
    assert_eq!(h.state().env.setting(options::RECORD_SOUND.name), Some(0));
    toggle(&mut h, "Microphone");
    assert_eq!(h.state().env.setting(options::RECORD_MICROPHONE.name), Some(1));
    assert!(h.query_by_value("Default microphone").is_some());
    assert_eq!(requests(&h), [TrayRequest::SettingsChanged; 2]);
}

#[test]
fn recording_can_show_the_camera_and_which_one() {
    let mut h = settings("settings-camera", |env| env.sandboxed().cameras = vec![SoundDevice { id: "usb-cam".into(), name: "USB Camera".into() }]);
    open(&mut h, Section::Recording);
    assert!(!is_on(&h, "Camera"), "off by default");
    assert!(h.query_by_value("First camera").is_none(), "no list until it's on");
    h.get_by_role_and_label(eframe::egui::accesskit::Role::CheckBox, "Camera").scroll_to_me();
    settle(&mut h);
    toggle(&mut h, "Camera");
    assert_eq!(h.state().env.setting(options::RECORD_CAMERA.name), Some(1));
    h.get_by_value("First camera").scroll_to_me();
    settle(&mut h);
    h.get_by_value("First camera").click();
    settle(&mut h);
    click(&mut h, "USB Camera");
    assert_eq!(h.state().env.text_setting(options::RECORD_CAMERA_DEVICE).as_deref(), Some("usb-cam"));
    assert_eq!(requests(&h), [TrayRequest::SettingsChanged; 2]);
    // A GIF has it too: it's on the screen, not in the video.
    h.get_by_label("GIF").scroll_to_me();
    settle(&mut h);
    click(&mut h, "GIF");
    assert!(!h.get_by_role_and_label(eframe::egui::accesskit::Role::CheckBox, "Camera").accesskit_node().is_disabled());
}

#[test]
fn the_microphone_list_has_those_connected_and_keeps_one_that_is_gone() {
    let mics = ["USB Microphone", "Laptop array"].map(|name| SoundDevice { id: name.to_lowercase(), name: name.into() });
    let mut h = settings("settings-microphones", |env| {
        env.sandboxed().microphones = mics.to_vec();
        env.set_setting(options::RECORD_MICROPHONE.name, 1);
    });
    open(&mut h, Section::Recording);
    h.get_by_value("Default microphone").click();
    settle(&mut h);
    assert!(h.query_by_label("USB Microphone").is_some() && h.query_by_label("Laptop array").is_some());
    click(&mut h, "USB Microphone");
    assert_eq!(h.state().env.text_setting(options::RECORD_MICROPHONE_DEVICE).as_deref(), Some("usb microphone"));
    assert_eq!(requests(&h), [TrayRequest::SettingsChanged]);

    let mut h = settings("settings-microphone-gone", |env| {
        env.set_setting(options::RECORD_MICROPHONE.name, 1);
        env.set_text_setting(options::RECORD_MICROPHONE_DEVICE, "unplugged");
    });
    open(&mut h, Section::Recording);
    assert!(h.query_by_value("unplugged (not connected)").is_some());
}

#[test]
fn sound_devices_are_looked_for_in_the_background_and_again_when_a_list_opens() {
    let mut h = settings("settings-devices-looking", |env| {
        env.sandboxed().hold_sound_devices = true;
        env.set_setting(options::RECORD_MICROPHONE.name, 1);
    });
    open(&mut h, Section::Recording);
    // A slow sound server doesn't hold up the window, which says it's looking meanwhile. A Mac has
    // no outputs to choose from.
    #[cfg(not(target_os = "macos"))]
    let lists = ["Looking for outputs…", "Looking for microphones…"];
    #[cfg(target_os = "macos")]
    let lists = ["Looking for microphones…"];
    for looking in lists {
        assert!(h.get_by_value(looking).accesskit_node().is_disabled(), "{looking}");
    }
    assert_eq!(h.state().env.sandboxed().sound_device_lookups.len(), 1, "one look for both lists");
    let device = |name: &str| SoundDevice { id: name.to_lowercase(), name: name.into() };
    let answer = |h: &mut Harness<SettingsApp>, lookup: usize, microphones: Vec<SoundDevice>| {
        let lists = SoundDeviceLists { outputs: vec![device("Speakers")], microphones, cameras: Vec::new() };
        h.state().env.sandboxed().sound_device_lookups[lookup].send(lists).unwrap();
        settle(h);
    };
    answer(&mut h, 0, vec![device("USB Microphone")]);
    assert!(h.query_by_value("Looking for microphones…").is_none() && h.query_by_value("Default microphone").is_some());
    assert_eq!(h.state().env.sandboxed().sound_device_lookups.len(), 1, "found, so not looked for again");

    // Opening a list looks again, and one plugged in since shows when that answers.
    h.get_by_value("Default microphone").click();
    settle(&mut h);
    assert!(h.query_by_label("USB Microphone").is_some());
    assert_eq!(h.state().env.sandboxed().sound_device_lookups.len(), 2);
    answer(&mut h, 1, vec![device("USB Microphone"), device("Headset")]);
    click(&mut h, "Headset");
    assert_eq!(h.state().env.text_setting(options::RECORD_MICROPHONE_DEVICE).as_deref(), Some("headset"));
}

/// macOS records what the Mac plays, whichever output it plays to: there's only the switch.
#[cfg(target_os = "macos")]
#[test]
fn the_macs_sound_is_only_switched_on_or_off() {
    let mut h = settings("settings-mac-sound", |env| env.sandboxed().outputs = vec![SoundDevice { id: "speakers".into(), name: "Speakers".into() }]);
    open(&mut h, Section::Recording);
    assert!(is_on(&h, "Computer sound"));
    assert!(h.query_by_label_contains("What the Mac plays").is_some());
    assert!(h.query_by_value("Default output").is_none() && h.query_by_value("Looking for outputs…").is_none(), "no output to choose");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn the_computers_sound_can_come_from_a_chosen_output() {
    let outputs = ["Sonar - Media", "Headphones (Arctis Nova Pro Wireless)"].map(|name| SoundDevice { id: name.to_lowercase(), name: name.into() });
    let mut h = settings("settings-outputs", |env| env.sandboxed().outputs = outputs.to_vec());
    open(&mut h, Section::Recording);
    // Computer sound is on from the start, so its list shows.
    h.get_by_value("Default output").click();
    settle(&mut h);
    click(&mut h, "Headphones (Arctis Nova Pro Wireless)");
    assert_eq!(h.state().env.text_setting(options::RECORD_SOUND_DEVICE).as_deref(), Some("headphones (arctis nova pro wireless)"));
    assert_eq!(requests(&h), [TrayRequest::SettingsChanged]);
    assert!(h.query_by_value("Default microphone").is_none(), "the microphone is off");

    let mut h = settings("settings-sound-off", |env| env.set_setting(options::RECORD_SOUND.name, 0));
    open(&mut h, Section::Recording);
    assert!(h.query_by_value("Default output").is_none(), "no list without the switch");
}

#[test]
fn gifs_have_no_sound() {
    let mut h = settings("settings-sound-gif", |env| env.set_setting(options::RECORD_MICROPHONE.name, 1));
    open(&mut h, Section::Recording);
    assert!(h.query_by_label("GIFs have no sound").is_none());
    click(&mut h, "GIF");
    assert!(h.query_by_label("GIFs have no sound").is_some());
    for label in ["Computer sound", "Microphone"] {
        assert!(h.get_by_role_and_label(eframe::egui::accesskit::Role::CheckBox, label).accesskit_node().is_disabled(), "{label}");
    }
    click(&mut h, "MP4");
    assert!(!h.get_by_role_and_label(eframe::egui::accesskit::Role::CheckBox, "Microphone").accesskit_node().is_disabled());
}

#[test]
fn linux_recording_says_whats_missing_and_offers_hiding_the_library() {
    let mut h = settings("settings-recording-linux", |env| env.tray_app = false);
    open(&mut h, Section::Recording);
    // Below the camera's card.
    h.get_by_role_and_label(eframe::egui::accesskit::Role::CheckBox, "Hide the library while recording").scroll_to_me();
    settle(&mut h);
    toggle(&mut h, "Hide the library while recording");
    assert_eq!(h.state().env.setting(options::HIDE_WHILE_CAPTURING.name), Some(0));
    assert!(h.query_by_label_contains("Recording needs").is_none(), "nothing missing in the sandbox");
    // How to record with a key, below the window's fold, past the camera's card.
    h.get_by_label("Recordings stop after 30 minutes.").scroll_to_me();
    settle(&mut h);
    h.query_all_by_label("Shortcuts").find(|n| n.accesskit_node().role() != eframe::egui::accesskit::Role::Button).expect("the link to Shortcuts").click();
    settle(&mut h);
    assert_eq!(h.state().section, Section::Shortcuts);

    let problem = "Recording needs GStreamer's tools".to_string();
    let mut h = settings("settings-recording-linux-missing", |env| env.sandboxed().recording_problem = Some(problem));
    open(&mut h, Section::Recording);
    assert!(h.query_by_label_contains("Recording needs GStreamer's tools").is_some());
}

#[test]
fn checks_for_updates_and_offers_the_new_version() {
    let mut h = settings("settings-updates", |_| {});
    open(&mut h, Section::Updates);
    click(&mut h, "Check now");
    assert!(h.query_by_label_contains("You have the latest version").is_some());

    let release = crate::update::Release { version: crate::update::Version::new(99, 0, 0), page: "https://example.com".into(), installer: None, deb: None, rpm: None, #[cfg(target_os = "macos")] app: None };
    h.state().env.sandboxed().latest = Some(release);
    click(&mut h, "Check now");
    assert!(h.query_by_label_contains("RSnip 99.0.0 is available").is_some());
    assert!(h.query_by_label("Download").is_some(), "not installed, so it links to the download");
}

#[test]
fn release_candidates_are_opt_in() {
    let mut h = settings("settings-release-candidates", |_| {});
    open(&mut h, Section::Updates);
    assert!(!is_on(&h, "Get release candidates"));
    toggle(&mut h, "Get release candidates");
    assert!(options::RELEASE_CANDIDATES.read(|n| h.state().env.setting(n)));
}

#[test]
fn installs_an_update_and_restarts_into_it() {
    let mut h = settings("settings-install", |env| env.sandboxed().can_install = true);
    open(&mut h, Section::Updates);
    let release = crate::update::Release { version: crate::update::Version::new(99, 0, 0), page: "https://example.com".into(), installer: None, deb: None, rpm: None, #[cfg(target_os = "macos")] app: None };
    h.state().env.sandboxed().latest = Some(release);
    click(&mut h, "Check now");
    click(&mut h, "Install");
    assert_eq!(requests(&h), [TrayRequest::InstallUpdate]);
    if cfg!(windows) {
        // The tray app installs it and restarts RSnip.
        assert!(h.query_by_label_contains("Installing; RSnip will restart.").is_some());
    } else {
        // Linux: installed by the package manager, then the library restarts into it.
        assert!(h.query_by_label_contains("Installed. Restart RSnip").is_some());
        click(&mut h, "Restart RSnip");
        assert_eq!(h.state().env.sandboxed().restarts, 1);
    }
}

#[test]
fn brings_the_background_icon_back_after_installing_an_update() {
    let release = crate::update::Release { version: crate::update::Version::new(99, 0, 0), page: "https://example.com".into(), installer: None, deb: None, rpm: None, #[cfg(target_os = "macos")] app: None };
    let mut h = settings("settings-install-tray", |env| {
        env.tray_app = cfg!(windows);
        env.sandboxed().can_install = true;
        env.sandboxed().latest = Some(release);
    });
    open(&mut h, Section::Updates);
    click(&mut h, "Check now");
    // Installing the package stops the old icon; until it has gone, it isn't started again.
    click(&mut h, "Install");
    assert_eq!(h.state().env.sandboxed().trays_started, 0);
    h.state().env.sandboxed().tray_running = false;
    settle(&mut h);
    settle(&mut h);
    // On Windows the installer restarts the tray app.
    assert_eq!(h.state().env.sandboxed().trays_started, usize::from(cfg!(not(windows))), "once");
}

#[test]
fn another_launch_switches_the_open_window_to_its_section() {
    let release = crate::update::Release { version: crate::update::Version::new(99, 0, 0), page: "https://example.com".into(), installer: None, deb: None, rpm: None, #[cfg(target_os = "macos")] app: None };
    let mut h = settings("settings-requests", |env| env.sandboxed().latest = Some(release));
    let request_file = h.state().env.settings_request_file.clone();
    let ask = |h: &mut Harness<SettingsApp>, request: &str| {
        std::fs::write(&request_file, request).unwrap();
        settle(h);
        assert!(!request_file.exists(), "{request:?} was read");
        h.state().section
    };
    assert_eq!(ask(&mut h, "--recording"), Section::Recording);
    // Plain `--settings` brings it to the front where it is.
    assert_eq!(ask(&mut h, ""), Section::Recording);
    assert_eq!(ask(&mut h, "--system-info"), Section::SystemInfo);
    // The library's "is available" link: Updates, checking for one.
    assert_eq!(ask(&mut h, "--updates\n"), Section::Updates);
    assert!(h.query_by_label_contains("RSnip 99.0.0 is available").is_some());
}

#[test]
fn launches_ask_for_a_section_with_their_flags() {
    let asked = |args: &[&str]| super::settings_window::asked(args.iter().map(|a| a.to_string()));
    assert_eq!(asked(&["rsnip", "--settings"]), "");
    assert_eq!(asked(&["rsnip", "--settings", "--updates"]), "--updates");
    assert_eq!(asked(&["rsnip", "--settings", "--recording"]), "--recording");
    assert_eq!(asked(&["rsnip", "--settings", "--updates", "--system-info"]), "--system-info", "System info first, as before");
}

#[test]
fn chooses_where_screenshots_and_recordings_are_saved() {
    let dir = tests::sandbox_dir("settings-folder");
    let elsewhere = dir.join("Elsewhere");
    let picked = elsewhere.clone();
    let mut env = Env::sandbox(dir);
    env.tray_app = true;
    env.sandboxed().picked_folder = Some(picked);
    let mut h = Harness::builder().with_size(SIZE).build_eframe(move |cc| SettingsApp::new(&cc.egui_ctx, env));
    settle(&mut h);
    open(&mut h, Section::Library);
    assert!(h.query_by_label("~").is_some(), "the sandbox's home, the library's folder");
    click(&mut h, "Change…");
    settle(&mut h);
    assert_eq!(h.state().env.text_setting(options::SAVE_FOLDER), Some(elsewhere.to_string_lossy().into_owned()));
    assert_eq!(h.state().env.dir, elsewhere, "the library follows");
    assert!(h.query_by_label(&format!("~{}Elsewhere", std::path::MAIN_SEPARATOR)).is_some());
    assert!(requests(&h).contains(&TrayRequest::SettingsChanged), "the tray app saves there from now on");
    click(&mut h, "Open");
    assert_eq!(h.state().env.sandboxed().opened, std::slice::from_ref(&elsewhere));

    // Cancelling the chooser changes nothing.
    h.state().env.sandboxed().picked_folder = None;
    click(&mut h, "Change…");
    settle(&mut h);
    assert_eq!(h.state().env.dir, elsewhere);

    // The home folder (for the ~) comes with the facts about the machine, which on Linux means
    // running fc-match: read once when the window opens, not again every frame.
    settle(&mut h);
    assert_eq!(h.state().env.sandboxed().host_reads, 1);
}

#[test]
fn offers_to_move_whats_in_the_previous_folder() {
    let dir = tests::sandbox_dir("settings-move");
    let elsewhere = dir.join("Elsewhere");
    std::fs::create_dir_all(dir.join(".rsnip")).unwrap();
    // With a photo of the user's own in the folder, which isn't RSnip's to move.
    for (file, data) in [("Screenshot a.png", "png"), ("Recording b.mp4", "mp4"), ("notes.txt", "notes"), ("holiday.jpg", "photo"), (".rsnip/Screenshot a.png.json", "edits"), (".rsnip/Screenshot a.png.meta.json", "search")] {
        std::fs::write(dir.join(file), data).unwrap();
    }
    // The new folder has a Recording b.mp4 of its own.
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("Recording b.mp4"), "theirs").unwrap();
    let mut env = Env::sandbox(dir.clone());
    env.tray_app = true;
    env.sandboxed().picked_folder = Some(elsewhere.clone());
    let mut h = Harness::builder().with_size(SIZE).build_eframe(move |cc| SettingsApp::new(&cc.egui_ctx, env));
    settle(&mut h);
    open(&mut h, Section::Library);
    assert!(h.query_by_label("Move them here").is_none(), "nothing to move before the folder changes");

    click(&mut h, "Change…");
    settle(&mut h);
    assert!(h.query_by_label_contains("2 screenshots and recordings are still in ~").is_some(), "not notes.txt, nor the photo");
    click(&mut h, "Move them here");
    settle(&mut h);
    assert!(h.query_by_label_contains("Moved 1 screenshot or recording; 1 stayed").is_some());
    assert_eq!(std::fs::read_to_string(elsewhere.join("Screenshot a.png")).unwrap(), "png");
    assert_eq!(std::fs::read_to_string(elsewhere.join(".rsnip/Screenshot a.png.json")).unwrap(), "edits", "with its edits");
    assert_eq!(std::fs::read_to_string(elsewhere.join(".rsnip/Screenshot a.png.meta.json")).unwrap(), "search", "and search data");
    assert_eq!(std::fs::read_to_string(elsewhere.join("Recording b.mp4")).unwrap(), "theirs", "a name that's taken isn't replaced");
    assert!(dir.join("Recording b.mp4").exists() && dir.join("notes.txt").exists() && !dir.join("Screenshot a.png").exists());
    assert!(dir.join("holiday.jpg").exists() && !elsewhere.join("holiday.jpg").exists(), "the photo is left where it was");

    // What stayed is still offered, until it's left there.
    assert!(h.query_by_label_contains("1 screenshot or recording is still in ~").is_some());
    click(&mut h, "Leave them");
    settle(&mut h);
    assert!(h.query_by_label("Move them here").is_none());
    assert!(dir.join("Recording b.mp4").exists());
}

#[test]
fn brings_in_the_desktops_screenshots_when_theyre_elsewhere() {
    let title = if cfg!(target_os = "macos") { "Bring in macOS's screenshots and recordings" } else { "Bring in the desktop's screenshots" };
    let mut h = settings("settings-bring-in", |_| {});
    open(&mut h, Section::Library);
    assert!(h.query_by_label(title).is_none(), "screenshots don't come from the desktop's tool here");

    let mut h = settings("settings-bring-in-linux", |env| {
        let desktop = env.dir.join("Pictures").join("Screenshots");
        env.sandboxed().desktop_screenshots = Some(desktop);
    });
    open(&mut h, Section::Library);
    if cfg!(target_os = "macos") {
        // It moves files off the Desktop, so only once asked to.
        assert!(!is_on(&h, title), "off unless turned on");
        toggle(&mut h, title);
    }
    assert!(is_on(&h, title), "on unless turned off");
    assert!(h.query_by_label_contains("from ~").is_some(), "says where from");
    if cfg!(target_os = "macos") {
        assert!(h.query_by_label_contains("only the screenshots and screen recordings macOS made").is_some(), "says what's moved");
    }
    toggle(&mut h, title);
    assert!(!is_on(&h, title));
    assert_eq!(h.state().env.setting(options::BRING_IN_SCREENSHOTS.name), Some(0));
    toggle(&mut h, title);
    assert!(h.state().env.setting(options::BRING_IN_SINCE).is_some(), "what's taken from now on");
    assert!(requests(&h).contains(&TrayRequest::SettingsChanged));
}

#[test]
fn clean_up_is_off_until_asked_for_and_says_how_many_are_old_and_when_it_last_ran() {
    let title = format!("Move old screenshots and recordings to the {}", super::platform::RECYCLE_BIN);
    let mut h = settings("settings-clean-up", |env| {
        let now = std::time::SystemTime::now();
        // With an old photo of the user's own, which is never counted.
        for (name, days) in [("Screenshot a.png", 40), ("Screenshot b.png", 35), ("Recording c.mp4", 10), ("Screenshot d.png", 1), ("holiday.jpg", 400)] {
            std::fs::write(env.dir.join(name), b"data").unwrap();
            std::fs::File::options().write(true).open(env.dir.join(name)).unwrap().set_modified(now - Duration::from_secs(days * 86_400)).unwrap();
        }
    });
    open(&mut h, Section::Library);
    assert!(!is_on(&h, &title), "off by default");
    assert!(h.query_by_label_contains("Moved ").is_none(), "hasn't run");
    assert!(h.query_by_label("2 are older than 30 days").is_some(), "30 days unless chosen; not the photo");
    h.get_by_label("7 days").scroll_to_me();
    settle(&mut h);
    click(&mut h, "7 days");
    assert_eq!(h.state().env.setting(options::CLEAN_UP_DAYS.name), Some(7));
    assert!(h.query_by_label("3 are older than 7 days").is_some());
    click(&mut h, "365 days");
    assert!(h.query_by_label("Nothing is older than 365 days").is_some());
    toggle(&mut h, &title);
    assert!(is_on(&h, &title));
    assert_eq!(h.state().env.setting(options::CLEAN_UP.name), Some(1));
    assert!(std::fs::exists(h.state().env.dir.join("Screenshot a.png")).unwrap(), "Settings only counts");

    // What an automatic destination hasn't received yet doesn't count.
    let auto = Destination { auto: true, auto_since: Some(1), ..Destination::new(Kind::Immich { server: "https://photos.example.com".into() }) };
    push::save(&h.state().env, &[auto]);
    click(&mut h, "30 days");
    h.get_by_label("Nothing is older than 30 days");

    let two_hours_ago = crate::push::history::now() - 2 * 3600;
    h.state().env.set_text_setting(options::CLEAN_UP_LAST, &format!("{two_hours_ago} 12"));
    settle(&mut h);
    assert!(h.query_by_label(&format!("Moved 12 to the {}, 2 h ago", super::platform::RECYCLE_BIN)).is_some());
}

#[test]
fn system_info_reports_the_machine_and_copies_it() {
    let mut h = settings("settings-system-info", |env| {
        std::fs::write(env.dir.join("a.png"), b"png").unwrap();
        std::fs::write(env.dir.join("notes.txt"), b"not a screenshot").unwrap();
        env.set_setting(Action::Record.setting(), shortcuts::PRINT_SCREEN);
    });
    open(&mut h, Section::SystemInfo);
    for value in ["RSnip 1.2.3", "Example OS 1.0", "Example CPU @ 3.0GHz, 8 threads", "16.0 GB installed, 9.0 GB available", "xdg-open; missing: curl", "not reported"] {
        assert!(h.query_by_label(value).is_some(), "{value}");
    }
    assert!(h.query_by_label_contains("(1 file)").is_some(), "counts only screenshots and recordings");
    assert!(h.query_by_label_contains("record screen area").is_some(), "the shortcuts");

    h.get_by_label_contains("Copy").click();
    settle(&mut h);
    let copied = h.state().env.sandboxed().copied.clone().expect("copied");
    assert!(copied.starts_with("RSnip System Info\n"));
    assert!(copied.contains("\nSystem\n  OS "), "{copied}");
    assert!(copied.contains("~"), "the home folder is hidden: {copied}");
    assert!(h.query_by_label("Copied to the clipboard.").is_some());

    h.state().env.sandboxed().copied = None;
    h.get_by_label_contains("Report a problem").click();
    settle(&mut h);
    assert!(h.state().env.sandboxed().copied.is_some(), "copied too");
    let opened = h.state().env.sandboxed().opened.clone();
    let form = "https://github.com/dhiorns15/rust-screenshot/issues/new?template=bug_report.yml&system-info=RSnip%20System%20Info%0A";
    assert!(opened.len() == 1 && opened[0].to_string_lossy().starts_with(form), "the bug form, filled in: {opened:?}");
    assert!(h.query_by_label("Opened the bug form with System info filled in.").is_some());
    assert!(h.query_by_label("none").is_some(), "no crashes");
    assert!(h.query_by_label_contains("Report this crash").is_none());
}

#[test]
fn the_bug_form_takes_what_fits_in_an_address() {
    use super::settings_window::issue_url;
    let form = "https://github.com/dhiorns15/rust-screenshot/issues/new?template=bug_report.yml";
    assert_eq!(issue_url("A b\n", Some("crash")), format!("{form}&system-info=A%20b%0A&crash=crash"));
    let long = "x".repeat(8000);
    assert_eq!(issue_url("info", Some(&long)), format!("{form}&system-info=info"), "the crash report stays on the clipboard");
    assert_eq!(issue_url(&"é".repeat(2000), None), form, "nor System info, if it's too long (é is 6 characters encoded)");
}

#[test]
fn system_info_shows_the_last_crash_and_reports_it() {
    let mut h = settings("settings-crash", |env| {
        let panic = crash::Panic {
            time: 1_792_764_312,
            part: "library",
            thread: "main".into(),
            message: "attempt to divide by zero".into(),
            location: Some("src/gallery/doc.rs:12:5".into()),
            backtrace: String::new(),
        };
        crash::save(&env.crash_dir, &panic, None).unwrap();
    });
    open(&mut h, Section::SystemInfo);
    assert!(h.query_by_label_contains("RSnip closed unexpectedly (2026-10-23 14:05 UTC)").is_some());
    assert!(h.query_by_label("2026-10-23 14:05 UTC, library: attempt to divide by zero (src/gallery/doc.rs:12:5)").is_some());
    assert_eq!(h.state().env.setting(crash::SEEN_SETTING), Some(1_792_764_312), "seen, so it isn't mentioned again");

    h.get_by_label_contains("Report this crash").click();
    settle(&mut h);
    let copied = h.state().env.sandboxed().copied.clone().expect("copied");
    assert!(copied.starts_with("RSnip crash report\n"), "the crash first: {copied}");
    assert!(copied.contains("\nRSnip System Info\n"), "then the system");
    let opened = h.state().env.sandboxed().opened.clone();
    assert!(opened.len() == 1 && opened[0].to_string_lossy().contains("&crash=RSnip%20crash%20report%0A"), "the crash in its field: {opened:?}");
    assert!(h.query_by_label("Opened the bug form with the crash report and System info filled in.").is_some());

    h.get_by_label_contains("Open folder").click();
    settle(&mut h);
    assert_eq!(h.state().env.sandboxed().opened.last(), Some(&h.state().env.crash_dir));
}

#[test]
fn system_info_values_line_up_across_sections() {
    let mut h = settings("settings-system-info-columns", |_| {});
    open(&mut h, Section::SystemInfo);
    // A short label in the first section, and one beside the longest label, "Windows' Print Screen capture".
    let x = |value: &str| h.get_by_label(value).rect().left();
    assert!((x("RSnip 1.2.3") - x("MP4, H.264, 30 fps")).abs() < 0.5, "Version vs Record as");
    assert!((x("RSnip 1.2.3") - x("Example OS 1.0")).abs() < 0.5);
}

#[test]
fn system_info_leaves_out_the_tray_app_where_there_is_none() {
    let mut h = settings("settings-system-info-linux", |env| env.tray_app = false);
    open(&mut h, Section::SystemInfo);
    assert!(h.query_by_label("Tray app").is_none());
    assert_eq!(h.get_all_by_label("Shortcuts").count(), 1, "only the section's name, among the others");
    assert!(h.query_by_label("Theme").is_some());
}

/// Types `text` into the box labelled `label` (a password or multi-line box too).
fn type_into(h: &mut Harness<SettingsApp>, label: &str, text: &str) {
    use eframe::egui::accesskit::Role;
    let node = [Role::TextInput, Role::PasswordInput, Role::MultilineTextInput].into_iter().find_map(|role| h.query_by_role_and_label(role, label));
    let node = node.unwrap_or_else(|| panic!("no box labelled {label}"));
    node.click();
    node.type_text(text);
    settle(h);
}

fn is_enabled(h: &Harness<SettingsApp>, label: &str) -> bool {
    !h.get_by_label(label).accesskit_node().is_disabled()
}

fn destinations(h: &Harness<SettingsApp>) -> Vec<crate::push::Destination> {
    crate::push::load(&h.state().env)
}

/// Adds a WebDAV destination called "WebDAV Cloud" (typed after the default name) with password "hunter2".
fn add_webdav(h: &mut Harness<SettingsApp>) {
    if h.state().section != Section::Destinations {
        open(h, Section::Destinations);
    }
    click(h, "Add…");
    click(h, "WebDAV");
    type_into(h, "Name", " Cloud");
    type_into(h, "Folder address", "https://dav.example.com/shots/");
    type_into(h, "User", "me");
    type_into(h, "Password", "hunter2");
    click(h, "Save");
}

#[test]
fn push_to_starts_empty() {
    let mut h = settings("settings-push-empty", |_| {});
    open(&mut h, Section::Destinations);
    assert!(h.query_by_label("Nowhere yet. Add a place to push to.").is_some());
    click(&mut h, "Add…");
    for kind in ["SFTP", "WebDAV", "S3-compatible", "SMB share", "FTPS", "Dropbox", "Google Drive", "OneDrive", "Discord", "Slack", "Immich", "PhotoPrism", "Custom uploader", "Custom uploader from a ShareX file (.sxcu)…"] {
        assert!(h.query_by_label(kind).is_some(), "{kind}");
    }
}

#[test]
fn adds_a_destination_and_keeps_its_secret_out_of_the_settings() {
    let mut h = settings("settings-push-add", |_| {});
    open(&mut h, Section::Destinations);
    click(&mut h, "Add…");
    click(&mut h, "WebDAV");
    assert!(!is_enabled(&h, "Save"), "nothing filled in yet");
    type_into(&mut h, "Name", " Cloud");
    type_into(&mut h, "Folder address", "https://dav.example.com/shots/");
    type_into(&mut h, "User", "me");
    assert!(!is_enabled(&h, "Save"), "a new one needs its password");
    type_into(&mut h, "Password", "hunter2");
    assert!(is_enabled(&h, "Save"));
    click(&mut h, "Save");

    assert!(h.query_by_label("WebDAV Cloud").is_some());
    assert!(h.query_by_label_contains("WebDAV · https://dav.example.com/shots/").is_some());
    let saved = destinations(&h);
    assert_eq!(saved.len(), 1);
    let d = &saved[0];
    assert_eq!((d.name.as_str(), d.auto, d.auto_since), ("WebDAV Cloud", false, None), "typed after the default name");
    let json = h.state().env.text_setting(options::DESTINATIONS).unwrap();
    assert!(!json.contains("hunter2"), "{json}");
    assert_eq!(h.state().env.sandboxed().secrets.get(&d.id).map(String::as_str), Some("hunter2"));
    assert!(requests(&h).contains(&TrayRequest::SettingsChanged));
}

#[test]
fn a_destination_without_a_secret_needs_only_its_fields() {
    let mut h = settings("settings-push-sftp", |_| {});
    open(&mut h, Section::Destinations);
    click(&mut h, "Add…");
    click(&mut h, "SFTP");
    assert!(!is_enabled(&h, "Save"), "needs a server");
    type_into(&mut h, "Server", "nas.local");
    assert!(is_enabled(&h, "Save"), "the user can come from ~/.ssh/config");
    type_into(&mut h, "User", "me");
    assert!(is_enabled(&h, "Save"));
    type_into(&mut h, "Port", "x");
    assert!(!is_enabled(&h, "Save"), "22x isn't a port");
    click(&mut h, "Cancel");
    assert!(destinations(&h).is_empty());
    assert!(h.state().env.sandboxed().secrets.is_empty());
}

#[test]
fn editing_keeps_the_secret_unless_a_new_one_is_typed() {
    let mut h = settings("settings-push-edit", |_| {});
    add_webdav(&mut h);
    let id = destinations(&h)[0].id.clone();

    click(&mut h, "Edit");
    type_into(&mut h, "User", "2");
    click(&mut h, "Save");
    assert_eq!(destinations(&h)[0].kind, crate::push::Kind::WebDav { url: "https://dav.example.com/shots/".into(), user: "me2".into(), public_url: String::new() });
    assert_eq!(destinations(&h)[0].id, id, "the id stays");
    assert_eq!(h.state().env.sandboxed().secrets.get(&id).map(String::as_str), Some("hunter2"), "kept");

    click(&mut h, "Edit");
    type_into(&mut h, "Password", "swordfish");
    click(&mut h, "Save");
    assert_eq!(h.state().env.sandboxed().secrets.get(&id).map(String::as_str), Some("swordfish"), "replaced");
    assert_eq!(destinations(&h).len(), 1);
}

#[test]
fn test_shows_what_was_found_or_what_went_wrong() {
    let mut h = settings("settings-push-test", |_| {});
    add_webdav(&mut h);
    click(&mut h, "Test");
    assert!(h.query_by_label("WebDAV Cloud: Connected").is_some());
    h.state().env.sandboxed().test_result = Some(Err("Wrong password".into()));
    click(&mut h, "Test");
    assert!(h.query_by_label("WebDAV Cloud: Wrong password").is_some());
    assert!(h.query_by_label("WebDAV Cloud: Connected").is_none());
}

#[test]
fn automatically_and_by_hand_are_remembered_with_the_time() {
    let mut h = settings("settings-push-auto", |_| {});
    add_webdav(&mut h);
    click(&mut h, "Automatically");
    let d = destinations(&h).remove(0);
    assert!(d.auto);
    assert!(d.auto_since.is_some_and(|t| t > 1_700_000_000), "{:?}", d.auto_since);
    click(&mut h, "By hand");
    let d = destinations(&h).remove(0);
    assert_eq!((d.auto, d.auto_since), (false, None));
}

#[test]
fn screenshots_can_be_shrunk_on_the_way_to_each_destination() {
    let mut h = settings("settings-push-shrink", |_| {});
    add_webdav(&mut h);
    assert_eq!(destinations(&h)[0].max_width, None, "full size unless asked");
    assert!(h.query_by_label("Pushed at full size").is_some());
    toggle(&mut h, "Shrink screenshots");
    assert_eq!(destinations(&h)[0].max_width, Some(1280));
    assert!(h.query_by_label("Wider ones are pushed 1280 pixels wide; your copy stays as it is").is_some());

    click(&mut h, "Shrink to at most, in pixels");
    h.key_press_modifiers(eframe::egui::Modifiers::COMMAND, eframe::egui::Key::A);
    h.get_by_label("Shrink to at most, in pixels").type_text("800");
    h.key_press(eframe::egui::Key::Enter);
    settle(&mut h);
    assert_eq!(destinations(&h)[0].max_width, Some(800));

    // Editing it keeps the limit.
    click(&mut h, "Edit");
    click(&mut h, "Save");
    assert_eq!(destinations(&h)[0].max_width, Some(800));
    toggle(&mut h, "Shrink screenshots");
    assert_eq!(destinations(&h)[0].max_width, None);
}

#[test]
fn a_sharex_uploader_fills_in_the_form_and_its_token_is_kept_as_the_secret() {
    let mut h = settings("settings-push-sxcu", |_| {});
    let dir = h.state().env.dir.clone();
    let sxcu = dir.join("zipline.sxcu");
    let json = r#"{"Name":"Zipline","RequestURL":"https://z.example.com/api/upload","Headers":{"Authorization":"tok-123"},"Body":"MultipartFormData","FileFormName":"file","URL":"{json:files[0].url}"}"#;
    std::fs::write(&sxcu, json).unwrap();
    h.state().env.sandboxed().picked_file = Some(sxcu);
    open(&mut h, Section::Destinations);
    click(&mut h, "Add…");
    click(&mut h, "Custom uploader from a ShareX file (.sxcu)…");
    assert!(h.query_by_label("Add Custom uploader").is_some(), "the form, filled in");
    assert!(is_enabled(&h, "Save"));
    click(&mut h, "Save");
    let d = destinations(&h).remove(0);
    assert_eq!(d.name, "Zipline");
    assert!(matches!(&d.kind, crate::push::Kind::Custom { headers, .. } if headers == "Authorization: {secret}"));
    assert_eq!(h.state().env.sandboxed().secrets.get(&d.id).map(String::as_str), Some("tok-123"));
    assert!(!h.state().env.text_setting(options::DESTINATIONS).unwrap().contains("tok-123"));

    // One RSnip can't use says why.
    let bad = dir.join("regex.sxcu");
    std::fs::write(&bad, r#"{"RequestURL":"https://x.example.com","FileFormName":"f","URL":"{regex:(.*)|1}"}"#).unwrap();
    h.state().env.sandboxed().picked_file = Some(bad);
    click(&mut h, "Add…");
    click(&mut h, "Custom uploader from a ShareX file (.sxcu)…");
    assert!(h.query_by_label("Couldn't use regex.sxcu: RSnip doesn't fill in {regex}").is_some());
    assert_eq!(destinations(&h).len(), 1);
}

#[test]
fn a_custom_uploader_may_have_no_token() {
    let mut h = settings("settings-push-custom", |_| {});
    open(&mut h, Section::Destinations);
    click(&mut h, "Add…");
    click(&mut h, "Custom uploader");
    type_into(&mut h, "Upload address", "https://i.example.com/upload");
    assert!(is_enabled(&h, "Save"), "no token needed");
    type_into(&mut h, "Headers", "no colon here");
    assert!(!is_enabled(&h, "Save"));
    assert!(h.query_by_label_contains("Each header needs a name, a colon and its value").is_some());
}

#[test]
fn an_ftps_servers_own_certificate_can_be_trusted() {
    let mut h = settings("settings-push-ftps-trust", |_| {});
    h.state().env.sandboxed().certificate = Some(Ok("12:34:AB".into()));
    open(&mut h, Section::Destinations);
    click(&mut h, "Add…");
    click(&mut h, "FTPS");
    assert!(!is_enabled(&h, "Trust the server's certificate…"), "needs the server first");
    type_into(&mut h, "Server", "nas.local");
    type_into(&mut h, "User", "me");
    type_into(&mut h, "Password", "pw");
    click(&mut h, "Trust the server's certificate…");
    assert!(h.query_by_label("12:34:AB").is_some(), "shown to compare with the server's");
    click(&mut h, "Trust it");
    assert!(h.query_by_label("Trusted, as this one:").is_some());
    click(&mut h, "Save");
    assert!(matches!(&destinations(&h)[0].kind, crate::push::Kind::Ftps { trusted, .. } if trusted == "12:34:AB"));

    click(&mut h, "Edit");
    click(&mut h, "Stop trusting it");
    click(&mut h, "Save");
    assert!(matches!(&destinations(&h)[0].kind, crate::push::Kind::Ftps { trusted, .. } if trusted.is_empty()));

    // One that can't be reached says so.
    h.state().env.sandboxed().certificate = Some(Err("Couldn't find that server: check its name".into()));
    click(&mut h, "Edit");
    click(&mut h, "Trust the server's certificate…");
    assert!(h.query_by_label("Couldn't get the server's certificate: Couldn't find that server: check its name").is_some());
}

/// Starts adding a Dropbox place with the app key "abc123".
fn start_dropbox(h: &mut Harness<SettingsApp>) {
    open(h, Section::Destinations);
    click(h, "Add…");
    click(h, "Dropbox");
}

#[test]
fn dropbox_signs_in_in_the_browser_and_keeps_the_token_as_the_secret() {
    let mut h = settings("settings-push-dropbox", |_| {});
    start_dropbox(&mut h);
    assert!(h.query_by_label("Add Dropbox").is_some());
    assert!(h.query_by_label("Password").is_none() && h.query_by_label("Sign-in").is_none(), "no box for the secret");
    assert!(is_on(&h, "Share link"), "links by default");
    assert!(!is_enabled(&h, "Sign in to Dropbox"), "needs the app key first");
    assert!(!is_enabled(&h, "Save"));
    type_into(&mut h, "App key", "abc123");
    type_into(&mut h, "Folder", "2");
    assert!(h.query_by_label_contains("Sign in to Dropbox first").is_some(), "why it can't be saved");
    assert!(h.query_by_label("Code from Dropbox").is_none(), "nothing to paste yet");

    click(&mut h, "Sign in to Dropbox");
    let opened = h.state().env.sandboxed().opened.last().map(|p| p.to_string_lossy().into_owned()).unwrap();
    let query = opened.strip_prefix("https://www.dropbox.com/oauth2/authorize?").unwrap_or_else(|| panic!("{opened}"));
    let query: Vec<&str> = query.split('&').collect();
    for part in ["client_id=abc123", "response_type=code", "code_challenge_method=S256", "token_access_type=offline"] {
        assert!(query.contains(&part), "{part} in {opened}");
    }
    let challenge = query.iter().find_map(|q| q.strip_prefix("code_challenge=")).unwrap();
    assert_eq!(challenge.len(), 43, "a SHA-256 hash in base64url");
    // The link shows too, to copy where no browser opened.
    let shown = h.get_by_role_and_label(eframe::egui::accesskit::Role::TextInput, "Sign-in link").accesskit_node().value();
    assert_eq!(shown.as_deref(), Some(opened.as_str()));
    assert!(h.query_by_label("If no browser opened, copy this link into one").is_some());
    click(&mut h, "Copy link");
    assert_eq!(h.state().env.sandboxed().copied.as_deref(), Some(opened.as_str()));
    assert!(h.query_by_label("Copied: paste it into a browser's address bar").is_some());
    assert!(!is_enabled(&h, "Finish signing in"), "needs the code");
    assert!(!is_enabled(&h, "Save"));

    type_into(&mut h, "Code from Dropbox", " the-code ");
    click(&mut h, "Finish signing in");
    assert!(h.query_by_label_contains("Signed in. Save to keep it").is_some());
    assert!(h.query_by_label("Sign-in link").is_none(), "gone once signed in");
    assert!(is_enabled(&h, "Save"));
    assert!(h.state().env.sandboxed().secrets.is_empty(), "kept only once saved");
    click(&mut h, "Save");

    let saved = destinations(&h);
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].kind, crate::push::Kind::Dropbox { app_key: "abc123".into(), folder: "/Screenshots2".into(), share_link: true });
    assert_eq!(h.state().env.sandboxed().secrets.get(&saved[0].id).map(String::as_str), Some("refresh-for-the-code"));
    let json = h.state().env.text_setting(options::DESTINATIONS).unwrap();
    assert!(!json.contains("refresh-for"), "{json}");
    assert!(h.query_by_label_contains("Dropbox · /Screenshots2").is_some());
}

#[test]
fn dropbox_says_when_no_browser_opened_and_the_link_can_still_be_copied() {
    let mut h = settings("settings-push-dropbox-no-browser", |env| env.sandboxed().open_error = Some("xdg-open isn't installed".into()));
    start_dropbox(&mut h);
    type_into(&mut h, "App key", "abc123");
    click(&mut h, "Sign in to Dropbox");
    assert!(h.query_by_label("The browser didn't open (xdg-open isn't installed): copy this link into one").is_some());
    click(&mut h, "Copy link");
    let copied = h.state().env.sandboxed().copied.clone().expect("copied");
    assert!(copied.starts_with("https://www.dropbox.com/oauth2/authorize?client_id=abc123&"), "{copied}");
    type_into(&mut h, "Code from Dropbox", "the-code");
    click(&mut h, "Finish signing in");
    assert!(h.query_by_label_contains("Signed in. Save to keep it").is_some());
}

#[test]
fn dropbox_says_when_the_code_is_refused_and_lets_it_be_tried_again() {
    let mut h = settings("settings-push-dropbox-refused", |env| env.sandboxed().pasted_code_token = Some(Err("Dropbox didn't accept that code".into())));
    start_dropbox(&mut h);
    type_into(&mut h, "App key", "abc123");
    click(&mut h, "Sign in to Dropbox");
    type_into(&mut h, "Code from Dropbox", "stale");
    click(&mut h, "Finish signing in");
    assert!(h.query_by_label("Dropbox didn't accept that code").is_some());
    assert!(!is_enabled(&h, "Save"));
    h.state().env.sandboxed().pasted_code_token = None;
    click(&mut h, "Finish signing in");
    assert!(is_enabled(&h, "Save"));
    assert!(h.query_by_label("Dropbox didn't accept that code").is_none());
}

#[test]
fn editing_dropbox_keeps_the_sign_in_unless_the_app_changes() {
    let mut h = settings("settings-push-dropbox-edit", |_| {});
    start_dropbox(&mut h);
    type_into(&mut h, "App key", "abc123");
    click(&mut h, "Sign in to Dropbox");
    type_into(&mut h, "Code from Dropbox", "c1");
    click(&mut h, "Finish signing in");
    click(&mut h, "Save");
    let id = destinations(&h)[0].id.clone();

    click(&mut h, "Edit");
    assert!(h.query_by_label_contains("Signed in. Sign in again only to use another account").is_some());
    assert!(is_enabled(&h, "Save"), "no need to sign in again");
    toggle(&mut h, "Share link");
    click(&mut h, "Save");
    assert!(matches!(destinations(&h)[0].kind, crate::push::Kind::Dropbox { share_link: false, .. }));
    assert_eq!(h.state().env.sandboxed().secrets.get(&id).map(String::as_str), Some("refresh-for-c1"), "kept");

    // Another app's sign-in isn't this one's.
    click(&mut h, "Edit");
    type_into(&mut h, "App key", "2");
    assert!(!is_enabled(&h, "Save"));
    assert!(h.query_by_label_contains("The app key has changed: sign in to Dropbox again").is_some());
    click(&mut h, "Sign in to Dropbox");
    type_into(&mut h, "Code from Dropbox", "c2");
    click(&mut h, "Finish signing in");
    click(&mut h, "Save");
    assert!(matches!(&destinations(&h)[0].kind, crate::push::Kind::Dropbox { app_key, .. } if app_key == "abc1232"));
    assert_eq!(h.state().env.sandboxed().secrets.get(&id).map(String::as_str), Some("refresh-for-c2"), "replaced");
}

/// Starts adding a place of `kind` that signs in with a code shown in Settings.
fn start_code_sign_in(h: &mut Harness<SettingsApp>, kind: &str) {
    open(h, Section::Destinations);
    click(h, "Add…");
    click(h, kind);
}

/// Says how the latest sign-in with a code is going, as the service would.
fn code_event(h: &mut Harness<SettingsApp>, event: push::CodeEvent) {
    let (_, events, _) = h.state().env.sandboxed().code_sign_ins.last().cloned().expect("signing in");
    events.send(event).unwrap();
    settle(h);
}

fn code_shown(h: &mut Harness<SettingsApp>, url: &str) {
    code_event(h, push::CodeEvent::Code { user_code: "GQVQ-JKEC".into(), verification_url: url.into() });
}

fn signed_in(h: &mut Harness<SettingsApp>, refresh_token: &str, name: Option<&str>) {
    code_event(h, push::CodeEvent::SignedIn { refresh_token: refresh_token.into(), name: name.map(str::to_owned) });
}

#[test]
fn google_drive_signs_in_with_a_code_shown_here_and_keeps_the_token_as_the_secret() {
    let mut h = settings("settings-push-google-drive", |_| {});
    start_code_sign_in(&mut h, "Google Drive");
    assert!(h.query_by_label("Add Google Drive").is_some());
    assert!(h.query_by_label("Sign-in").is_none(), "no box for the secret");
    assert!(is_on(&h, "Share link"), "links by default");
    assert!(h.query_by_label_contains("Sign in to Google Drive first").is_some(), "why it can't be saved");
    assert!(!is_enabled(&h, "Save"));
    type_into(&mut h, "Folder", "/2026");

    click(&mut h, "Sign in to Google Drive");
    assert!(h.query_by_label("Asking Google Drive for a code…").is_some());
    assert!(!is_enabled(&h, "Sign in to Google Drive"), "one at a time");
    assert!(matches!(h.state().env.sandboxed().code_sign_ins[0].0, Kind::GoogleDrive { .. }));
    code_shown(&mut h, "https://www.google.com/device");
    assert!(h.query_by_label("GQVQ-JKEC").is_some(), "the code");
    let shown = h.get_by_role_and_label(eframe::egui::accesskit::Role::TextInput, "Go to").accesskit_node().value();
    assert_eq!(shown.as_deref(), Some("https://www.google.com/device"));
    assert!(h.query_by_label("Waiting for you to sign in…").is_some());
    assert!(h.query_by_label_contains("On this computer or any other (a phone too)").is_some());
    click(&mut h, "Copy code");
    assert_eq!(h.state().env.sandboxed().copied.as_deref(), Some("GQVQ-JKEC"));
    assert!(h.query_by_label("Copied: paste it where the page asks for it").is_some());
    click(&mut h, "Copy link");
    assert_eq!(h.state().env.sandboxed().copied.as_deref(), Some("https://www.google.com/device"));
    assert!(!is_enabled(&h, "Save"), "not signed in yet");

    signed_in(&mut h, "1//refresh", Some("Dan H"));
    assert!(h.query_by_label("Signed in as Dan H. Save to keep it").is_some());
    assert!(h.query_by_label("GQVQ-JKEC").is_none() && h.query_by_label("Cancel sign-in").is_none(), "gone once signed in");
    assert!(h.state().env.sandboxed().secrets.is_empty(), "kept only once saved");
    click(&mut h, "Save");

    let saved = destinations(&h);
    assert_eq!(saved[0].kind, Kind::GoogleDrive { folder: "Screenshots/2026".into(), share_link: true, folder_id: String::new() });
    assert_eq!(h.state().env.sandboxed().secrets.get(&saved[0].id).map(String::as_str), Some("1//refresh"));
    assert!(!h.state().env.text_setting(options::DESTINATIONS).unwrap().contains("1//refresh"));
    assert!(h.query_by_label_contains("Google Drive · Screenshots/2026").is_some());
}

#[test]
fn a_code_sign_in_can_be_cancelled_and_says_when_it_fails() {
    let mut h = settings("settings-push-google-drive-cancel", |_| {});
    start_code_sign_in(&mut h, "Google Drive");
    click(&mut h, "Sign in to Google Drive");
    code_shown(&mut h, "https://www.google.com/device");
    click(&mut h, "Cancel sign-in");
    let (_, _, cancelled) = h.state().env.sandboxed().code_sign_ins[0].clone();
    assert!(cancelled.load(std::sync::atomic::Ordering::Relaxed), "it stops waiting");
    assert!(h.query_by_label("GQVQ-JKEC").is_none());
    assert!(h.query_by_label("Not signed in yet").is_some());
    assert!(is_enabled(&h, "Sign in to Google Drive"), "and can start again");

    click(&mut h, "Sign in to Google Drive");
    code_shown(&mut h, "https://www.google.com/device");
    code_event(&mut h, push::CodeEvent::Failed("You didn't allow RSnip in Google Drive: choose Sign in to try again".into()));
    assert!(h.query_by_label("You didn't allow RSnip in Google Drive: choose Sign in to try again").is_some());
    assert!(h.query_by_label("GQVQ-JKEC").is_none());
    assert!(!is_enabled(&h, "Save"));
    click(&mut h, "Sign in to Google Drive");
    assert!(h.query_by_label("You didn't allow RSnip in Google Drive: choose Sign in to try again").is_none(), "a new try clears it");

    // Leaving the form stops the wait too.
    let (_, _, waiting) = h.state().env.sandboxed().code_sign_ins.last().cloned().unwrap();
    click(&mut h, "Cancel");
    assert!(waiting.load(std::sync::atomic::Ordering::Relaxed));
}

#[test]
fn editing_a_place_signed_in_with_a_code_keeps_the_sign_in() {
    let mut h = settings("settings-push-google-drive-edit", |_| {});
    start_code_sign_in(&mut h, "Google Drive");
    click(&mut h, "Sign in to Google Drive");
    code_shown(&mut h, "https://www.google.com/device");
    signed_in(&mut h, "R-1", None);
    assert!(h.query_by_label("Signed in. Save to keep it").is_some(), "as whom isn't known");
    click(&mut h, "Save");
    let id = destinations(&h)[0].id.clone();

    // A push found the folder meanwhile, which a change of something else keeps.
    let mut list = destinations(&h);
    list[0].kind = Kind::GoogleDrive { folder: "Screenshots".into(), share_link: true, folder_id: "F1".into() };
    push::save(&h.state().env, &list);
    click(&mut h, "Edit");
    assert!(h.query_by_label("Signed in. Sign in again only to use another account").is_some());
    assert!(is_enabled(&h, "Save"), "no need to sign in again");
    toggle(&mut h, "Share link");
    click(&mut h, "Save");
    assert_eq!(destinations(&h)[0].kind, Kind::GoogleDrive { folder: "Screenshots".into(), share_link: false, folder_id: "F1".into() });
    assert_eq!(h.state().env.sandboxed().secrets.get(&id).map(String::as_str), Some("R-1"), "kept");
    // Another folder is another folder to find.
    click(&mut h, "Edit");
    type_into(&mut h, "Folder", "2");
    click(&mut h, "Save");
    assert_eq!(destinations(&h)[0].kind, Kind::GoogleDrive { folder: "Screenshots2".into(), share_link: false, folder_id: String::new() });
}

#[test]
fn a_build_without_rsnips_apps_says_signing_in_isnt_available() {
    let mut h = settings("settings-push-google-drive-unavailable", |env| env.sandboxed().without_sign_in_apps = true);
    start_code_sign_in(&mut h, "Google Drive");
    assert!(!is_enabled(&h, "Sign in to Google Drive"));
    assert!(h.query_by_label("Signing in to Google Drive isn't available in this build of RSnip: it was made without RSnip's app for Google Drive").is_some());
    assert!(!is_enabled(&h, "Save"));
    click(&mut h, "Cancel");
    click(&mut h, "Add…");
    click(&mut h, "OneDrive");
    assert!(!is_enabled(&h, "Sign in to OneDrive"));
    assert!(h.query_by_label("Signing in to OneDrive isn't available in this build of RSnip: it was made without RSnip's app for OneDrive").is_some());
}

#[test]
fn onedrive_signs_in_with_a_code_shown_here_into_its_app_folder() {
    let mut h = settings("settings-push-onedrive", |_| {});
    start_code_sign_in(&mut h, "OneDrive");
    assert!(h.query_by_label("Add OneDrive").is_some());
    assert!(h.query_by_label_contains("RSnip can reach only its own folder in your OneDrive, Apps/RSnip").is_some());
    assert!(h.query_by_label_contains("Sign in to OneDrive first").is_some());
    click(&mut h, "Sign in to OneDrive");
    assert!(matches!(h.state().env.sandboxed().code_sign_ins[0].0, Kind::OneDrive { .. }));
    assert!(h.query_by_label("Asking OneDrive for a code…").is_some());
    code_shown(&mut h, "https://microsoft.com/devicelogin");
    let shown = h.get_by_role_and_label(eframe::egui::accesskit::Role::TextInput, "Go to").accesskit_node().value();
    assert_eq!(shown.as_deref(), Some("https://microsoft.com/devicelogin"));
    signed_in(&mut h, "M.R3_refresh", Some("dan@example.com"));
    assert!(h.query_by_label("Signed in as dan@example.com. Save to keep it").is_some());
    click(&mut h, "Save");
    let saved = destinations(&h);
    assert_eq!(saved[0].kind, Kind::OneDrive { folder: "Screenshots".into(), share_link: true });
    assert_eq!(h.state().env.sandboxed().secrets.get(&saved[0].id).map(String::as_str), Some("M.R3_refresh"));
    assert!(h.query_by_label_contains("OneDrive · Apps/RSnip/Screenshots").is_some());
}

#[test]
fn the_question_mark_opens_how_to_set_it_up() {
    use crate::gallery::theme::icon;
    let docs = "https://github.com/dhiorns15/rust-screenshot/blob/main/docs/destinations.md";
    let mut h = settings("settings-push-help", |_| {});
    add_webdav(&mut h);
    h.get_by_label(icon::QUESTION).click();
    settle(&mut h);
    assert_eq!(h.state().env.sandboxed().opened.last().map(|p| p.to_string_lossy().into_owned()), Some(format!("{docs}#webdav")));

    click(&mut h, "Add…");
    click(&mut h, "S3-compatible");
    let form_help = h.get_all_by_label(icon::QUESTION).last().unwrap();
    form_help.click();
    settle(&mut h);
    assert_eq!(h.state().env.sandboxed().opened.last().map(|p| p.to_string_lossy().into_owned()), Some(format!("{docs}#s3-compatible")));
}

#[test]
fn recent_pushes_say_what_went_and_what_failed() {
    use crate::push::history::{self, Entry};
    let mut h = settings("settings-push-recent", |_| {});
    let file = h.state().env.history_file.clone();
    let d = crate::push::Destination { name: "Photos".into(), ..crate::push::Destination::new(crate::push::Kind::immich()) };
    history::record(&file, &Entry::new(&d, Path::new("/s/a.png"), true, None));
    history::record(&file, &Entry::new(&d, Path::new("/s/b.png"), false, Some("Immich didn't accept the API key".into())));
    open(&mut h, Section::Destinations);
    assert!(h.query_by_label("Recent pushes").is_some());
    assert!(h.query_by_label("a.png to Photos").is_some() && h.query_by_label("Pushed automatically, just now").is_some());
    assert!(h.query_by_label("Failed by hand, just now: Immich didn't accept the API key").is_some());
}

/// A place called "Photos" that `b.png` (in the library's folder, if `exists`) failed to be pushed to.
fn failed_push(env: &mut Env, exists: bool, saved: bool) -> crate::push::Destination {
    use crate::push::history::{self, Entry};
    let d = crate::push::Destination { name: "Photos".into(), ..crate::push::Destination::new(crate::push::Kind::immich()) };
    let file = env.dir.join("b.png");
    if exists {
        std::fs::write(&file, b"png").unwrap();
    }
    if saved {
        crate::push::save(env, std::slice::from_ref(&d));
    }
    history::record(&env.history_file, &Entry::new(&d, &file, true, Some("Immich didn't accept the API key".into())));
    d
}

#[test]
fn a_failed_push_can_be_tried_again() {
    let mut h = settings("settings-push-retry", |env| {
        failed_push(env, true, true);
    });
    open(&mut h, Section::Destinations);
    assert!(is_enabled(&h, "Retry"));
    click(&mut h, "Retry");
    let pushed = h.state().env.sandboxed().pushed.clone();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].0, "Photos");
    assert_eq!(pushed[0].1.file_name().unwrap(), "b.png");
    assert!(h.query_by_label("Pushed by hand, just now").is_some(), "a new row");
    assert!(h.query_by_label("Failed automatically, just now: Immich didn't accept the API key").is_some(), "the old one stays");
    assert_eq!(h.state().env.sandboxed().copied.as_deref(), Some("https://example.com/b.png"));
    assert!(h.query_by_label("Pushed b.png to Photos, link copied").is_some());
    assert!(h.query_by_label("Retry").is_none(), "the newest is a success");
}

#[test]
fn a_retry_that_fails_shows_a_new_row_with_its_own_retry() {
    let mut h = settings("settings-push-retry-fails", |env| {
        failed_push(env, true, true);
    });
    h.state().env.sandboxed().push_result = Some(Err("Still no".into()));
    open(&mut h, Section::Destinations);
    click(&mut h, "Retry");
    assert!(h.query_by_label("Failed by hand, just now: Still no").is_some());
    assert_eq!(h.get_all_by_label("Retry").count(), 1, "only on the newest");
    assert!(is_enabled(&h, "Retry"));
}

#[test]
fn a_failed_push_cant_be_retried_without_its_file_or_place() {
    let mut h = settings("settings-push-retry-file", |env| {
        failed_push(env, false, true);
    });
    open(&mut h, Section::Destinations);
    assert!(!is_enabled(&h, "Retry"), "the file is gone");
    click(&mut h, "Retry");
    assert!(h.state().env.sandboxed().pushed.is_empty());

    let mut h = settings("settings-push-retry-place", |env| {
        failed_push(env, true, false);
    });
    open(&mut h, Section::Destinations);
    assert!(!is_enabled(&h, "Retry"), "the place was removed");
    click(&mut h, "Retry");
    assert!(h.state().env.sandboxed().pushed.is_empty());
}

#[test]
fn only_the_newest_push_of_a_file_to_a_place_can_be_retried() {
    use crate::push::history::{self, Entry};
    let mut h = settings("settings-push-retry-older", |env| {
        let d = failed_push(env, true, true);
        let file = env.dir.join("b.png");
        // A newer failure of the same file to the same place, and an older one of another file.
        history::record(&env.history_file, &Entry::new(&d, &file, false, Some("Timed out".into())));
        history::record(&env.history_file, &Entry::new(&d, &env.dir.join("c.png"), false, Some("Too big".into())));
    });
    open(&mut h, Section::Destinations);
    assert_eq!(h.get_all_by_label("Retry").count(), 2, "b.png's second failure, and c.png's");
}

#[test]
fn removing_asks_first_and_forgets_the_secret() {
    let mut h = settings("settings-push-remove", |_| {});
    add_webdav(&mut h);
    click(&mut h, "Remove");
    assert!(h.query_by_label("Remove WebDAV Cloud?").is_some());
    click(&mut h, "Cancel");
    assert_eq!(destinations(&h).len(), 1);
    assert_eq!(h.state().env.sandboxed().secrets.len(), 1);

    click(&mut h, "Remove");
    click(&mut h, "Remove");
    assert!(destinations(&h).is_empty());
    assert!(h.state().env.sandboxed().secrets.is_empty());
    assert!(h.query_by_label("Nowhere yet. Add a place to push to.").is_some());
}

/// Pixel snapshots of the sections (Linux only, like the library's).
#[cfg(target_os = "linux")]
mod snapshots {
    use super::*;

    fn rendered(name: &str, setup: impl FnOnce(&mut Env)) -> Harness<'static, SettingsApp> {
        let mut env = Env::sandbox(tests::sandbox_dir(name));
        env.tray_app = true;
        setup(&mut env);
        let mut h = Harness::builder()
            .with_size(SIZE)
            .with_pixels_per_point(1.0)
            .wgpu()
            .build_eframe(move |cc| SettingsApp::new(&cc.egui_ctx, env));
        settle(&mut h);
        h
    }

    fn snapshot(h: &mut Harness<SettingsApp>, section: Section, name: &str) {
        if h.state().section != section {
            open(h, section);
        }
        h.remove_cursor();
        settle(h);
        h.snapshot(name);
    }

    #[test]
    fn sections() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings", |env| {
            // As the tray app stores them: every action, here PrtScn for a region and Shift+PrtScn to record.
            let mut table = shortcuts::defaults();
            shortcuts::assign(&mut table, Action::Record, shortcuts::PRINT_SCREEN | 2 << 16);
            for action in Action::ALL {
                env.set_setting(action.setting(), shortcuts::get(&table, action));
            }
        });
        for (section, name) in [
            (Section::General, "settings_general"),
            (Section::Shortcuts, "settings_shortcuts"),
            (Section::Recording, "settings_recording"),
            (Section::Library, "settings_library"),
            (Section::Updates, "settings_updates"),
            (Section::SystemInfo, "settings_system_info"),
            (Section::About, "settings_about"),
        ] {
            snapshot(&mut h, section, name);
        }
    }

    #[test]
    fn push_to() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-push", |_| {});
        snapshot(&mut h, Section::Destinations, "settings_push_empty");

        add_webdav(&mut h);
        click(&mut h, "Automatically");
        click(&mut h, "Add…");
        click(&mut h, "Discord");
        type_into(&mut h, "Webhook URL", "https://discord.com/api/webhooks/1/abc");
        click(&mut h, "Save");
        h.state().env.sandboxed().test_result = Some(Err("The server said no".into()));
        h.get_all_by_label("Test").next().unwrap().click();
        settle(&mut h);
        snapshot(&mut h, Section::Destinations, "settings_push_list");

    }

    /// On its own, so the whole form fits in the window.
    #[test]
    fn push_to_form() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-push-form", |_| {});
        open(&mut h, Section::Destinations);
        click(&mut h, "Add…");
        click(&mut h, "Immich");
        type_into(&mut h, "Server address", "https://photos.example.com");
        type_into(&mut h, "API key", "secret-key");
        snapshot(&mut h, Section::Destinations, "settings_push_form");
    }

    /// Part way through signing in: the browser's open, and the code is waiting to be pasted.
    #[test]
    fn push_to_dropbox_form() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-push-dropbox", |_| {});
        start_dropbox(&mut h);
        type_into(&mut h, "App key", "abc123xyz789");
        click(&mut h, "Sign in to Dropbox");
        snapshot(&mut h, Section::Destinations, "settings_push_dropbox");
    }

    /// Part way through signing in with a code: it's shown, waiting to be entered.
    #[test]
    fn push_to_google_drive_form() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-push-google-drive", |_| {});
        start_code_sign_in(&mut h, "Google Drive");
        click(&mut h, "Sign in to Google Drive");
        code_shown(&mut h, "https://www.google.com/device");
        snapshot(&mut h, Section::Destinations, "settings_push_google_drive");
    }

    #[test]
    fn push_to_onedrive_form() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-push-onedrive", |_| {});
        start_code_sign_in(&mut h, "OneDrive");
        click(&mut h, "Sign in to OneDrive");
        code_shown(&mut h, "https://microsoft.com/devicelogin");
        signed_in(&mut h, "M.R3_refresh", Some("Dan H"));
        snapshot(&mut h, Section::Destinations, "settings_push_onedrive");
    }

    #[test]
    fn push_to_custom_form() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-push-custom", |_| {});
        open(&mut h, Section::Destinations);
        click(&mut h, "Add…");
        click(&mut h, "Custom uploader");
        type_into(&mut h, "Upload address", "https://i.example.com/api/upload");
        type_into(&mut h, "Headers", "Authorization: Bearer {secret}");
        type_into(&mut h, "Link", "{json:data.url}");
        snapshot(&mut h, Section::Destinations, "settings_push_custom");
    }

    #[test]
    fn shortcut_problems() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-problems", |env| {
            env.set_setting(Action::Full.setting(), shortcuts::PRINT_SCREEN);
            env.sandboxed().snipping_key = true;
        });
        snapshot(&mut h, Section::Shortcuts, "settings_shortcut_problems");
    }

    #[test]
    fn watermark_with_its_preview() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-watermark", |env| {
            env.set_setting("WatermarkKind", 1);
            env.set_text_setting("WatermarkText", "© RSnip");
            env.set_setting("WatermarkScale", 10);
        });
        open(&mut h, Section::Library);
        h.get_by_label("Watermark preview").scroll_to_me();
        settle(&mut h);
        snapshot(&mut h, Section::Library, "settings_watermark");
    }

    #[test]
    fn offer_to_move_the_library() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-move", |env| {
            let previous = env.dir.join("Pictures").join("Screenshots");
            std::fs::create_dir_all(&previous).unwrap();
            for name in ["Screenshot a.png", "Screenshot b.png", "Recording c.mp4"] {
                std::fs::write(previous.join(name), b"").unwrap();
            }
            env.set_text_setting(options::PREVIOUS_SAVE_FOLDER, &previous.to_string_lossy());
        });
        snapshot(&mut h, Section::Library, "settings_move_library");
    }

    /// Linux's Shortcuts on GNOME, with keys, Print Screen taken and someone else's shortcut
    /// alongside.
    #[test]
    fn linux_shortcuts_on_gnome() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-linux-gnome", |env| {
            env.tray_app = false;
            gnome(env);
            let mut sandbox = env.sandboxed();
            let fake = &mut sandbox.gsettings;
            fake.add_custom("rsnip0", "RSnip: Capture region", "/usr/bin/rsnip --region", "<Shift><Control>4");
            fake.add_custom("rsnip1", "RSnip: Record screen area", "/usr/bin/rsnip --record", "<Super>r");
            fake.add_custom("rsnip2", "RSnip: Capture all screens", "/usr/bin/rsnip --full", "Print");
            fake.values.insert((gnome_keys::SHELL.into(), gnome_keys::SCREENSHOT_UI.into()), "@as []".into());
        });
        snapshot(&mut h, Section::Shortcuts, "settings_shortcuts_linux_gnome");
    }

    /// Elsewhere, the commands.
    #[test]
    fn linux_shortcuts_elsewhere() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-linux-other", |env| {
            env.tray_app = false;
            env.sandboxed().current_desktop = "KDE".into();
        });
        snapshot(&mut h, Section::Shortcuts, "settings_shortcuts_linux_other");
    }

    /// Renders the Settings window to a PNG, like `render_window` does the library:
    /// `RSNIP_UI="theme=light click=Shortcuts" RSNIP_UI_OUT=settings.png cargo test render_settings -- --ignored`.
    #[test]
    #[ignore]
    fn render_settings() {
        let _gpu = super::super::tests::gpu();
        let spec = std::env::var("RSNIP_UI").unwrap_or_default();
        let out = std::env::var("RSNIP_UI_OUT").unwrap_or_else(|_| "target/settings.png".into());
        let mut appearance = Appearance::Dark;
        let mut clicks = Vec::new();
        for item in spec.split_whitespace() {
            match item.split_once('=') {
                Some(("theme", "light")) => appearance = Appearance::Light,
                Some(("theme", _)) => appearance = Appearance::Dark,
                Some(("click", label)) => clicks.push(label.replace('_', " ")),
                _ => panic!("unknown RSNIP_UI item {item}"),
            }
        }
        let mut h = rendered("render-settings", |env| env.set_setting(Appearance::SETTING, appearance.to_setting()));
        for label in &clicks {
            h.get_by_label_contains(label).click();
            settle(&mut h);
        }
        h.remove_cursor();
        settle(&mut h);
        h.render().expect("render").save(&out).unwrap();
        println!("wrote {out}");
    }

    #[test]
    fn light_theme() {
        let _gpu = super::super::tests::gpu();
        let mut h = rendered("snap-settings-light", |env| env.set_setting(Appearance::SETTING, Appearance::Light.to_setting()));
        snapshot(&mut h, Section::General, "settings_light");
    }
}

#[test]
fn shortcut_keys_line_up_in_a_column() {
    let mut h = settings("settings-columns", |_| {});
    open(&mut h, Section::Shortcuts);
    let lefts: Vec<f32> = h.get_all_by_label("None").map(|n| n.rect().left()).collect();
    assert_eq!(lefts.len(), shortcuts::COUNT - 1, "all but the region capture are unset");
    assert!(lefts.windows(2).all(|w| (w[0] - w[1]).abs() < 0.5), "{lefts:?}");
}

// Settings → Library & editor → Descriptions.

const DESCRIBE_TITLE: &str = "Describe screenshots with AI";

/// `settings`, in a window tall enough to show the whole of the Library & editor section.
fn tall_settings(name: &str, setup: impl FnOnce(&mut Env)) -> Harness<'static, SettingsApp> {
    let mut env = Env::sandbox(tests::sandbox_dir(name));
    env.tray_app = true;
    setup(&mut env);
    let mut h = Harness::builder().with_size(Vec2::new(SIZE.x, 1300.0)).build_eframe(move |cc| SettingsApp::new(&cc.egui_ctx, env));
    settle(&mut h);
    h
}

/// Screenshots in the sandbox's folder, as many as there are names; `described` have descriptions.
fn shots(env: &Env, names: &[&str], described: &[&str]) {
    for name in names {
        std::fs::write(env.dir.join(name), b"data").unwrap();
    }
    for name in described {
        super::search::record_description(&env.dir.join(name), "Done already.", "claude-opus-5-5").unwrap();
    }
}

/// The Descriptions card, on, with a key saved for Anthropic.
fn descriptions_on(name: &str, setup: impl FnOnce(&mut Env)) -> Harness<'static, SettingsApp> {
    let mut h = tall_settings(name, |env| {
        env.set_setting(options::DESCRIBE.name, 1);
        env.sandboxed().secrets.insert("describe-anthropic".into(), "sk-ant-saved".into());
        setup(env);
    });
    open(&mut h, Section::Library);
    settle(&mut h);
    h
}

#[test]
fn descriptions_are_off_until_asked_for_and_turning_them_on_notes_when() {
    let mut h = tall_settings("settings-describe-off", |_| {});
    open(&mut h, Section::Library);
    assert!(!is_on(&h, DESCRIBE_TITLE), "off by default");
    assert!(h.query_by_label_contains("Each new screenshot is sent to Anthropic or OpenAI, with your own API key").is_some());
    assert!(h.query_by_label("Provider").is_none() && h.query_by_label("Model").is_none(), "nothing to set while it's off");
    assert_eq!(h.state().env.setting(options::DESCRIBE_SINCE), None);

    let before = crate::push::history::now();
    toggle(&mut h, DESCRIBE_TITLE);
    assert!(is_on(&h, DESCRIBE_TITLE));
    assert_eq!(h.state().env.setting(options::DESCRIBE.name), Some(1));
    let since = u64::from(h.state().env.setting(options::DESCRIBE_SINCE).unwrap());
    assert!((before..=before + 10).contains(&since), "only what's taken from now on is described by itself");
    assert_eq!(requests(&h), [TrayRequest::SettingsChanged, TrayRequest::SettingsChanged]);
    assert!(h.query_by_label("Provider").is_some() && h.query_by_label_contains("No key is saved").is_some());
    assert!(h.query_by_value("claude-opus-5-5").is_some(), "the default model");
    assert!(h.query_by_label("About $1.39 per 100 screenshots").is_some());

    toggle(&mut h, DESCRIBE_TITLE);
    assert_eq!(h.state().env.setting(options::DESCRIBE.name), Some(0));
    assert!(h.query_by_label("Provider").is_none());
}

#[test]
fn another_provider_has_its_own_default_model_and_cost() {
    let mut h = descriptions_on("settings-describe-provider", |env| env.set_text_setting(options::DESCRIBE_MODEL, "claude-haiku-5-5"));
    h.state().env.set_text_setting(options::DESCRIBE_STATUS, "Old trouble");
    settle(&mut h);
    assert!(h.query_by_label("About $0.03 per 100 screenshots").is_some(), "Haiku's");
    assert!(h.query_by_label_contains("Last problem describing new screenshots: Old trouble").is_some());

    click(&mut h, "OpenAI");
    assert_eq!(h.state().env.setting(options::DESCRIBE_PROVIDER.name), Some(1));
    assert_eq!(h.state().env.text_setting(options::DESCRIBE_MODEL).as_deref(), Some(""), "the other one's models aren't OpenAI's");
    assert_eq!(h.state().env.text_setting(options::DESCRIBE_STATUS).as_deref(), Some(""));
    assert!(h.query_by_value("gpt-6.1-sol").is_some());
    assert!(h.query_by_label("About $0.45 per 100 screenshots").is_some());
    assert!(h.query_by_label_contains("No key is saved. Get one at platform.openai.com/api-keys").is_some(), "a key for each provider");
    assert!(h.query_by_label_contains("Last problem").is_none());

    click(&mut h, "Anthropic");
    assert_eq!(h.state().env.setting(options::DESCRIBE_PROVIDER.name), Some(0));
    assert!(h.query_by_value("claude-opus-5-5").is_some());
    assert!(h.query_by_label_contains("A key is saved").is_some());
}

#[test]
fn the_key_is_kept_in_the_credential_store_and_the_models_are_listed_with_it() {
    let models = vec!["claude-opus-5-5", "claude-sonnet-5-5", "claude-mystery-1"].into_iter().map(|id| Model { id: id.into() }).collect();
    let mut h = tall_settings("settings-describe-key", |env| {
        env.set_setting(options::DESCRIBE.name, 1);
        env.sandboxed().models = Some(Ok(models));
    });
    open(&mut h, Section::Library);
    assert!(!is_enabled(&h, "Save"), "nothing typed yet");
    assert!(!is_enabled(&h, "Test"), "no key to try");
    assert!(!is_enabled(&h, "Describe the library…"));
    assert!(h.query_by_label("Forget").is_none());
    type_into(&mut h, "API key", " sk-ant-123 ");
    click(&mut h, "Save");
    settle(&mut h);
    assert_eq!(h.state().env.sandboxed().secrets.get("describe-anthropic").map(String::as_str), Some("sk-ant-123"));
    assert!(h.query_by_label_contains("A key is saved").is_some() && h.query_by_label("Forget").is_some());
    let kept = h.state().env.text_setting(options::DESTINATIONS).unwrap_or_default();
    assert!(!kept.contains("sk-ant"), "never among the settings");
    assert!(is_enabled(&h, "Test") && is_enabled(&h, "Describe the library…"));
    assert!(h.query_by_label_contains("Loading the models").is_none());

    // The drop-down has what the provider lists, and the choice is remembered.
    h.get_by_value("claude-opus-5-5").click();
    settle(&mut h);
    assert!(h.query_by_label("claude-sonnet-5-5").is_some());
    click(&mut h, "claude-sonnet-5-5");
    assert_eq!(h.state().env.text_setting(options::DESCRIBE_MODEL).as_deref(), Some("claude-sonnet-5-5"));
    assert!(h.query_by_label("About $0.69 per 100 screenshots").is_some());
    h.get_by_value("claude-sonnet-5-5").click();
    settle(&mut h);
    click(&mut h, "claude-mystery-1");
    assert!(h.query_by_label("Cost unknown for this model").is_some(), "no price in the built-in table");

    click(&mut h, "Forget");
    settle(&mut h);
    assert!(h.state().env.sandboxed().secrets.is_empty());
    assert!(h.query_by_label_contains("No key is saved").is_some() && !is_enabled(&h, "Test"));
}

#[test]
fn a_new_key_clears_what_stopped_the_describing() {
    let mut h = descriptions_on("settings-describe-status", |env| env.set_text_setting(options::DESCRIBE_STATUS, "The key wasn't accepted by Anthropic"));
    assert!(h.query_by_label("Last problem describing new screenshots: The key wasn't accepted by Anthropic").is_some());
    type_into(&mut h, "API key", "sk-ant-new");
    click(&mut h, "Save");
    settle(&mut h);
    assert!(h.query_by_label_contains("Last problem").is_none());
    assert_eq!(h.state().env.text_setting(options::DESCRIBE_STATUS).as_deref(), Some(""), "the describing carries on");
}

#[test]
fn models_that_couldnt_be_listed_say_why_and_can_be_listed_again() {
    let mut h = descriptions_on("settings-describe-models", |env| env.sandboxed().models = Some(Err("The key wasn't accepted by Anthropic".into())));
    assert!(h.query_by_label("Couldn't list the models: The key wasn't accepted by Anthropic").is_some());
    h.state().env.sandboxed().models = Some(Ok(vec![Model { id: "claude-haiku-5-5".into() }]));
    click(&mut h, "Try again");
    settle(&mut h);
    assert!(h.query_by_label_contains("Couldn't list").is_none());
    h.get_by_value("claude-opus-5-5").click();
    settle(&mut h);
    assert!(h.query_by_label("claude-haiku-5-5").is_some());
    assert!(h.query_by_label("claude-opus-5-5").is_some(), "the one in use stays chosen even if it isn't listed");
}

#[test]
fn test_describes_a_sample_and_says_how_it_went() {
    let mut h = descriptions_on("settings-describe-test", |_| {});
    click(&mut h, "Test");
    settle(&mut h);
    assert!(h.query_by_label("It works. claude-opus-5-5 said: A sample, described by claude-opus-5-5").is_some());
    h.state().env.sandboxed().sample_description = Some(Err("The key wasn't accepted by Anthropic".into()));
    click(&mut h, "Test");
    settle(&mut h);
    assert!(h.query_by_label("The key wasn't accepted by Anthropic").is_some() && h.query_by_label_contains("It works").is_none());
}

#[test]
fn describing_the_library_says_what_it_comes_to_then_shows_progress_and_stops() {
    let mut h = descriptions_on("settings-describe-library", |env| {
        shots(env, &["Screenshot a.png", "Screenshot b.png", "Screenshot c.png", "Recording d.mp4", "Recording e.gif"], &["Screenshot c.png"]);
    });
    click(&mut h, "Describe the library…");
    assert!(h.query_by_label("2 screenshots, about $0.03 — Describe them?").is_some(), "not the one described, not the recordings");
    assert!(h.state().env.sandboxed().describing.is_none(), "nothing is sent until it's agreed to");
    click(&mut h, "Cancel");
    assert!(h.query_by_label("Describe the library…").is_some() && h.query_by_label_contains("Describe them?").is_none());

    click(&mut h, "Describe the library…");
    click(&mut h, "Describe");
    {
        let sandbox = h.state().env.sandboxed();
        let job = sandbox.describing.as_ref().expect("started");
        assert_eq!((job.provider, job.model.as_str(), job.files.len()), (Provider::Anthropic, "claude-opus-5-5", 2));
    }
    assert!(h.query_by_label("Described 0 of 2").is_some() && h.query_by_label("Stop").is_some());
    let send = |h: &Harness<SettingsApp>, event| h.state().env.sandboxed().describing.as_ref().unwrap().events.send(event).unwrap();
    let first = h.state().env.dir.join("Screenshot b.png");
    send(&h, Event::Described(first));
    settle(&mut h);
    assert!(h.query_by_label("Described 1 of 2").is_some());

    click(&mut h, "Stop");
    assert!(h.state().env.sandboxed().describing.as_ref().unwrap().stop.load(std::sync::atomic::Ordering::Relaxed));
    assert!(!is_enabled(&h, "Stopping…"));
    send(&h, Event::Finished(None));
    settle(&mut h);
    assert!(h.query_by_label("Stopped after 1 of 2").is_some());
    assert!(is_enabled(&h, "Describe the library…"), "it can be run again to carry on");
}

#[test]
fn describing_the_library_says_how_it_ended() {
    let mut h = descriptions_on("settings-describe-library-end", |env| shots(env, &["Screenshot a.png", "Screenshot b.png", "Screenshot c.png"], &[]));
    let run = |h: &mut Harness<SettingsApp>, events: Vec<Event>| {
        click(h, "Describe the library…");
        assert!(h.query_by_label("3 screenshots, about $0.04 — Describe them?").is_some());
        click(h, "Describe");
        for event in events {
            h.state().env.sandboxed().describing.as_ref().unwrap().events.send(event).unwrap();
        }
        settle(h);
    };
    let file = |name: &str| std::path::PathBuf::from(name);
    run(&mut h, vec![Event::Described(file("a")), Event::Skipped(file("b"), "Anthropic declined to describe it".into()), Event::Described(file("c")), Event::Finished(None)]);
    assert!(h.query_by_label("Described 2 screenshots, 1 couldn't be").is_some());
    run(&mut h, vec![Event::Described(file("a")), Event::Finished(Some("Your Anthropic account is out of credit".into()))]);
    assert!(h.query_by_label("Stopped after 1 of 3: Your Anthropic account is out of credit").is_some());
}

#[test]
fn nothing_to_describe_is_said_not_offered() {
    let mut h = descriptions_on("settings-describe-nothing", |env| shots(env, &["Screenshot a.png", "Recording b.mp4"], &["Screenshot a.png"]));
    click(&mut h, "Describe the library…");
    assert!(h.query_by_label("Every screenshot has a description already").is_some());
    assert!(h.query_by_label_contains("Describe them?").is_none());
}

#[test]
fn the_library_estimate_is_unknown_for_a_model_without_a_price() {
    let mut h = descriptions_on("settings-describe-unknown", |env| {
        env.set_text_setting(options::DESCRIBE_MODEL, "claude-mystery-1");
        shots(env, &["Screenshot a.png"], &[]);
    });
    click(&mut h, "Describe the library…");
    assert!(h.query_by_label("1 screenshot, cost unknown for this model — Describe them?").is_some());
}

/// The card, as the Settings window shows it, on Linux.
#[cfg(target_os = "linux")]
mod description_snapshots {
    use super::*;

    #[test]
    fn descriptions() {
        let _gpu = super::super::tests::gpu();
        let mut env = Env::sandbox(tests::sandbox_dir("snap-settings-descriptions"));
        env.tray_app = true;
        env.set_setting(options::DESCRIBE.name, 1);
        env.sandboxed().secrets.insert("describe-anthropic".into(), "sk-ant-saved".into());
        env.sandboxed().models = Some(Ok(["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-1"].into_iter().map(|id| Model { id: id.into() }).collect()));
        // 340 screenshots, 10 of them described.
        for i in 0..340 {
            let name = format!("Screenshot 2026-10-{:02} {:06}.png", i % 28 + 1, i);
            std::fs::write(env.dir.join(&name), b"data").unwrap();
            if i < 10 {
                super::super::search::record_description(&env.dir.join(&name), "Done.", "claude-opus-5-5").unwrap();
            }
        }
        let mut h = Harness::builder()
            .with_size(Vec2::new(800.0, 1250.0))
            .with_pixels_per_point(1.0)
            .wgpu()
            .build_eframe(move |cc| SettingsApp::new(&cc.egui_ctx, env));
        settle(&mut h);
        open(&mut h, Section::Library);
        settle(&mut h);
        click(&mut h, "Test");
        settle(&mut h);
        click(&mut h, "Describe the library…");
        h.remove_cursor();
        settle(&mut h);
        h.snapshot("settings_descriptions");
    }

    #[test]
    fn the_models_with_their_costs() {
        let _gpu = super::super::tests::gpu();
        let mut env = Env::sandbox(tests::sandbox_dir("snap-settings-describe-models"));
        env.tray_app = true;
        env.set_setting(options::DESCRIBE.name, 1);
        env.sandboxed().secrets.insert("describe-anthropic".into(), "sk-ant-saved".into());
        let ids = ["claude-fable-5-1", "claude-haiku-4-5-20251001", "claude-haiku-5-5", "claude-opus-4-8", "claude-opus-5-5", "claude-sonnet-4-6", "claude-sonnet-5-5", "claude-mystery-1"];
        env.sandboxed().models = Some(Ok(ids.into_iter().map(|id| Model { id: id.into() }).collect()));
        let mut h = Harness::builder().with_size(Vec2::new(800.0, 1000.0)).with_pixels_per_point(1.0).wgpu().build_eframe(move |cc| SettingsApp::new(&cc.egui_ctx, env));
        settle(&mut h);
        open(&mut h, Section::Library);
        settle(&mut h);
        h.get_by_value("claude-opus-5-5").click();
        h.remove_cursor();
        settle(&mut h);
        assert!(h.query_by_label("$1.39").is_some() && h.query_by_label("$0.35").is_some(), "each with its cost");
        assert!(h.query_by_label("?").is_some(), "one without a known price");
        h.snapshot("settings_describe_models");
    }
}

// Settings → Shortcuts on Linux.

/// A GNOME desktop with its schemas, and someone else's custom shortcut.
fn gnome(env: &mut Env) {
    let mut sandbox = env.sandboxed();
    sandbox.current_desktop = "ubuntu:GNOME".into();
    sandbox.gsettings.gnome = true;
    sandbox.gsettings.add_custom("custom0", "Terminal", "gnome-terminal", "<Control><Alt>t");
}

fn linux_shortcuts(name: &str, setup: impl FnOnce(&mut Env)) -> Harness<'static, SettingsApp> {
    let mut h = settings(name, |env| {
        env.tray_app = false;
        setup(env);
    });
    open(&mut h, Section::Shortcuts);
    h
}

/// Presses `key` (at `physical`) with `modifiers`, as the keyboard would.
fn press(h: &mut Harness<SettingsApp>, key: eframe::egui::Key, physical: Option<eframe::egui::Key>, modifiers: eframe::egui::Modifiers) {
    for pressed in [true, false] {
        h.event(eframe::egui::Event::Key { key, physical_key: physical, pressed, repeat: false, modifiers });
    }
    settle(h);
}

/// Clicks the Set… button of `action`'s row.
fn set_key(h: &mut Harness<SettingsApp>, action: Action) {
    h.get_all_by_label("Set…").nth(action.index()).unwrap().click();
    settle(h);
}

fn binding(h: &Harness<SettingsApp>, name: &str) -> Option<String> {
    h.state().env.sandboxed().gsettings.custom(name, "binding")
}

fn note(h: &Harness<SettingsApp>) -> Option<String> {
    h.state().note.clone()
}

#[test]
fn elsewhere_shortcuts_are_commands_to_copy() {
    let mut h = linux_shortcuts("settings-shortcuts-other", |env| env.sandboxed().current_desktop = "KDE".into());
    assert!(h.query_by_label("/usr/bin/rsnip --region").is_some());
    assert!(h.query_by_label_contains("KDE Plasma").is_some(), "how to add them");
    h.get_all_by_label_contains("Copy").nth(Action::Record.index()).unwrap().click();
    settle(&mut h);
    assert_eq!(h.state().env.sandboxed().copied.as_deref(), Some("/usr/bin/rsnip --record"));
    assert!(h.state().env.sandboxed().gsettings.calls.is_empty(), "GNOME's settings aren't asked for");
}

#[test]
fn gnome_without_its_schemas_gets_the_commands_and_why() {
    let h = linux_shortcuts("settings-shortcuts-no-schemas", |env| {
        gnome(env);
        env.sandboxed().gsettings.gnome = false;
    });
    assert!(h.query_by_label_contains("Couldn't read GNOME's keyboard shortcuts").is_some());
    assert!(h.query_by_label("/usr/bin/rsnip --text").is_some());
}

#[test]
fn gnome_shortcuts_are_recorded_here_and_saved_in_gnomes_settings() {
    use eframe::egui::{Key, Modifiers};
    let mut h = linux_shortcuts("settings-shortcuts-gnome", gnome);
    assert_eq!(h.get_all_by_label("None").count(), shortcuts::COUNT, "RSnip has none yet");
    assert!(h.query_by_label("Scrolling capture (X11)").is_some());

    set_key(&mut h, Action::Region);
    assert!(note(&h).is_some_and(|n| n.contains("Press the new shortcut for capture region")));
    press(&mut h, Key::Num4, Some(Key::Num4), Modifiers::SHIFT | Modifiers::CTRL);
    assert_eq!(binding(&h, "rsnip0").as_deref(), Some("<Shift><Control>4"));
    assert_eq!(h.state().env.sandboxed().gsettings.custom("rsnip0", "command").as_deref(), Some("/usr/bin/rsnip --region"));
    assert!(h.query_by_label("Ctrl+Shift+4").is_some(), "shown as it was read back");
    assert_eq!(note(&h).as_deref(), Some("Ctrl+Shift+4 now runs capture region."));

    // A typing key alone isn't a shortcut; it waits for another, and Esc cancels.
    set_key(&mut h, Action::Full);
    press(&mut h, Key::A, Some(Key::A), Modifiers::NONE);
    assert!(note(&h).is_some_and(|n| n.contains("Hold Ctrl, Alt or Super")));
    assert!(h.query_by_label("Press the keys…").is_some(), "still waiting");
    press(&mut h, Key::Escape, Some(Key::Escape), Modifiers::NONE);
    assert!(h.query_by_label("Press the keys…").is_none());
    assert_eq!(binding(&h, "rsnip1"), None);

    // Super isn't among egui's modifiers, so it's followed by its own key presses.
    set_key(&mut h, Action::Record);
    h.event(eframe::egui::Event::Key { key: Key::SuperLeft, physical_key: Some(Key::SuperLeft), pressed: true, repeat: false, modifiers: Modifiers::NONE });
    press(&mut h, Key::R, Some(Key::R), Modifiers::NONE);
    assert_eq!(binding(&h, "rsnip1").as_deref(), Some("<Super>r"));

    // The region's key, given to recording, moves.
    set_key(&mut h, Action::Record);
    press(&mut h, Key::Num4, Some(Key::Num4), Modifiers::SHIFT | Modifiers::CTRL);
    assert_eq!(binding(&h, "rsnip1").as_deref(), Some("<Shift><Control>4"));
    assert_eq!(binding(&h, "rsnip0"), None);
    assert_eq!(note(&h).as_deref(), Some("Ctrl+Shift+4 now runs record screen area, instead of capture region."));

    h.get_all_by_label("Clear").nth(Action::Record.index()).unwrap().click();
    settle(&mut h);
    let sandbox = h.state().env.sandboxed();
    assert_eq!(sandbox.gsettings.list(), [format!("{}custom0/", gnome_keys::BASE)], "only someone else's is left");
    assert!(sandbox.gsettings.changes_to("custom0").is_empty(), "and it was never changed");
}

#[test]
fn print_screen_is_taken_from_gnomes_screenshot_tool_and_given_back() {
    let mut h = linux_shortcuts("settings-shortcuts-print", gnome);
    assert!(!is_on(&h, "Use Print Screen for RSnip"));
    toggle(&mut h, "Use Print Screen for RSnip");
    assert!(is_on(&h, "Use Print Screen for RSnip"));
    assert_eq!(binding(&h, "rsnip0").as_deref(), Some("Print"), "a region capture by default");
    assert!(h.state().env.sandboxed().gsettings.screenshot_keys().is_empty());
    assert_eq!(h.state().env.text_setting(options::GNOME_SCREENSHOT_KEYS).as_deref(), Some("['Print']"), "to give back");
    assert!(h.query_by_label("PrtScn").is_some());

    // Another action for it.
    // The list's, after the row's.
    h.get_all_by_value("Capture region").last().unwrap().click();
    settle(&mut h);
    h.get_all_by_label("Capture text (OCR)").last().unwrap().click();
    settle(&mut h);
    assert_eq!(h.state().env.setting(options::PRINT_SCREEN_ACTION.name), Some(Action::Text.index() as u32));
    let sandbox = h.state().env.sandboxed();
    assert_eq!(sandbox.gsettings.custom("rsnip1", "command").as_deref(), Some("/usr/bin/rsnip --text"));
    assert_eq!(sandbox.gsettings.custom("rsnip1", "binding").as_deref(), Some("Print"));
    assert_eq!(sandbox.gsettings.custom("rsnip0", "binding"), None);
    drop(sandbox);

    toggle(&mut h, "Use Print Screen for RSnip");
    assert!(!is_on(&h, "Use Print Screen for RSnip"));
    assert_eq!(h.state().env.sandboxed().gsettings.screenshot_keys(), ["Print"], "GNOME's again");
    assert_eq!(h.state().env.text_setting(options::GNOME_SCREENSHOT_KEYS).as_deref(), Some(""));
    assert_eq!(h.state().env.sandboxed().gsettings.list().len(), 1, "RSnip's shortcut for it is gone");
    // Turned on again, it's for the action chosen last.
    toggle(&mut h, "Use Print Screen for RSnip");
    assert_eq!(h.state().env.sandboxed().gsettings.custom("rsnip0", "command").as_deref(), Some("/usr/bin/rsnip --text"));
}

#[test]
fn gnome_keeping_print_screen_too_and_shared_keys_are_flagged() {
    let mut h = linux_shortcuts("settings-shortcuts-gnome-problems", |env| {
        gnome(env);
        let fake = &mut env.sandboxed().gsettings;
        // Made by hand, so both run RSnip.
        fake.add_custom("custom1", "Region", "rsnip --region", "Print");
        fake.add_custom("custom2", "Text", "rsnip --text", "<Control><Alt>t");
        fake.add_custom("custom3", "Last", "rsnip --last", "<Ctrl><Alt>T");
    });
    assert!(h.query_by_label_contains("GNOME also opens its own screenshot tool").is_some(), "GNOME's default still has Print Screen");
    assert!(h.query_by_label("Ctrl+Alt+T is set for both Capture last region and capture text (ocr); GNOME runs only one of them.").is_some());
    click(&mut h, "Take Print Screen from it");
    assert!(h.state().env.sandboxed().gsettings.screenshot_keys().is_empty());
    assert!(h.query_by_label_contains("GNOME also opens its own screenshot tool").is_none());
    assert!(h.state().env.sandboxed().gsettings.changes_to("custom0").is_empty());
}

// Settings → Shortcuts on macOS.

/// The macOS page, with scrolling capture (so each action has its row, in order).
fn mac_shortcuts(name: &str, setup: impl FnOnce(&mut Env)) -> Harness<'static, SettingsApp> {
    let mut h = settings(name, |env| {
        env.tray_app = false;
        env.mac_shortcuts = true;
        env.scroll_capture = true;
        setup(env);
    });
    open(&mut h, Section::Shortcuts);
    h
}

fn mac_table(h: &Harness<SettingsApp>) -> shortcuts::Table {
    shortcuts::mac::load(|name| h.state().env.setting(name))
}

fn relay(h: &Harness<SettingsApp>) -> shortcuts::mac::Relay {
    shortcuts::mac::Relay::new(h.state().env.key_relay_dir.clone())
}

fn waiting(h: &Harness<SettingsApp>) -> bool {
    relay(h).waiting(std::time::SystemTime::now())
}

#[test]
fn mac_shortcuts_are_recorded_here_and_all_stored() {
    use eframe::egui::{Key, Modifiers};
    use shortcuts::mac::{name, COMMAND, CONTROL, OPTION, REGION, SHIFT};
    let mut h = mac_shortcuts("settings-shortcuts-mac", |_| {});
    assert!(h.query_by_label(&name(REGION)).is_some(), "the default");
    assert_eq!(h.get_all_by_label("None").count(), shortcuts::COUNT - 1);
    assert!(h.query_by_label_contains("even with the library closed").is_some());
    assert!(h.query_by_label_contains("Shift-Command-3, Shift-Command-4 and Shift-Command-5").is_some(), "macOS's own");
    assert!(h.query_by_label_contains("isn't in the menu bar").is_none(), "it's running");
    assert!(h.state().env.setting(Action::Region.setting()).is_none(), "nothing stored until something changes");

    set_key(&mut h, Action::Full);
    assert_eq!(note(&h).as_deref(), Some("Press the new shortcut for capture all screens (Esc cancels)."));
    assert!(waiting(&h), "the icon hands over keys it holds");
    // Shift only types: it waits for another.
    press(&mut h, Key::A, Some(Key::A), Modifiers::SHIFT);
    assert!(note(&h).is_some_and(|n| n.contains("typing")));
    assert!(h.query_by_label("Press the keys…").is_some(), "still waiting");
    press(&mut h, Key::F, Some(Key::F), Modifiers::MAC_CMD | Modifiers::ALT);
    assert!(h.query_by_label("Press the keys…").is_none());
    assert!(!waiting(&h), "done waiting");
    let full = 0x46 | OPTION | COMMAND;
    assert!(h.query_by_label(&name(full)).is_some());
    assert_eq!(note(&h), Some(format!("{} now runs capture all screens.", name(full))));
    assert_eq!(mac_table(&h), [REGION, full, 0, 0, 0, 0]);
    for action in Action::ALL {
        assert!(h.state().env.setting(action.setting()).is_some(), "{action:?} stored, so the default doesn't come back");
    }

    // The region's key, pressed where Shift makes 2 an @, goes to recording.
    set_key(&mut h, Action::Record);
    press(&mut h, Key::Quote, Some(Key::Num2), Modifiers::SHIFT | Modifiers::MAC_CMD);
    assert_eq!(mac_table(&h), [0, full, 0, 0, REGION, 0]);
    assert_eq!(note(&h), Some(format!("{} now runs record screen area, instead of capture region.", name(REGION))));

    // A function key alone will do.
    set_key(&mut h, Action::Text);
    press(&mut h, Key::F5, Some(Key::F5), Modifiers::NONE);
    set_key(&mut h, Action::Last);
    press(&mut h, Key::ArrowLeft, Some(Key::ArrowLeft), Modifiers::CTRL | Modifiers::SHIFT);
    assert_eq!(mac_table(&h), [0, full, 0x25 | CONTROL | SHIFT, 0, REGION, 0x74]);
    assert!(h.query_by_label(&name(0x25 | CONTROL | SHIFT)).is_some() && h.query_by_label("F5").is_some());

    // Esc cancels, leaving it as it was.
    set_key(&mut h, Action::Last);
    press(&mut h, Key::Escape, Some(Key::Escape), Modifiers::NONE);
    assert!(h.query_by_label("Press the keys…").is_none());
    assert_eq!(note(&h), None);
    assert!(!waiting(&h));
    assert_eq!(mac_table(&h)[Action::Last.index()], 0x25 | CONTROL | SHIFT);

    h.get_all_by_label("Clear").nth(Action::Record.index()).unwrap().click();
    settle(&mut h);
    assert_eq!(mac_table(&h), [0, full, 0x25 | CONTROL | SHIFT, 0, 0, 0x74]);
    assert_eq!(note(&h).as_deref(), Some("Record screen area has no shortcut now."));
    for action in [Action::Full, Action::Last, Action::Text] {
        h.get_all_by_label("Clear").nth(action.index()).unwrap().click();
        settle(&mut h);
    }
    assert_eq!(mac_table(&h), [0; shortcuts::COUNT], "all cleared, and the default stays away");
}

#[test]
fn a_key_thats_already_a_shortcut_comes_from_the_menu_bar_icon() {
    let mut h = mac_shortcuts("settings-shortcuts-mac-relay", |_| {});
    set_key(&mut h, Action::Full);
    // Shift-Command-2 is the region's, so macOS gives it to the icon, which hands it over (see `tray_mac`).
    assert!(relay(&h).hand_over(shortcuts::mac::REGION, std::time::SystemTime::now()));
    settle(&mut h);
    assert_eq!(mac_table(&h), [0, shortcuts::mac::REGION, 0, 0, 0, 0]);
    assert_eq!(note(&h), Some(format!("{} now runs capture all screens, instead of capture region.", shortcuts::mac::name(shortcuts::mac::REGION))));
    assert_eq!(relay(&h).take(), None, "taken");

    // Cancelling, or going to another section, stops the icon handing keys over.
    set_key(&mut h, Action::Text);
    assert!(waiting(&h));
    click(&mut h, "Cancel");
    assert!(!waiting(&h));
    set_key(&mut h, Action::Text);
    open(&mut h, Section::General);
    assert!(!waiting(&h));
}

#[test]
fn mac_shortcuts_say_when_the_icon_isnt_running_and_leave_out_scrolling_without_it() {
    let mut h = mac_shortcuts("settings-shortcuts-mac-stopped", |env| {
        env.scroll_capture = false;
        env.sandboxed().tray_running = false;
    });
    assert!(h.query_by_label("Scrolling capture").is_none());
    assert!(h.query_by_label("Capture text (OCR)").is_some());
    assert!(h.query_by_label_contains("isn't in the menu bar").is_some());
    h.get_by_label_contains("Start RSnip").click();
    settle(&mut h);
    assert_eq!(h.state().env.sandboxed().trays_started, 1);
}

#[test]
fn mac_shortcuts_warn_of_keys_macos_refused_the_icon() {
    use eframe::egui::{Key, Modifiers};
    use shortcuts::mac::{name, COMMAND, OPTION, REGION};
    let mut h = mac_shortcuts("settings-shortcuts-mac-refused", |_| {});
    let taken = |key| format!("{} is taken by another app or by macOS, so it doesn't run", name(key));
    assert!(h.query_by_label_contains("is taken by another app").is_none(), "the icon held them all");

    // Another app has Shift-Command-2; Option-Command-F was refused too, but isn't stored now.
    let full = 0x46 | OPTION | COMMAND;
    relay(&h).set_refused(&[REGION, full]);
    settle(&mut h);
    assert!(h.query_by_label(&format!("{} capture region: give it another key.", taken(REGION))).is_some());
    assert!(h.query_by_label_contains(&taken(full)).is_none(), "a key no longer stored");

    // Set for capture all screens, it's warned of there too, until the icon holds it.
    set_key(&mut h, Action::Full);
    press(&mut h, Key::F, Some(Key::F), Modifiers::MAC_CMD | Modifiers::ALT);
    assert!(h.query_by_label(&format!("{} capture all screens: give it another key.", taken(full))).is_some());
    relay(&h).set_refused(&[REGION]);
    settle(&mut h);
    assert!(h.query_by_label_contains(&taken(full)).is_none());
    assert!(h.query_by_label_contains(&taken(REGION)).is_some());

    // Without the icon, nothing it said lingers: the page says it isn't running instead.
    h.state().env.sandboxed().tray_running = false;
    settle(&mut h);
    assert!(h.query_by_label_contains("is taken by another app").is_none());
    assert!(h.query_by_label_contains("isn't in the menu bar").is_some());
    h.state().env.sandboxed().tray_running = true;
    relay(&h).set_refused(&[]);
    settle(&mut h);
    assert!(h.query_by_label_contains("is taken by another app").is_none(), "it holds them all now");
}

#[test]
fn every_mac_shortcuts_name_shows_in_the_settings_fonts() {
    use eframe::egui::FontId;
    use shortcuts::mac::{refusal, COMMAND, CONTROL, OPTION, SHIFT};
    let h = mac_shortcuts("settings-shortcuts-mac-fonts", |_| {});
    // In key caps (monospaced), and in the note above them.
    let mut text: String = shortcuts::mac::KEYS.iter().map(|k| shortcuts::mac::name(k.0 | CONTROL | OPTION | SHIFT | COMMAND)).collect();
    text.extend([refusal(0x41).unwrap(), refusal(0x41 | SHIFT).unwrap()]);
    for font in [FontId::monospace(14.0), FontId::proportional(14.0)] {
        let missing: Vec<char> = text.chars().filter(|&c| !h.ctx.fonts_mut(|f| f.has_glyph(&font, c))).collect();
        assert!(missing.is_empty(), "{:?} lacks {missing:?}", font.family);
    }
}

#[test]
fn mac_shared_keys_are_flagged() {
    let h = mac_shortcuts("settings-shortcuts-mac-shared", |env| {
        // Edited by hand.
        env.set_setting(Action::Region.setting(), shortcuts::mac::REGION);
        env.set_setting(Action::Text.setting(), shortcuts::mac::REGION);
    });
    assert!(h.query_by_label(&format!("{} is set for both Capture region and capture text (ocr); only one of them will run.", shortcuts::mac::name(shortcuts::mac::REGION))).is_some());
}
