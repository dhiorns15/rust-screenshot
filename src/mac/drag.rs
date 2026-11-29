//! Dragging screenshots out of the library on macOS, as Finder drags files: dropped on Finder or
//! the Desktop they're copied there, and Mail, Messages, a chat app or a browser's upload area
//! takes them as files. It's AppKit's dragging session, begun on the library window's view, with
//! one item for each file (its file URL) and the file's icon under the pointer, stacked when there
//! are several. It's always a copy: RSnip's own file stays where it is.
//!
//! Unlike Windows' drag (see `gallery::dragout`), it doesn't hold the library up until the drop:
//! `drag_files` returns once AppKit has the drag, and AppKit tells `Source` when it's over. Two
//! things follow. AppKit keeps the mouse button's release, so the library is handed one when the
//! drag ends, or egui would go on as if the button were held. And files dropped back on the
//! library come in as any dropped file does, so the library leaves out those of its own drag
//! (`leave_out_dragged`), and doesn't light up for them (`dragging_out`).

use std::cell::RefCell;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSApplication, NSDragOperation, NSDraggingContext, NSDraggingFormation, NSDraggingItem, NSDraggingSession, NSDraggingSource, NSEvent,
    NSEventType, NSWindow, NSWorkspace,
};
use objc2_foundation::{NSArray, NSPoint, NSProcessInfo, NSRect, NSSize, NSURL};

/// How big each file's icon is under the pointer, in points (as big as Finder's own, near enough).
const ICON: f64 = 64.0;

/// Why there's no drag off the main thread, where AppKit is.
const OFF_MAIN: &str = "AppKit isn't running on the main thread for it";

thread_local! {
    /// The files of the library's own drag out, from when it begins until the frame after it ended.
    /// Only ever set on the main thread, where AppKit and the library are (and on a test's).
    static DRAGGED: RefCell<Option<Dragged>> = const { RefCell::new(None) };
    /// What AppKit was given to ask about the latest drag, kept for as long as it might.
    static SOURCE: RefCell<Option<Retained<Source>>> = const { RefCell::new(None) };
}

struct Dragged {
    paths: Vec<PathBuf>,
    /// AppKit has said it's over. A drop on the library that ended it was handed to the library
    /// before that (the place a drag is dropped hears of it before where it came from), so the
    /// drag is forgotten after the next frame, which has that drop.
    ended: bool,
}

/// Starts dragging `paths` (files that are there) out of the library, as a copy; returns once
/// AppKit has the drag. Nothing happens if the mouse button was let go of already.
pub fn drag_files(paths: &[PathBuf]) -> Result<(), String> {
    let Some(mtm) = MainThreadMarker::new() else { return Err(OFF_MAIN.into()) };
    begin(library_window(mtm).as_deref(), paths)
}

/// The window the drag is from: the one the mouse event in hand is in, else the key window.
fn library_window(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
    let app = NSApplication::sharedApplication(mtm);
    let from_event = app.currentEvent().filter(|e| is_left_mouse(e)).and_then(|e| e.window(mtm));
    from_event.or_else(|| app.keyWindow()).or_else(|| app.mainWindow())
}

fn begin(window: Option<&NSWindow>, paths: &[PathBuf]) -> Result<(), String> {
    let window = window.ok_or("There's no library window to drag them from")?;
    let here: Vec<PathBuf> = paths.iter().filter(|p| p.exists()).cloned().collect();
    if here.is_empty() {
        return Err(gone(paths));
    }
    // egui can see the press and the move a frame late, after the button's been let go of: a drag
    // begun then would follow the pointer until the next click.
    if NSEvent::pressedMouseButtons() & 1 == 0 {
        return Ok(());
    }
    let mtm = window.mtm();
    let view = window.contentView().ok_or("The library's window has nothing in it to drag from")?;
    let event = mouse_event(mtm, window).ok_or("macOS couldn't say where the mouse is")?;
    let at = view.convertPoint_fromView(event.locationInWindow(), None);
    let items: Vec<_> = here.iter().filter_map(|path| item(path, at)).collect();
    let source = Source::new(mtm, window.retain());
    caught(|| {
        let items = NSArray::from_retained_slice(&items);
        let session = view.beginDraggingSessionWithItems_event_source(&items, &event, ProtocolObject::from_ref(&*source));
        session.setDraggingFormation(NSDraggingFormation::Stack);
        Ok(())
    })?;
    began(here);
    SOURCE.with(|kept| *kept.borrow_mut() = Some(source));
    Ok(())
}

