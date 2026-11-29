//! The menu-bar icon: an `NSStatusItem` showing RSnip's mark as a template image (so macOS tints
//! it for a light or dark menu bar), with a red dot while recording. What a click on it does, and
//! what its menu has, are its owner's (see `gallery::background::tray_mac`); here is the AppKit
//! side, all on the main thread.
//!
//! AppKit's events are handled on the main thread, so the background process runs its command
//! loop on a thread of its own beside them (see `beside_app`), and asks for what it wants done to
//! the icon through `on_main`.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBitmapImageRep, NSColor, NSCompositingOperation, NSEventMask, NSEventModifierFlags, NSEventType, NSImage, NSMenu, NSMenuItem, NSRectFillUsingOperation,
    NSSquareStatusItemLength, NSStatusBar, NSStatusItem,
};
use objc2_foundation::{ns_string, NSDate, NSDefaultRunLoopMode, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};

use crate::icon_art::{self, MENU_BAR_POINTS};

/// How far below the icon its menu opens, in points.
const MENU_GAP: f64 = 4.0;

/// An entry in the icon's menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Entry {
    /// Its label, and which it is (given back to `Behaviour::chose`).
    Item(&'static str, usize),
    Separator,
}

/// How the icon was clicked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Click {
    Plain,
    /// With the right button, or with Control held: the menu, as everywhere on macOS.
    Secondary,
}

impl Click {
    /// The click an event of `kind` is, with `modifiers` held.
    fn of(kind: NSEventType, modifiers: NSEventModifierFlags) -> Click {
        let right = kind == NSEventType::RightMouseDown || kind == NSEventType::RightMouseUp;
        if right || modifiers.contains(NSEventModifierFlags::Control) { Click::Secondary } else { Click::Plain }
    }
}

/// What the icon does, from its owner. Called on the main thread, with whether it's showing that
/// RSnip is recording (see `set_recording`).
pub trait Behaviour {
    /// It was clicked; `under` is the middle of its bottom edge, in points from the top left of the
    /// main display. True to open the menu.
    fn clicked(&self, click: Click, recording: bool, under: (i32, i32)) -> bool;
    /// What its menu has, as it opens.
    fn menu(&self, recording: bool) -> Vec<Entry>;
    /// The menu's item `which` was chosen.
    fn chose(&self, which: usize);
    /// What it says when the pointer rests on it.
    fn tool_tip(&self, recording: bool) -> &'static str;
}

/// Whether AppKit runs on the main thread for the icon (see `beside_app`), and if not, why not.
static APP: AtomicU8 = AtomicU8::new(NOT_STARTED);
const NOT_STARTED: u8 = 0;
const RUNNING: u8 = 1;
const NO_WINDOW_SERVER: u8 = 2;
const STOPPED: u8 = 3;

/// How long the main thread has to notice that the work beside it is done, before RSnip leaves
/// anyway (see `leave_if_stuck`).
const LEAVE: Duration = Duration::from_secs(3);

/// Runs `work` on a thread of its own while this thread, the main one, handles AppKit's events for
/// the icon, as an accessory app (no Dock icon or menu bar of its own), and returns once `work`
/// has. False, without running `work`, off the main thread or where there's no window server
/// (RSnip started over SSH, say): the caller does the work itself then, and there's no icon.
pub fn beside_app(work: impl FnOnce() + Send + 'static) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    if APP.load(Ordering::Relaxed) != NOT_STARTED {
        return false;
    }
    if !window_server() {
        APP.store(NO_WINDOW_SERVER, Ordering::Relaxed);
        return false;
    }
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    APP.store(RUNNING, Ordering::Relaxed);
    // RSnip's shortcuts are registered on this thread through `on_main` (see `hotkeys`), and their
    // presses come in among the events below. The system's picker of what to record is shown from
    // the background thread the same way (see `share_picker`).
    let work = move || {
        work();
        leave_if_stuck();
    };
    let worker = std::thread::Builder::new().name("background".into()).spawn(work).expect("a thread for RSnip in the background");
    // Events as they come, and what's put on the main queue; every quarter of a second it looks
    // whether `work` is done.
    while !worker.is_finished() {
        autoreleasepool(|_| {
            let soon = NSDate::dateWithTimeIntervalSinceNow(0.25);
            // SAFETY: the run loop mode is AppKit's own constant.
            let event = unsafe { app.nextEventMatchingMask_untilDate_inMode_dequeue(NSEventMask::Any, Some(&soon), NSDefaultRunLoopMode, true) };
            if let Some(event) = event {
                app.sendEvent(&event);
            }
        });
    }
    APP.store(STOPPED, Ordering::Relaxed);
    remove(mtm);
    if let Err(panic) = worker.join() {
        std::panic::resume_unwind(panic);
    }
    true
}

