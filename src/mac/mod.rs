//! What macOS gives RSnip through its own frameworks (AppKit, ScreenCaptureKit, AVFoundation,
//! Vision and the rest, through the objc2 crates), as the Windows-only top-level modules do there.
//! The library, editor and background process are the code Linux has (see `gallery`), which calls
//! in here where macOS does things its own way. Each module says which work package of the macOS
//! port fills it in.

pub mod app;
pub mod audio;
pub mod drag;
pub mod encode;
pub mod hotkeys;
pub mod menu;
pub mod notify;
pub mod ocr;
pub mod screen;
pub mod scroll;
pub mod share_picker;
pub mod tray;