/// Why none of `paths` can be dragged: none of them is there.
fn gone(paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!("{} isn't there any more", one.file_name().unwrap_or(one.as_os_str()).to_string_lossy()),
        _ => "None of them are there any more".into(),
    }
}

/// What `work` came to, or what AppKit threw: it throws an Objective-C exception when a drag is
/// begun wrongly (with an event that isn't the mouse's, say), and Rust ends the program when one
/// reaches it.
fn caught<R>(work: impl FnOnce() -> Result<R, String>) -> Result<R, String> {
    match objc2::exception::catch(std::panic::AssertUnwindSafe(work)) {
        Ok(result) => result,
        Err(Some(thrown)) => Err(format!("AppKit wouldn't start it ({thrown})")),
        Err(None) => Err("AppKit wouldn't start it, and didn't say why".into()),
    }
}

/// The mouse event the drag starts from, which AppKit needs: the one being handled, if it's the
/// left button's press or drag in `window`. egui acts on what the mouse did when it next draws,
/// after AppKit has handled the events, and that isn't always the mouse's last; if not, one made
/// like it, where the pointer is now.
fn mouse_event(mtm: MainThreadMarker, window: &NSWindow) -> Option<Retained<NSEvent>> {
    let current = NSApplication::sharedApplication(mtm).currentEvent();
    if let Some(event) = current.filter(|e| is_left_mouse(e) && e.windowNumber() == window.windowNumber()) {
        return Some(event);
    }
    left_mouse(NSEventType::LeftMouseDragged, window, window.mouseLocationOutsideOfEventStream())
}

/// Whether `event` is the left mouse button's press or drag.
fn is_left_mouse(event: &NSEvent) -> bool {
    let kind = event.r#type();
    kind == NSEventType::LeftMouseDown || kind == NSEventType::LeftMouseDragged
}

/// A left mouse button event of `kind` in `window`, at `at` in its coordinates, now.
fn left_mouse(kind: NSEventType, window: &NSWindow, at: NSPoint) -> Option<Retained<NSEvent>> {
    let pressure = if kind == NSEventType::LeftMouseUp { 0.0 } else { 1.0 };
    let now = NSProcessInfo::processInfo().systemUptime();
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        at,
        NSEvent::modifierFlags_class(),
        now,
        window.windowNumber(),
        None,
        0,
        1,
        pressure,
    )
}

/// What's dragged for the file at `path`: its URL, shown as its icon centred on `at` (in the view's
/// coordinates).
fn item(path: &Path, at: NSPoint) -> Option<Retained<NSDraggingItem>> {
    let url = file_url(path)?;
    let icon = NSWorkspace::sharedWorkspace().iconForFile(&*url.path()?);
    let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), ProtocolObject::from_ref(&*url));
    let frame = NSRect::new(NSPoint::new(at.x - ICON / 2.0, at.y - ICON / 2.0), NSSize::new(ICON, ICON));
    // SAFETY: a dragging item's contents are an image, as this is.
    unsafe { item.setDraggingFrame_contents(frame, Some(&icon)) };
    Some(item)
}

/// The file URL of `path`, from its bytes as they are (so any name, with spaces or not in ASCII,
/// is the same file); `None` for a path with a nul in it, which no file has.
fn file_url(path: &Path) -> Option<Retained<NSURL>> {
    let bytes = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: a nul-terminated path, which NSURL copies.
    Some(unsafe { NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(NonNull::from(&*bytes).cast(), path.is_dir(), None) })
}

/// What a drag of RSnip's files may do where it's dropped: copy them, outside RSnip. Inside it,
/// nothing: the only window that takes dropped files is the library they're from, which has them.
/// (AppKit asks for both as the drag begins, and still lets the library's window take a drop as a
/// copy, as winit's window takes any; so the library leaves out its own files itself, see
/// `leave_out_dragged`.)
fn allowed(context: NSDraggingContext) -> NSDragOperation {
    if context == NSDraggingContext::OutsideApplication {
        NSDragOperation::Copy
    } else {
        NSDragOperation::None
    }
}