/// Ends RSnip if the main thread is still inside AppKit `LEAVE` after the work beside it was done.
/// AppKit can keep the thread in one event for as long as it likes: following a mouse button
/// pressed on the icon and never let go, it once kept it for hours, so RSnip told to quit stayed,
/// with a dead icon in the menu bar that held RSnip's place there. Leaving takes the icon with it.
fn leave_if_stuck() {
    std::thread::spawn(|| {
        std::thread::sleep(LEAVE);
        if APP.load(Ordering::Relaxed) == RUNNING {
            std::process::exit(0);
        }
    });
}

/// There's a window server for this process to show windows and the icon through: it runs in a
/// signed-in session on the Mac, not over SSH or before anyone has signed in.
fn window_server() -> bool {
    objc2_core_graphics::CGSessionCopyCurrentDictionary().is_some()
}

/// Has `work` done on the main thread, between AppKit's events, without waiting for it; Err,
/// saying why, if AppKit isn't running there for the icon (see `beside_app`).
pub fn on_main(work: impl FnOnce(MainThreadMarker) + Send + 'static) -> Result<(), String> {
    match APP.load(Ordering::Relaxed) {
        RUNNING => {}
        NO_WINDOW_SERVER => return Err("there's no window server here: it was started over SSH, say".into()),
        STOPPED => return Err("AppKit has stopped".into()),
        _ => return Err("AppKit isn't running on the main thread for it".into()),
    }
    dispatch2::DispatchQueue::main().exec_async(move || work(MainThreadMarker::new().expect("the main queue runs on the main thread")));
    Ok(())
}

thread_local! {
    /// The icon, while it's in the menu bar (on the main thread).
    static ICON: RefCell<Option<Retained<Target>>> = const { RefCell::new(None) };
}

/// Puts the icon in the menu bar, doing what `behaviour` says when it's clicked.
pub fn show(mtm: MainThreadMarker, behaviour: Box<dyn Behaviour>) -> Result<(), String> {
    remove(mtm);
    let (idle, recording) = images().ok_or("its picture couldn't be made")?;
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSSquareStatusItemLength);
    let Some(button) = item.button(mtm) else {
        NSStatusBar::systemStatusBar().removeStatusItem(&item);
        return Err("the menu bar gave it no button".into());
    };
    button.setImage(Some(&idle));
    button.setToolTip(Some(&NSString::from_str(behaviour.tool_tip(false))));
    let target = Target::new(mtm, Ivars { behaviour, item: item.clone(), recording: Cell::new(false), idle, busy: recording, open: RefCell::new(None) });
    let any: &AnyObject = &target;
    // SAFETY: `clicked:` is the target's, taking the sender; the target stays while the button
    // does (it's kept in `ICON`, and the item is taken out of the menu bar with it).
    unsafe {
        button.setTarget(Some(any));
        button.setAction(Some(sel!(clicked:)));
    }
    // Pressing either button acts at once, as the system's icons do.
    button.sendActionOn(NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown);
    // Where it's dragged to with ⌘ is kept.
    item.setAutosaveName(Some(ns_string!("RSnip")));
    ICON.with(|icon| *icon.borrow_mut() = Some(target));
    Ok(())
}

/// Shows whether RSnip is recording.
pub fn set_recording(mtm: MainThreadMarker, recording: bool) {
    let Some(target) = ICON.with(|icon| icon.borrow().clone()) else { return };
    let ivars = target.ivars();
    ivars.recording.set(recording);
    if let Some(button) = ivars.item.button(mtm) {
        button.setImage(Some(if recording { &ivars.busy } else { &ivars.idle }));
        button.setToolTip(Some(&NSString::from_str(ivars.behaviour.tool_tip(recording))));
    }
}

