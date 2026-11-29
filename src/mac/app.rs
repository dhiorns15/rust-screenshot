//! How each of RSnip's windows behaves as a macOS app: the activation policy for its role (only
//! the library and Settings have a Dock icon; the picker, the capture panel, the camera's bubble
//! and pins are accessory windows, without one or a menu bar of their own), and window helpers
//! reached through eframe's AppKit handle (level, collection behaviour, frame), as eframe's own
//! `native/macos.rs` does.
//!
//! winit has its own objc2 (0.5), so the `NSWindow` is reached through the raw `NSView` pointer in
//! the window handle, not through winit's types; the activation policy is set through winit's
//! event loop builder, so winit makes the app that way as it starts.

use eframe::egui::{Pos2, Rect, Vec2};
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSView, NSWindow, NSWindowAnimationBehavior, NSWindowCollectionBehavior};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::screen::Display;
use crate::gallery::Role;

/// Sets what a window of `role` needs before eframe opens it.
pub fn launch_options(role: Role, options: &mut eframe::NativeOptions) {
    match role {
        // Over everything, for a moment (the picker), or above other windows by the menu bar's
        // icon (the capture panel): no Dock icon or menu bar, but they take the keyboard.
        Role::Picker | Role::CapturePanel => accessory(options, true),
        // A picture kept above other windows, which takes the keyboard (Esc, ⌘C) as it opens, as
        // Windows' does.
        Role::Pin => accessory(options, true),
        // On top of what's being recorded, which keeps the keyboard.
        Role::CameraBubble => accessory(options, false),
        // Regular apps with a Dock icon, as before.
        Role::Library | Role::Settings => {}
    }
}

/// Runs the window's app with the Accessory activation policy: no Dock icon, no menu bar of its
/// own, and not in the app switcher. winit sets it as the app starts, then, if `activate`, makes
/// the app active (ignoring other apps), which gives the window the keyboard once it's shown;
/// otherwise the app that has it keeps it.
fn accessory(options: &mut eframe::NativeOptions, activate: bool) {
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS as _};
    add_to_event_loop(options, move |builder| {
        builder.with_activation_policy(ActivationPolicy::Accessory).with_default_menu(false).with_activate_ignoring_other_apps(activate);
    });
}

/// Keeps `window` (an accessory app's: the capture panel, the camera's bubble) above ordinary
/// windows on every Space, full-screen ones too, and out of ⌘` 's cycle through windows. Done
/// before eframe first shows it (in its creation context). winit has already put it on the
/// floating level, for `with_always_on_top`.
pub fn float(window: &NSWindow) {
    window.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::IgnoresCycle);
}

/// Makes all of `window` (a pin's) `opacity` opaque, from 0 to 1, so what's behind it shows
/// through.
pub fn set_opacity(window: &NSWindow, opacity: f32) {
    window.setAlphaValue(opacity.into());
}

/// A display as the capture panel is placed on it: its frame and the part of it apps' windows go
/// in (without the menu bar and the Dock), in points from the top left of the main display, and
/// its pixels to a point.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Screen {
    pub frame: Rect,
    pub visible: Rect,
    pub scale: f32,
}

/// The displays there are, the main one first; none off the main thread.
pub fn screens() -> Vec<Screen> {
    let Some(mtm) = MainThreadMarker::new() else { return Vec::new() };
    let screens = objc2_app_kit::NSScreen::screens(mtm);
    let Some(main_height) = screens.iter().next().map(|main| main.frame().size.height) else { return Vec::new() };
    screens.iter().map(|screen| Screen { frame: from_appkit(screen.frame(), main_height), visible: from_appkit(screen.visibleFrame(), main_height), scale: screen.backingScaleFactor() as f32 }).collect()
}

/// The mouse pointer, in points from the top left of the main display.
pub fn pointer() -> Pos2 {
    let at = objc2_app_kit::NSEvent::mouseLocation();
    Pos2::new(at.x as f32, (super::screen::main_height() - at.y) as f32)
}

/// `rect` in AppKit's screen coordinates (up from the bottom left of the main display, which is
/// `main_height` points high) as from the top left, downwards.
fn from_appkit(rect: NSRect, main_height: f64) -> Rect {
    let top = main_height - rect.origin.y - rect.size.height;
    Rect::from_min_size(Pos2::new(rect.origin.x as f32, top as f32), Vec2::new(rect.size.width as f32, rect.size.height as f32))
}

/// Where the capture panel goes, `width` points wide, as `capture_panel::Anchor` has it (its
/// bottom right, kept inside the work area 12 points in, and the work area, in pixels; and the
/// scale): just below the menu bar, centred on `under` (the menu-bar icon's bottom middle, or the
/// pointer), on the display that's on (or else the main one). The bottom right goes above the
/// work area, so the panel's top is kept to the top of it and it grows downwards.
pub fn panel_anchor(under: Pos2, screens: &[Screen], width: f32) -> Option<(Pos2, Rect, f32)> {
    let screen = screens.iter().find(|s| s.frame.contains(under)).or(screens.first())?;
    let (work, scale) = (screen.visible, screen.scale);
    let corner = Pos2::new(under.x + width / 2.0, work.top());
    Some((corner * scale, Rect::from_min_max(work.min * scale, work.max * scale), scale))
}

