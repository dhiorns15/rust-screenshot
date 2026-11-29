//! A right-click menu for a window of one of RSnip's eframe apps (a pin's): AppKit's own, at the
//! mouse pointer, as Windows' `TrackPopupMenu` is there. An egui menu can't reach past its window's
//! edges, and a pin can be smaller than its menu.
//!
//! The menu is opened from the main queue, after the event that asked for it has been handled, so
//! AppKit runs it outside winit's handling of that event; eframe goes on drawing meanwhile.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString};

/// An entry in the menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Entry {
    /// What it says; the key that does the same in the window, shown beside it as macOS shows a
    /// shortcut (with ⌘ if `command`); and which it is, given back when it's chosen.
    Item { title: &'static str, key: &'static str, command: bool, which: usize },
    /// A line that can't be chosen: a hint.
    Note(&'static str),
    Separator,
}

thread_local! {
    /// The target of the latest menu's items, kept until the next menu opens, in case AppKit sends
    /// the chosen item's action after the menu has closed.
    static TARGET: RefCell<Option<Retained<Target>>> = const { RefCell::new(None) };
}

/// Opens a menu of `entries` at the mouse pointer once the event in hand has been handled, and
/// calls `chose` with the `which` of the item chosen, if one is. Called on the main thread.
pub fn pop_up(entries: Vec<Entry>, chose: impl Fn(usize) + Send + 'static) {
    dispatch2::DispatchQueue::main().exec_async(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        open(mtm, &entries, Box::new(chose));
    });
}

/// Opens the menu, and waits while it's open.
fn open(mtm: MainThreadMarker, entries: &[Entry], chose: Box<dyn Fn(usize)>) {
    let target = Target::new(mtm, chose);
    let menu = NSMenu::new(mtm);
    // The hint stays greyed out, whatever AppKit makes of it.
    menu.setAutoenablesItems(false);
    let any: &AnyObject = &target;
    for entry in entries {
        match *entry {
            Entry::Separator => menu.addItem(&NSMenuItem::separatorItem(mtm)),
            Entry::Note(text) => {
                // SAFETY: an item without an action.
                let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(text), None, &NSString::new()) };
                item.setEnabled(false);
                menu.addItem(&item);
            }
            Entry::Item { title, key, command, which } => {
                // SAFETY: `chose:` is the target's, taking the item; the target outlives the menu
                // (see `TARGET`).
                let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(title), Some(sel!(chose:)), &NSString::from_str(key)) };
                unsafe { item.setTarget(Some(any)) };
                item.setKeyEquivalentModifierMask(if command { NSEventModifierFlags::Command } else { NSEventModifierFlags::empty() });
                item.setTag(which as isize);
                menu.addItem(&item);
            }
        }
    }
    TARGET.with(|kept| *kept.borrow_mut() = Some(target.clone()));
    // Without a view, the place is on the screen, as AppKit has the pointer.
    menu.popUpMenuPositioningItem_atLocation_inView(None, NSEvent::mouseLocation(), None);
}

define_class!(
    // SAFETY: NSObject has nothing a subclass must do, and `Target` doesn't implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RSnipPopUpMenu"]
    #[ivars = Box<dyn Fn(usize)>]
    /// The menu's items' target.
    struct Target;

    impl Target {
        #[unsafe(method(chose:))]
        fn chose(&self, sender: &NSMenuItem) {
            if let Ok(which) = usize::try_from(sender.tag()) {
                (self.ivars())(which);
            }
        }
    }

    unsafe impl NSObjectProtocol for Target {}
);

impl Target {
    fn new(mtm: MainThreadMarker, chose: Box<dyn Fn(usize)>) -> Retained<Target> {
        let this = Self::alloc(mtm).set_ivars(chose);
        // SAFETY: NSObject's `init`, on the object just made.
        unsafe { msg_send![super(this), init] }
    }
}