/// Notes the library's own drag of `paths` as begun.
pub(crate) fn began(paths: Vec<PathBuf>) {
    DRAGGED.with(|dragged| *dragged.borrow_mut() = Some(Dragged { paths, ended: false }));
}

/// Notes the library's own drag as over.
pub(crate) fn finished() {
    DRAGGED.with(|dragged| {
        if let Some(dragged) = dragged.borrow_mut().as_mut() {
            dragged.ended = true;
        }
    });
}

/// Whether `path` is one of the files the library's own drag out is dragging (or was, until the
/// frame after it ended).
pub fn dragging_out(path: &Path) -> bool {
    DRAGGED.with(|dragged| dragged.borrow().as_ref().is_some_and(|d| d.paths.iter().any(|p| same_file(p, path))))
}

/// `files` dropped on the library this frame without those its own drag out was dragging, which
/// it has already (`path` is a file's path). Called once a frame: a drag that has ended is
/// forgotten after the frame that has the drop which ended it.
pub fn leave_out_dragged<F>(files: Vec<F>, path: impl Fn(&F) -> &Path) -> Vec<F> {
    let kept = files.into_iter().filter(|file| !dragging_out(path(file))).collect();
    DRAGGED.with(|dragged| {
        let mut dragged = dragged.borrow_mut();
        if dragged.as_ref().is_some_and(|d| d.ended) {
            *dragged = None;
        }
    });
    kept
}

/// Whether `a` and `b` are the same file: the same path, or one reached through a link to the
/// other's folder (`/tmp` is `/private/tmp`, say).
fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

define_class!(
    // SAFETY: NSObject has nothing a subclass must do, and `Source` doesn't implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RSnipDragSource"]
    #[ivars = Retained<NSWindow>]
    /// What AppKit asks about a drag out of the library: what may be done with the files where
    /// they're dropped, and when it's over. Its window is the library's.
    struct Source;

    unsafe impl NSObjectProtocol for Source {}

    unsafe impl NSDraggingSource for Source {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operation_mask(&self, _session: &NSDraggingSession, context: NSDraggingContext) -> NSDragOperation {
            allowed(context)
        }

        /// ⌘ and ⌥ don't change what it does: it's a copy whatever's held (⌘ would ask Finder for
        /// a move, which a copy-only drag can't do, so it couldn't be dropped there at all).
        #[unsafe(method(ignoreModifierKeysForDraggingSession:))]
        fn ignore_modifier_keys(&self, _session: &NSDraggingSession) -> bool {
            true
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _session: &NSDraggingSession, at: NSPoint, _operation: NSDragOperation) {
            finished();
            self.let_go(at);
        }
    }
);

impl Source {
    fn new(mtm: MainThreadMarker, window: Retained<NSWindow>) -> Retained<Source> {
        let this = Self::alloc(mtm).set_ivars(window);
        // SAFETY: NSObject's `init`, on the object just made.
        unsafe { msg_send![super(this), init] }
    }

    /// Hands the library window the mouse button's release that AppKit kept, as Windows' drag
    /// does, `at` being where it was let go (on the screen). It's given to the window's view
    /// (winit's) directly: AppKit wouldn't pass on a release it hadn't seen the press of, which is
    /// how it sees this one. egui only takes a release where it knows the pointer is, in the
    /// window, and winit doesn't say where it is when it's outside with no button held; so a
    /// release outside is given at the nearest place inside, then the pointer is said to have
    /// left.
    fn let_go(&self, at: NSPoint) {
        let window = self.ivars();
        let Some(view) = window.contentView() else { return };
        let at = view.convertPoint_fromView(window.convertPointFromScreen(at), None);
        let size = view.bounds().size;
        let inside = within(at, size);
        let Some(event) = left_mouse(NSEventType::LeftMouseUp, window, view.convertPoint_toView(inside, None)) else { return };
        view.mouseUp(&event);
        if inside != at {
            view.mouseExited(&event);
        }
    }
}