/// Takes the icon out of the menu bar, if it's there.
pub fn remove(_mtm: MainThreadMarker) {
    if let Some(target) = ICON.with(|icon| icon.borrow_mut().take()) {
        // A menu open now would hold up the main thread until it's closed.
        if let Some(menu) = target.ivars().open.borrow().as_ref() {
            menu.cancelTrackingWithoutAnimation();
        }
        NSStatusBar::systemStatusBar().removeStatusItem(&target.ivars().item);
    }
}

/// What the icon keeps.
struct Ivars {
    behaviour: Box<dyn Behaviour>,
    item: Retained<NSStatusItem>,
    recording: Cell<bool>,
    /// Its menu, while it's open.
    open: RefCell<Option<Retained<NSMenu>>>,
    /// Its pictures, as usual and while recording.
    idle: Retained<NSImage>,
    busy: Retained<NSImage>,
}

define_class!(
    // SAFETY: NSObject has nothing a subclass must do, and `Target` doesn't implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RSnipMenuBarIcon"]
    #[ivars = Ivars]
    /// The icon's button's target, and its menu items'.
    struct Target;

    impl Target {
        #[unsafe(method(clicked:))]
        fn clicked(&self, _sender: Option<&AnyObject>) {
            let event = NSApplication::sharedApplication(self.mtm()).currentEvent();
            self.click(event.map_or(Click::Plain, |e| Click::of(e.r#type(), e.modifierFlags())));
        }

        #[unsafe(method(chose:))]
        fn chose(&self, sender: &NSMenuItem) {
            let ivars = self.ivars();
            if let Ok(which) = usize::try_from(sender.tag()) {
                ivars.behaviour.chose(which);
            }
            // What it says may have changed with it (a recording paused, say).
            if let Some(button) = ivars.item.button(self.mtm()) {
                button.setToolTip(Some(&NSString::from_str(ivars.behaviour.tool_tip(ivars.recording.get()))));
            }
        }
    }

    unsafe impl NSObjectProtocol for Target {}
);

impl Target {
    fn new(mtm: MainThreadMarker, ivars: Ivars) -> Retained<Target> {
        let this = Self::alloc(mtm).set_ivars(ivars);
        // SAFETY: NSObject's `init`, on the object just made.
        unsafe { msg_send![super(this), init] }
    }

    fn click(&self, how: Click) {
        // Kept while its menu is open, even if the icon is taken away meanwhile (see `remove`).
        let this = self.retain();
        let ivars = this.ivars();
        if ivars.behaviour.clicked(how, ivars.recording.get(), this.under()) {
            this.open_menu();
        }
    }

    /// The middle of the icon's bottom edge, in points from the top left of the main display.
    fn under(&self) -> (i32, i32) {
        let Some(frame) = self.ivars().item.button(self.mtm()).and_then(|b| b.window()).map(|w| w.frame()) else { return (0, 0) };
        // AppKit's screen coordinates go up from the bottom left of the main display.
        let x = frame.origin.x + frame.size.width / 2.0;
        let y = super::screen::main_height() - frame.origin.y;
        (x.round() as i32, y.round() as i32)
    }

    /// Opens the icon's menu under it, as the menu bar opens one, and waits while it's open.
    fn open_menu(&self) {
        let mtm = self.mtm();
        let ivars = self.ivars();
        let menu = NSMenu::new(mtm);
        let any: &AnyObject = self;
        for entry in ivars.behaviour.menu(ivars.recording.get()) {
            match entry {
                Entry::Separator => menu.addItem(&NSMenuItem::separatorItem(mtm)),
                Entry::Item(label, which) => {
                    // SAFETY: `chose:` is the target's, taking the item; the target outlives the menu.
                    let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(label), Some(sel!(chose:)), ns_string!("")) };
                    unsafe { item.setTarget(Some(any)) };
                    item.setTag(which as isize);
                    menu.addItem(&item);
                }
            }
        }
        let Some(button) = ivars.item.button(mtm) else { return };
        // Its top left at the button's bottom left (the button is flipped: y goes down), with the
        // button lit while it's open, as the menu bar's own menus are.
        let below = NSPoint::new(0.0, button.bounds().size.height + MENU_GAP);
        button.highlight(true);
        *ivars.open.borrow_mut() = Some(menu.clone());
        menu.popUpMenuPositioningItem_atLocation_inView(None, below, Some(&button));
        ivars.open.borrow_mut().take();
        button.highlight(false);
    }
}

/// The icon's two pictures: RSnip's mark as a template image, and while recording the same with a
/// red dot in the middle, which mustn't be tinted, so it's drawn as it's shown, the mark in the
/// menu bar's text colour.
fn images() -> Option<(Retained<NSImage>, Retained<NSImage>)> {
    let image = |draw: &dyn Fn(i32) -> Vec<u8>| -> Option<Retained<NSImage>> {
        let image = NSImage::initWithSize(NSImage::alloc(), NSSize::new(MENU_BAR_POINTS, MENU_BAR_POINTS));
        for size in [MENU_BAR_POINTS as i32, MENU_BAR_POINTS as i32 * 2] {
            let rep = bitmap(size, &draw(size))?;
            image.addRepresentation(&rep);
        }
        Some(image)
    };
    let idle = image(&|size| icon_art::render_template(size, true))?;
    idle.setTemplate(true);
    let mark = image(&|size| icon_art::render_template(size, false))?;
    let dot = image(&icon_art::render_recording_dot)?;
    let draw = RcBlock::new(move |rect: NSRect| -> Bool {
        mark.drawInRect(rect);
        NSColor::labelColor().set();
        NSRectFillUsingOperation(rect, NSCompositingOperation::SourceAtop);
        dot.drawInRect(rect);
        Bool::YES
    });
    let recording = NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(MENU_BAR_POINTS, MENU_BAR_POINTS), false, &draw);
    Some((idle, recording))
}