/// Adds `hook` to how eframe makes its event loop, after any hook already there.
fn add_to_event_loop(options: &mut eframe::NativeOptions, hook: impl FnOnce(&mut winit::event_loop::EventLoopBuilder<eframe::UserEvent>) + 'static) {
    let before = options.event_loop_builder.take();
    options.event_loop_builder = Some(Box::new(move |builder| {
        if let Some(before) = before {
            before(builder);
        }
        hook(builder);
    }));
}

/// The `NSWindow` of the window `handle` is for (eframe's `CreationContext` or `Frame`); `None` off
/// the main thread or before there's a window.
pub fn ns_window(handle: &impl HasWindowHandle) -> Option<Retained<NSWindow>> {
    MainThreadMarker::new()?;
    let RawWindowHandle::AppKit(appkit) = handle.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: on the main thread, the handle's view is the window's, alive as long as it is.
    let view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    view.window()
}

/// This app's window titled `title`, for a window eframe doesn't hand over (another viewport's);
/// `None` off the main thread or if there's none.
pub fn window_titled(title: &str) -> Option<Retained<NSWindow>> {
    let mtm = MainThreadMarker::new()?;
    objc2_app_kit::NSApplication::sharedApplication(mtm).windows().iter().find(|w| w.title().to_string() == title)
}

/// `viewport` made a borderless window over all of `display`, as near as eframe can say it before
/// `cover` puts it exactly there.
pub fn covering(viewport: eframe::egui::ViewportBuilder, display: &Display) -> eframe::egui::ViewportBuilder {
    let f = display.frame;
    let mut viewport = viewport
        .with_decorations(false)
        .with_resizable(false)
        .with_has_shadow(false)
        .with_clamp_size_to_monitor_size(false)
        .with_position([f.x as f32, f.y as f32])
        .with_inner_size([f.width as f32, f.height as f32])
        .with_window_level(eframe::egui::WindowLevel::AlwaysOnTop);
    // Native full screen would slide it into a Space of its own.
    viewport.fullscreen = None;
    viewport
}

/// Puts `window` over all of `display`, the menu bar and the Dock too, on every Space and without
/// an animation or shadow. Done before eframe first shows it (in its creation context), so it
/// doesn't move. It has the keyboard once shown because winit made the app active as it started
/// (see `accessory`).
pub fn cover(window: &NSWindow, display: &Display) {
    // Above the menu bar (24) and the Dock (20), as a screen saver is.
    window.setLevel(objc2_app_kit::NSScreenSaverWindowLevel);
    window.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::Stationary | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::IgnoresCycle);
    window.setHasShadow(false);
    window.setAnimationBehavior(NSWindowAnimationBehavior::None);
    window.setFrame_display(appkit_frame(display, super::screen::main_height()), false);
}

/// `display`'s frame as AppKit has it: from the bottom left of the main display, `main_height`
/// points high, upwards (CoreGraphics goes from its top left, downwards).
fn appkit_frame(display: &Display, main_height: f64) -> NSRect {
    let f = display.frame;
    NSRect::new(NSPoint::new(f.x, main_height - f.y - f.height), NSSize::new(f.width, f.height))
}

/// How far down from the top of `window`'s screen the camera housing (a MacBook's notch) reaches,
/// in points; 0 where there's none.
pub fn notch_height(window: &NSWindow) -> f32 {
    window.screen().map_or(0.0, |screen| screen.safeAreaInsets().top as f32)
}

#[cfg(test)]
mod tests {
    use super::super::screen::Frame;
    use super::*;

    #[test]
    fn turns_a_displays_frame_upside_down_for_appkit() {
        let display = |x, y, width, height| Display { id: 1, frame: Frame { x, y, width, height }, scale: 2.0, pixels: (0, 0) };
        let main = display(0.0, 0.0, 1512.0, 982.0);
        assert_eq!(appkit_frame(&main, 982.0), NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1512.0, 982.0)));
        // To the left and 200 points higher, so its top is 200 above the main display's.
        let left = display(-1920.0, -200.0, 1920.0, 1080.0);
        assert_eq!(appkit_frame(&left, 982.0), NSRect::new(NSPoint::new(-1920.0, 102.0), NSSize::new(1920.0, 1080.0)));
        let below = display(100.0, 982.0, 1280.0, 720.0);
        assert_eq!(appkit_frame(&below, 982.0).origin, NSPoint::new(100.0, -720.0));
    }

    #[test]
    fn keeps_a_hook_already_on_the_event_loop() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let ran = Arc::new(AtomicBool::new(false));
        let earlier = ran.clone();
        let mut options = eframe::NativeOptions { event_loop_builder: Some(Box::new(move |_| earlier.store(true, Ordering::Relaxed))), ..Default::default() };
        launch_options(Role::Picker, &mut options);
        let mut builder = winit::event_loop::EventLoop::<eframe::UserEvent>::with_user_event();
        (options.event_loop_builder.take().expect("a hook"))(&mut builder);
        assert!(ran.load(Ordering::Relaxed), "the earlier hook ran too");
        let mut library = eframe::NativeOptions::default();
        launch_options(Role::Library, &mut library);
        assert!(library.event_loop_builder.is_none(), "the library is a regular app");
    }
}