/// The place nearest `at` in a view of `size` (both in the view's coordinates).
fn within(at: NSPoint, size: NSSize) -> NSPoint {
    let last = |length: f64| (length - 1.0).max(0.0);
    NSPoint::new(at.x.clamp(0.0, last(size.width)), at.y.clamp(0.0, last(size.height)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_dragged_as_their_urls_whatever_their_names() {
        for (path, url) in [
            ("/tmp/RSnip drag/Screenshot 2026-11-28 at 10.00.00.png", "file:///tmp/RSnip%20drag/Screenshot%202026-11-28%20at%2010.00.00.png"),
            ("/tmp/café/スクリーンショット.png", "file:///tmp/caf%C3%A9/%E3%82%B9%E3%82%AF%E3%83%AA%E3%83%BC%E3%83%B3%E3%82%B7%E3%83%A7%E3%83%83%E3%83%88.png"),
            ("/tmp/100% #1?.png", "file:///tmp/100%25%20%231%3F.png"),
        ] {
            let made = file_url(Path::new(path)).expect("a URL");
            assert!(made.isFileURL());
            assert_eq!(made.absoluteString().unwrap().to_string(), url);
            assert_eq!(made.path().unwrap().to_string(), path, "the same file");
        }
        assert!(file_url(Path::new("/tmp/nul\0in it")).is_none(), "no file has a nul in its name");
    }

    #[test]
    fn its_a_copy_outside_rsnip_and_nothing_inside() {
        assert_eq!(allowed(NSDraggingContext::OutsideApplication), NSDragOperation::Copy);
        assert_eq!(allowed(NSDraggingContext::WithinApplication), NSDragOperation::None);
    }

    #[test]
    fn says_why_off_the_main_thread_or_without_a_window() {
        let path = std::env::temp_dir().join(format!("rsnip-drag-out-{}.png", std::process::id()));
        std::fs::write(&path, b"png").unwrap();
        // Tests run off the main thread, where AppKit isn't started.
        assert_eq!(drag_files(std::slice::from_ref(&path)), Err(OFF_MAIN.into()));
        assert_eq!(begin(None, std::slice::from_ref(&path)), Err("There's no library window to drag them from".into()));
        std::fs::remove_file(&path).unwrap();
        assert!(!dragging_out(&path), "no drag was noted");
    }

    #[test]
    fn the_release_is_handed_over_inside_the_window() {
        let size = NSSize::new(900.0, 700.0);
        assert_eq!(within(NSPoint::new(300.0, 200.0), size), NSPoint::new(300.0, 200.0), "let go of inside: there");
        assert_eq!(within(NSPoint::new(1250.0, 350.0), size), NSPoint::new(899.0, 350.0), "outside to the right: at the edge");
        assert_eq!(within(NSPoint::new(-40.0, -10.0), size), NSPoint::new(0.0, 0.0));
        assert_eq!(within(NSPoint::new(100.0, 9000.0), size), NSPoint::new(100.0, 699.0));
    }

    #[test]
    fn says_so_when_the_files_are_gone() {
        assert_eq!(gone(&[PathBuf::from("/nowhere/Screenshot a.png")]), "Screenshot a.png isn't there any more");
        assert_eq!(gone(&[PathBuf::from("/nowhere/a.png"), PathBuf::from("/nowhere/b.png")]), "None of them are there any more");
    }

    #[test]
    fn drops_of_its_own_files_are_left_out_until_the_frame_after_the_drag() {
        let dir = std::env::temp_dir().join(format!("rsnip-drag-out-own-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (ours, other) = (dir.join("ours.png"), dir.join("other.png"));
        let frame = |files: &[&PathBuf]| leave_out_dragged(files.iter().map(|p| p.to_path_buf()).collect(), |p| p.as_path());

        assert_eq!(frame(&[&ours]), std::slice::from_ref(&ours), "no drag: kept");
        began(vec![ours.clone()]);
        assert!(dragging_out(&ours) && !dragging_out(&other));
        assert_eq!(frame(&[&ours, &other]), std::slice::from_ref(&other), "while it drags, only its own are left out");
        assert_eq!(frame(&[]), Vec::<PathBuf>::new());
        assert!(dragging_out(&ours), "still dragging");
        finished();
        assert_eq!(frame(&[&ours]), Vec::<PathBuf>::new(), "the drop that ended it");
        assert!(!dragging_out(&ours), "forgotten after that frame");
        assert_eq!(frame(&[&ours]), std::slice::from_ref(&ours), "a later drop of it is any other");

        // The same file by another path to it: the temp folder's `/var` is a link to `/private/var`.
        std::fs::write(&ours, b"png").unwrap();
        began(vec![ours.clone()]);
        assert!(dragging_out(&ours.canonicalize().unwrap()));
        finished();
        let _ = frame(&[]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