/// A bitmap `size` pixels square of premultiplied RGBA `rgba`, for an image `MENU_BAR_POINTS` across.
fn bitmap(size: i32, rgba: &[u8]) -> Option<Retained<NSBitmapImageRep>> {
    let n = size as isize;
    // SAFETY: no planes given, so the bitmap has its own memory, `n` × `n` × 4 bytes, rows `n` × 4
    // bytes long, which `rgba` fills exactly.
    unsafe {
        let rep = NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            n,
            n,
            8,
            4,
            true,
            false,
            objc2_app_kit::NSDeviceRGBColorSpace,
            n * 4,
            32,
        )?;
        let data = rep.bitmapData();
        if data.is_null() || rgba.len() != (n * n * 4) as usize {
            return None;
        }
        std::ptr::copy_nonoverlapping(rgba.as_ptr(), data, rgba.len());
        rep.setSize(NSSize::new(MENU_BAR_POINTS, MENU_BAR_POINTS));
        Some(rep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_right_button_or_control_opens_the_menu() {
        let none = NSEventModifierFlags::empty();
        assert_eq!(Click::of(NSEventType::LeftMouseDown, none), Click::Plain);
        assert_eq!(Click::of(NSEventType::LeftMouseUp, NSEventModifierFlags::Shift | NSEventModifierFlags::Command), Click::Plain);
        assert_eq!(Click::of(NSEventType::LeftMouseDown, NSEventModifierFlags::Control), Click::Secondary, "Control-click");
        assert_eq!(Click::of(NSEventType::RightMouseDown, none), Click::Secondary);
        assert_eq!(Click::of(NSEventType::RightMouseUp, NSEventModifierFlags::Option), Click::Secondary);
    }

    #[test]
    fn makes_the_pictures_without_a_window_server() {
        // Images are plain data until drawn: this needs neither the menu bar nor the main thread.
        let (idle, recording) = images().expect("pictures");
        assert!(idle.isTemplate(), "tinted by macOS");
        assert!(!recording.isTemplate(), "the red dot stays red");
        assert_eq!(idle.size(), NSSize::new(18.0, 18.0));
        assert_eq!(idle.representations().len(), 2, "at one and two pixels a point");
    }

    #[test]
    fn nothing_is_done_on_the_main_thread_until_appkit_runs_there() {
        // Tests run off the main thread: AppKit isn't started for them.
        assert!(!beside_app(|| unreachable!("not run off the main thread")));
        assert!(on_main(|_| {}).is_err());
    }
}
