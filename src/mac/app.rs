//! How each of RSnip's windows behaves as a macOS app: the activation policy for its role (only
//! the library and Settings have a Dock icon; the rest are accessory windows, without one or a menu
//! bar of their own), and window helpers reached through eframe's AppKit handle (level, collection
//! behaviour, frame), as eframe's own `native/macos.rs` does. P8 adds the capture panel and the
//! camera's bubble.
//!
//! winit has its own objc2 (0.5), so the `NSWindow` is reached through the raw `NSView` pointer in
//! the window handle, not through winit's types. RSnip doesn't depend on winit itself, so the
//! activation policy is set on `NSApplication` rather than through winit's event loop builder.

use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSView, NSWindow, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::screen::Display;
use crate::gallery::Role;

/// Sets what a window of `role` needs before eframe opens it.
pub fn launch_options(role: Role, options: &mut eframe::NativeOptions) {
    match role {
        // Over everything, for a moment: no Dock icon or menu bar, but it takes the keyboard.
        Role::Picker => accessory(options),
        // Regular apps with a Dock icon, as before.
        Role::Library | Role::Settings | Role::CapturePanel | Role::CameraBubble => {}
    }
}

/// Runs the window's app with the Accessory activation policy: no Dock icon, no menu bar of its
/// own. It's set now, which RSnip.app keeps, and again as eframe makes the window: winit makes an
/// app that isn't in a bundle a regular one as it starts.
fn accessory(options: &mut eframe::NativeOptions) {
    set_policy(NSApplicationActivationPolicy::Accessory);
    add_to_window(options, |viewport| {
        set_policy(NSApplicationActivationPolicy::Accessory);
        viewport
    });
}

/// Sets how this app shows in the Dock and menu bar, if this is the main thread.
fn set_policy(policy: NSApplicationActivationPolicy) {
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).setActivationPolicy(policy);
    }
}

/// Adds `hook` to how eframe makes its window, after any hook already there. eframe runs it once
/// the app has started, just before it makes the window.
fn add_to_window(options: &mut eframe::NativeOptions, hook: impl FnOnce(eframe::egui::ViewportBuilder) -> eframe::egui::ViewportBuilder + 'static) {
    let before = options.window_builder.take();
    options.window_builder = Some(Box::new(move |viewport| {
        let viewport = match before {
            Some(before) => before(viewport),
            None => viewport,
        };
        hook(viewport)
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
/// an animation, and makes RSnip the active app so the window has the keyboard once it's shown.
/// Done before eframe first shows it (in its creation context), so it doesn't move.
pub fn cover(window: &NSWindow, display: &Display) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    window.setStyleMask(NSWindowStyleMask::Borderless);
    // Above the menu bar (24) and the Dock (20), as a screen saver is.
    window.setLevel(objc2_app_kit::NSScreenSaverWindowLevel);
    window.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::Stationary | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::IgnoresCycle);
    window.setHasShadow(false);
    window.setAnimationBehavior(NSWindowAnimationBehavior::None);
    window.setFrame_display(appkit_frame(display, super::screen::main_height()), false);
    NSApplication::sharedApplication(mtm).activate();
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
    fn keeps_a_hook_already_on_the_window() {
        let mut options = eframe::NativeOptions { window_builder: Some(Box::new(|viewport| viewport.with_title("earlier"))), ..Default::default() };
        launch_options(Role::Picker, &mut options);
        let viewport = (options.window_builder.take().expect("a hook"))(eframe::egui::ViewportBuilder::default());
        assert_eq!(viewport.title.as_deref(), Some("earlier"), "the earlier hook ran too");
        let mut library = eframe::NativeOptions::default();
        launch_options(Role::Library, &mut library);
        assert!(library.window_builder.is_none(), "the library is a regular app");
    }
}
