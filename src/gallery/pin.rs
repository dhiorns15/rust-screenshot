//! A picture pinned on top of other windows (`rsnip --pin <file>` on macOS), to keep for reference
//! while working, as Windows' pin (`crate::pin`) is there: drag it to move it, scroll over it to
//! fade it, ⌘-scroll or pinch to zoom it, double-click it or press Esc to close it, and right-click
//! (or Control-click) it for Copy, Save to library, Actual size and Close. Each pin is a process of
//! its own, so it outlives the library and the menu-bar icon, and several can be up at once.
//!
//! The editor's picture, as edited, is in no file, so it's written to one in the runtime folder,
//! and the pin is started with `--temporary`: the file is the pin's, to delete once it has read it.
//!
//! What the pin does is plain egui, here, so it's tested on every system; what's AppKit's (keeping
//! it above other windows on every Space, its opacity, its right-click menu) is in `mac::app` and
//! `mac::menu`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};

use eframe::egui::{self, Color32, ColorImage, CursorIcon, Event, FontId, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, Rect, RichText, Sense, TextureHandle, TextureOptions, Ui, Vec2, ViewportCommand};
use image::RgbaImage;

use super::env::Env;
use super::platform;
use super::theme::ACCENT;

#[cfg(target_os = "macos")]
const TITLE: &str = "RSnip pin";
/// What follows the file to say it's the pin's, to delete once read (see `read`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const TEMPORARY: &str = "--temporary";
/// The accent-coloured border around the picture, in points.
const BORDER: f32 = 2.0;
/// The pin never fades out entirely: it stays at least this opaque (Windows' 20%).
const MIN_OPACITY: f32 = 0.2;
/// How much a notch of scrolling fades it, or brings it back.
const OPACITY_STEP: f32 = 0.1;
/// How much a notch of ⌘-scrolling zooms it.
const ZOOM_STEP: f32 = 1.1;
/// How far it zooms out and in, from the picture's actual size.
const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 4.0;
/// How much of the display a pin can take as it opens, across and down.
const FIT: f32 = 0.9;
/// A touchpad's scrolling counts a notch for each this many points, as the camera's bubble does.
const NOTCH_POINTS: f32 = 50.0;
/// How long something gone wrong shows on the pin, in seconds.
const NOTE_SECONDS: f64 = 4.0;
/// The window that says why a file couldn't be pinned, in points.
const FAILED_SIZE: Vec2 = Vec2::new(380.0, 110.0);

/// What can be done to a pin, from its menu or its keys.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    Copy,
    Save,
    ActualSize,
    Close,
}

impl Command {
    const ALL: [Command; 4] = [Command::Copy, Command::Save, Command::ActualSize, Command::Close];

    /// The key that does it too, as the menu shows it: the character, and whether with ⌘.
    fn key(self) -> (&'static str, bool) {
        match self {
            Command::Copy => ("c", true),
            Command::ActualSize => ("0", true),
            Command::Close => ("\u{1b}", false),
            Command::Save => ("", false),
        }
    }
}

/// An entry in the pin's right-click menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Entry {
    Item(&'static str, Command),
    /// A line that can't be chosen: a hint.
    Note(&'static str),
    Separator,
}

/// The right-click menu, as Windows' has it, with macOS's keys.
pub const MENU: [Entry; 6] = [
    Entry::Item("Copy", Command::Copy),
    Entry::Item("Save to library", Command::Save),
    Entry::Item("Actual size", Command::ActualSize),
    Entry::Separator,
    Entry::Note("Scroll: fade · ⌘-scroll or pinch: zoom"),
    Entry::Item("Close", Command::Close),
];

/// Reads the picture at `path`, opaque, as Windows' pin shows it. If `temporary` the file was only
/// ever for this pin (the editor's picture, see `platform::pin`), so it's deleted, read or not.
pub fn read(path: &Path, temporary: bool) -> Result<RgbaImage, String> {
    let decoded = image::ImageReader::open(path)
        .map_err(|e| e.to_string())
        .and_then(|reader| reader.with_guessed_format().map_err(|e| e.to_string()))
        .and_then(|reader| reader.decode().map_err(|e| e.to_string()));
    if temporary {
        let _ = std::fs::remove_file(path);
    }
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    let mut img = decoded.map_err(|why| format!("Couldn't read {name}: {why}"))?.to_rgba8();
    img.pixels_mut().for_each(|p| p[3] = 255);
    Ok(img)
}

/// Writes `img` to a new file in `dir` (the runtime folder), for a pin to read and delete.
pub fn write_temporary(img: &RgbaImage, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let path = dir.join(format!("pin-{}-{stamp}.png", std::process::id()));
    super::save_png(&super::rgb_unless_transparent(img.clone()), &path)?;
    Ok(path)
}

/// A display, as a pin opens on it: its frame and the part of it apps' windows go in (without the
/// menu bar and the Dock), in points from the top left of the main display, and its pixels to a
/// point.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Display {
    pub frame: Rect,
    pub visible: Rect,
    pub scale: f32,
}

/// The display under `pointer`, or else the first (the main one).
pub fn display_under(displays: &[Display], pointer: Pos2) -> Option<&Display> {
    displays.iter().find(|d| d.frame.contains(pointer)).or(displays.first())
}

/// How big the picture is as a pin of it opens on `display`, in points, for a picture `pixels`
/// across and down: its actual size (a point for each of the display's `scale` pixels), shrunk
/// to fit in 90% of the part of the display windows go in if it's bigger, as Windows' opens.
pub fn opening_size(pixels: Vec2, display: &Display) -> Vec2 {
    let actual = pixels / display.scale;
    let fit = (display.visible.width() * FIT / actual.x).min(display.visible.height() * FIT / actual.y);
    actual * fit.min(1.0)
}

/// Where the pin's window goes for a picture `size` points across and down: in the middle of the
/// part of `display` windows go in, as Windows' does. Its border is in it.
pub fn placed(size: Vec2, display: &Display) -> Rect {
    let outer = size + Vec2::splat(2.0 * BORDER);
    Rect::from_min_size((display.visible.center() - outer / 2.0).round(), outer)
}

/// Zoom after `notches` ⌘-scroll steps, 10% each, kept within 25%–400% (as Windows' Ctrl+wheel).
pub fn zoom_after(zoom: f32, notches: f32) -> f32 {
    (zoom * ZOOM_STEP.powf(notches)).clamp(MIN_ZOOM, MAX_ZOOM)
}

/// Opacity after `notches` scroll steps, 10% each, never fading out entirely.
pub fn opacity_after(opacity: f32, notches: f32) -> f32 {
    (opacity + notches * OPACITY_STEP).clamp(MIN_OPACITY, 1.0)
}

/// Where the window's left (or top) edge goes, at `left` now, so that the point of the picture
/// under the pointer, `pointer` in from the window's edge, stays under it when the picture goes
/// from `old` to `new` across (or down), as Windows' does.
fn anchored(left: f32, pointer: f32, old: f32, new: f32) -> f32 {
    let into = pointer - BORDER;
    left + into - into * new / old.max(1.0)
}

/// Notches of a mouse wheel in a scroll of `delta` points (or lines, or pages) up.
fn notches(unit: MouseWheelUnit, delta: f32) -> f32 {
    match unit {
        MouseWheelUnit::Line => delta,
        MouseWheelUnit::Point => delta / NOTCH_POINTS,
        MouseWheelUnit::Page => delta * 3.0,
    }
}

pub struct Pin {
    pub env: Env,
    /// The picture, opaque, or why the file couldn't be read.
    pub picture: Result<RgbaImage, String>,
    texture: Option<TextureHandle>,
    /// How big the picture is shown, in points (without the border).
    pub size: Vec2,
    pub opacity: f32,
    /// What was last asked of the window: its size and where its top left goes (if known).
    pub asked: Option<(Vec2, Option<Pos2>)>,
    /// Something gone wrong to show on it, until egui's time says so.
    pub note: Option<(String, f64)>,
    /// How many times its menu has been asked for.
    pub menus: usize,
    /// It's a real window on macOS, whose menu and opacity are AppKit's (not in tests).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    native: bool,
    #[cfg(target_os = "macos")]
    shown_opacity: Option<f32>,
    /// What's chosen in the menu, which AppKit hears of.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    choose: Sender<Command>,
    chosen: Receiver<Command>,
}

impl Pin {
    /// A pin of `picture`, `size` points across and down as it opens; `native` if it's a real
    /// window, whose menu and opacity are AppKit's.
    pub fn new(ctx: &egui::Context, env: Env, picture: Result<RgbaImage, String>, size: Vec2, native: bool) -> Pin {
        // ⌘0 is the pin's own Actual size, not egui's zoom.
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        ctx.set_visuals(egui::Visuals::dark());
        let (choose, chosen) = channel();
        Pin {
            env,
            picture,
            texture: None,
            size,
            opacity: 1.0,
            asked: None,
            note: None,
            menus: 0,
            native,
            #[cfg(target_os = "macos")]
            shown_opacity: None,
            choose,
            chosen,
        }
    }

    /// The picture's pixels, across and down.
    fn pixels(&self) -> Option<Vec2> {
        self.picture.as_ref().ok().map(|img| Vec2::new(img.width() as f32, img.height() as f32))
    }

    /// How far it's zoomed from its actual size at `pixels_per_point`.
    pub fn zoom(&self, pixels_per_point: f32) -> f32 {
        self.pixels().map_or(1.0, |pixels| self.size.x * pixels_per_point / pixels.x)
    }

    /// The most it can be zoomed: Windows' 400%, unless its window would then be more pixels across
    /// or down than the graphics card can draw.
    fn max_zoom(&self, ctx: &egui::Context) -> f32 {
        let (Some(pixels), ppp) = (self.pixels(), ctx.pixels_per_point()) else { return MAX_ZOOM };
        let side = ctx.input(|i| i.max_texture_side) as f32 / ppp - 2.0 * BORDER;
        (side * ppp / pixels.max_elem()).clamp(MIN_ZOOM, MAX_ZOOM)
    }

    /// Shows the picture at `zoom` from its actual size (kept within the limits), keeping the
    /// point under the mouse pointer in place.
    fn set_zoom(&mut self, ctx: &egui::Context, zoom: f32) {
        let Some(pixels) = self.pixels() else { return };
        let ppp = ctx.pixels_per_point();
        let zoom = zoom.clamp(MIN_ZOOM, self.max_zoom(ctx));
        let size = pixels / ppp * zoom;
        let (outer, pointer) = ctx.input(|i| (i.viewport().outer_rect, i.pointer.latest_pos()));
        let top_left = outer.map(|outer| {
            let pointer = pointer.unwrap_or(outer.size().to_pos2() / 2.0);
            Pos2::new(anchored(outer.min.x, pointer.x, self.size.x, size.x), anchored(outer.min.y, pointer.y, self.size.y, size.y))
        });
        self.size = size;
        let window = size + Vec2::splat(2.0 * BORDER);
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(window));
        if let Some(top_left) = top_left {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(top_left));
        }
        self.asked = Some((window, top_left));
    }

    /// Does what the menu's item, or its key, says.
    pub fn command(&mut self, ctx: &egui::Context, command: Command) {
        let Ok(img) = &self.picture else {
            if command == Command::Close {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            return;
        };
        match command {
            Command::Copy => {
                if let Err(e) = self.env.copy_image(img) {
                    self.tell(ctx, format!("Couldn't copy: {e}"));
                }
            }
            Command::Save => {
                if let Err(e) = self.save() {
                    self.tell(ctx, format!("Couldn't save: {e}"));
                }
            }
            Command::ActualSize => self.set_zoom(ctx, 1.0),
            Command::Close => ctx.send_viewport_cmd(ViewportCommand::Close),
        }
    }

    /// Saves the picture in the library as a new screenshot, named as captures are (Windows' Save
    /// to library).
    fn save(&self) -> Result<PathBuf, String> {
        let Ok(img) = &self.picture else { return Err("there's no picture".into()) };
        let dir = &self.env.dir;
        std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
        let path = platform::new_path(dir, "Screenshot", "png");
        super::save_png(&super::rgb_unless_transparent(img.clone()), &path)?;
        Ok(path)
    }

    /// Shows `note` on the pin for a few seconds.
    fn tell(&mut self, ctx: &egui::Context, note: String) {
        let now = ctx.input(|i| i.time);
        self.note = Some((note, now + NOTE_SECONDS));
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(NOTE_SECONDS));
    }

    /// Opens the right-click menu: AppKit's, at the pointer, for a real window.
    fn open_menu(&mut self, ctx: &egui::Context) {
        self.menus += 1;
        #[cfg(target_os = "macos")]
        if self.native {
            use crate::mac::menu;
            let entries = MENU
                .iter()
                .map(|entry| match *entry {
                    Entry::Item(title, command) => {
                        let (key, cmd) = command.key();
                        menu::Entry::Item { title, key, command: cmd, which: command as usize }
                    }
                    Entry::Note(text) => menu::Entry::Note(text),
                    Entry::Separator => menu::Entry::Separator,
                })
                .collect();
            let (choose, ctx) = (self.choose.clone(), ctx.clone());
            menu::pop_up(entries, move |which| {
                if let Some(&command) = Command::ALL.get(which) {
                    let _ = choose.send(command);
                    ctx.request_repaint();
                }
            });
        }
        #[cfg(not(target_os = "macos"))]
        let _ = ctx;
    }

    /// Scrolling fades it; ⌘-scrolling and pinching zoom it.
    fn scroll(&mut self, ctx: &egui::Context) {
        let (fade, zoom, pinch) = ctx.input(|i| {
            let (mut fade, mut zoom, mut pinch) = (0.0, 0.0, 1.0);
            for event in &i.events {
                match event {
                    Event::MouseWheel { unit, delta, modifiers, .. } if modifiers.command => zoom += notches(*unit, delta.y),
                    Event::MouseWheel { unit, delta, .. } => fade += notches(*unit, delta.y),
                    Event::Zoom(factor) => pinch *= factor,
                    _ => {}
                }
            }
            (fade, zoom, pinch)
        });
        if fade != 0.0 {
            self.opacity = opacity_after(self.opacity, fade);
        }
        if zoom != 0.0 || pinch != 1.0 {
            let now = self.zoom(ctx.pixels_per_point());
            self.set_zoom(ctx, zoom_after(now, zoom) * pinch);
        }
    }

    /// The keys: Esc closes it, ⌘C copies it, ⌘0 shows it at its actual size.
    fn keys(&mut self, ctx: &egui::Context) {
        let (close, copy, actual) = ctx.input_mut(|i| {
            let copy = i.events.iter().any(|e| matches!(e, Event::Copy)) | i.consume_key(Modifiers::COMMAND, Key::C);
            (i.consume_key(Modifiers::NONE, Key::Escape), copy, i.consume_key(Modifiers::COMMAND, Key::Num0))
        });
        for (asked, command) in [(copy, Command::Copy), (actual, Command::ActualSize), (close, Command::Close)] {
            if asked {
                self.command(ctx, command);
            }
        }
    }

    /// Makes the window as opaque as the pin is, through AppKit.
    #[cfg(target_os = "macos")]
    fn show_opacity(&mut self, frame: &eframe::Frame) {
        if !self.native || self.shown_opacity == Some(self.opacity) {
            return;
        }
        if let Some(window) = crate::mac::app::ns_window(frame) {
            crate::mac::app::set_opacity(&window, self.opacity);
            self.shown_opacity = Some(self.opacity);
        }
    }

    /// The picture, inside its border, shrunk to fit the graphics card if it has to be.
    fn texture(&mut self, ctx: &egui::Context) -> Option<&TextureHandle> {
        if self.texture.is_none() {
            let img = self.picture.as_ref().ok()?;
            let max = ctx.input(|i| i.max_texture_side) as u32;
            let shown = if img.width() > max || img.height() > max {
                let k = max as f32 / img.width().max(img.height()) as f32;
                let (w, h) = (((img.width() as f32 * k) as u32).max(1), ((img.height() as f32 * k) as u32).max(1));
                image::imageops::resize(img, w, h, image::imageops::FilterType::Triangle)
            } else {
                img.clone()
            };
            let color = ColorImage::from_rgba_unmultiplied([shown.width() as usize, shown.height() as usize], shown.as_raw());
            // Mipmaps, so a big picture zoomed out doesn't shimmer.
            let options = TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..TextureOptions::LINEAR };
            self.texture = Some(ctx.load_texture("pin", color, options));
        }
        self.texture.as_ref()
    }

    fn paint(&mut self, ui: &mut Ui, window: Rect) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter().clone();
        if self.picture.is_ok() {
            painter.rect_filled(window, 0.0, ACCENT);
            if let Some(texture) = self.texture(&ctx) {
                let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                painter.image(texture.id(), window.shrink(BORDER), uv, Color32::WHITE);
            }
        }
        match &self.picture {
            Ok(_) => {}
            Err(why) => {
                painter.rect_filled(window, 0.0, Color32::from_gray(36));
                painter.rect_stroke(window.shrink(BORDER / 2.0), 0.0, egui::Stroke::new(BORDER, ACCENT), egui::StrokeKind::Middle);
                // Labels, which say it to a screen reader too; they leave the clicks and drags to the
                // window.
                let label = |text: RichText| egui::Label::new(text).selectable(false).sense(Sense::hover());
                let why = RichText::new(why.as_str()).size(13.5).color(Color32::from_gray(225));
                ui.put(Rect::from_min_max(window.min + Vec2::splat(16.0), window.max - Vec2::new(16.0, 34.0)), label(why).wrap());
                let hint = RichText::new("Esc or double-click to close").size(11.5).color(Color32::from_gray(150));
                ui.put(Rect::from_min_max(Pos2::new(window.left() + 16.0, window.bottom() - 30.0), window.max - Vec2::new(16.0, 10.0)), label(hint));
            }
        }
        let now = ctx.input(|i| i.time);
        if let Some((note, _)) = self.note.as_ref().filter(|(_, until)| now < *until) {
            let galley = painter.layout(note.clone(), FontId::proportional(12.5), Color32::WHITE, window.width() - 16.0);
            let band = Rect::from_min_max(Pos2::new(window.left(), window.bottom() - galley.size().y - 12.0), window.max).shrink(BORDER);
            painter.rect_filled(band, 0.0, Color32::from_black_alpha(200));
            painter.galley(band.min + Vec2::new(6.0, 4.0), galley, Color32::WHITE);
        }
    }
}

impl eframe::App for Pin {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        while let Ok(command) = self.chosen.try_recv() {
            self.command(&ctx, command);
        }
        let window = ui.max_rect();
        let response = ui.interact(window, ui.scope_id().with("pin"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::Move);
        // Drag anywhere to move it.
        if response.drag_started_by(PointerButton::Primary) {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        let control = ui.input(|i| i.modifiers.ctrl);
        if response.double_clicked() {
            self.command(&ctx, Command::Close);
        } else if (response.secondary_clicked() || (response.clicked() && control)) && self.picture.is_ok() {
            self.open_menu(&ctx);
        }
        self.keys(&ctx);
        if self.picture.is_ok() {
            self.scroll(&ctx);
        }
        self.paint(ui, window);
        #[cfg(target_os = "macos")]
        self.show_opacity(frame);
        #[cfg(not(target_os = "macos"))]
        let _ = frame;
    }
}

/// `rsnip --pin <file> [--temporary]`: pins the picture in `file` until it's closed. With
/// `temporary` the file is the pin's to delete once it's read, if it's in RSnip's runtime folder
/// (where `platform::pin` puts it): a file anywhere else is never deleted.
#[cfg(target_os = "macos")]
pub fn run(path: &Path, temporary: bool) {
    use crate::mac::app;
    let temporary = temporary && path.starts_with(platform::runtime_dir());
    let picture = read(path, temporary);
    if let Err(why) = &picture {
        eprintln!("{why}");
    }
    let displays: Vec<Display> = app::screens().into_iter().map(|s| Display { frame: s.frame, visible: s.visible, scale: s.scale }).collect();
    let display = display_under(&displays, app::pointer()).copied();
    let (size, outer) = match (&picture, display) {
        (Ok(img), Some(display)) => {
            let size = opening_size(Vec2::new(img.width() as f32, img.height() as f32), &display);
            (size, Some(placed(size, &display)))
        }
        // Without a display it can't be anywhere, and eframe says so.
        (Ok(img), None) => (Vec2::new(img.width() as f32, img.height() as f32), None),
        (Err(_), display) => (FAILED_SIZE, display.map(|d| Rect::from_center_size(d.visible.center().round(), FAILED_SIZE))),
    };
    let inner = outer.map_or(size, |outer| outer.size());
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(TITLE)
        .with_inner_size(inner)
        .with_decorations(false)
        .with_resizable(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_icon(super::window_icon())
        .with_app_id(super::APP_ID);
    if let Some(outer) = outer {
        viewport = viewport.with_position(outer.min);
    }
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    platform::launch_options(platform::Role::Pin, &mut options);
    let env = Env::real();
    let shown = eframe::run_native(
        TITLE,
        options,
        Box::new(move |cc| {
            // Above other windows on every Space, out of the Dock and ⌘Tab.
            if let Some(window) = app::ns_window(cc) {
                app::float(&window);
            }
            Ok(Box::new(Pin::new(&cc.egui_ctx, env, picture, size, true)))
        }),
    );
    if let Err(e) = shown {
        eprintln!("Couldn't pin it: its window couldn't open ({e})");
    }
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;

    use super::*;
    use crate::gallery::tests as gallery;

    /// A picture `w` by `h` pixels, a different colour at each corner.
    fn picture(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 255 / w) as u8, (y * 255 / h) as u8, 90, 255]))
    }

    fn pin(name: &str, picture: Result<RgbaImage, String>, size: Vec2, pixels_per_point: f32) -> Harness<'static, Pin> {
        let env = Env::sandbox(gallery::sandbox_dir(name));
        let outer = size + Vec2::splat(2.0 * BORDER);
        // Frames a 60th of a second apart, so two clicks can be a double click.
        let mut h = Harness::builder().with_size(outer).with_pixels_per_point(pixels_per_point).with_step_dt(1.0 / 60.0).build_eframe(move |cc| Pin::new(&cc.egui_ctx, env, picture, size, false));
        h.input_mut().max_texture_side = Some(16384);
        h.step();
        h
    }

    fn asked(h: &Harness<Pin>) -> Vec<ViewportCommand> {
        h.output().viewport_output[&egui::ViewportId::ROOT].commands.clone()
    }

    /// Esc pressed, in a frame of its own (a whole key press is two, and only the last one's asks
    /// are seen).
    fn press_esc(h: &mut Harness<Pin>) {
        h.key_down(Key::Escape);
        h.step();
    }

    fn wheel(h: &mut Harness<Pin>, unit: MouseWheelUnit, y: f32, modifiers: Modifiers) {
        h.event(Event::MouseWheel { unit, delta: Vec2::new(0.0, y), modifiers, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown });
        h.step();
    }

    fn display(visible: Rect, scale: f32) -> Display {
        Display { frame: visible.expand2(Vec2::new(0.0, 20.0)), visible, scale }
    }

    #[test]
    fn opens_at_its_actual_size_on_the_display_shrunk_to_fit() {
        // A MacBook's Retina display: 1512 by 982 points, the menu bar's 33 not for windows.
        let retina = display(Rect::from_min_size(Pos2::new(0.0, 33.0), Vec2::new(1512.0, 949.0)), 2.0);
        // Pixel for pixel: a point for every 2 pixels.
        assert_eq!(opening_size(Vec2::new(800.0, 600.0), &retina), Vec2::new(400.0, 300.0));
        // The whole display, captured: shrunk to 90% of where windows go, keeping its shape.
        let full = opening_size(Vec2::new(3024.0, 1964.0), &retina);
        assert!((full.y - 949.0 * 0.9).abs() < 0.01 && (full.x / full.y - 3024.0 / 1964.0).abs() < 0.001, "{full:?}");
        // On a display of a pixel a point, the same picture is twice as big.
        let plain = display(Rect::from_min_size(Pos2::new(1512.0, 25.0), Vec2::new(1920.0, 1055.0)), 1.0);
        assert_eq!(opening_size(Vec2::new(800.0, 600.0), &plain), Vec2::new(800.0, 600.0));
        let wide = opening_size(Vec2::new(4000.0, 500.0), &plain);
        assert!((wide - Vec2::new(1728.0, 216.0)).length() < 0.01, "wider than the display: shrunk to 90% of its width: {wide:?}");
        // In the middle of where windows go, its border with it, on whole points.
        assert_eq!(placed(Vec2::new(400.0, 300.0), &retina), Rect::from_min_size(Pos2::new(554.0, 356.0), Vec2::new(404.0, 304.0)));
        // On the display under the pointer, else the main one.
        let both = [retina, plain];
        assert_eq!(display_under(&both, Pos2::new(2000.0, 500.0)), Some(&plain));
        assert_eq!(display_under(&both, Pos2::new(-50.0, 500.0)), Some(&retina));
        assert_eq!(display_under(&[], Pos2::ZERO), None);
    }

    #[test]
    fn scrolling_fades_it_in_steps_never_out_entirely() {
        let mut h = pin("pin-fade", Ok(picture(200, 100)), Vec2::new(200.0, 100.0), 1.0);
        assert_eq!(h.state().opacity, 1.0);
        wheel(&mut h, MouseWheelUnit::Line, -1.0, Modifiers::NONE);
        assert!((h.state().opacity - 0.9).abs() < 1e-5, "a notch down: 10% fainter");
        wheel(&mut h, MouseWheelUnit::Line, -3.0, Modifiers::NONE);
        assert!((h.state().opacity - 0.6).abs() < 1e-5);
        wheel(&mut h, MouseWheelUnit::Line, -20.0, Modifiers::NONE);
        assert_eq!(h.state().opacity, MIN_OPACITY, "never invisible");
        // A touchpad's little moves add up: 50 points a notch.
        wheel(&mut h, MouseWheelUnit::Point, 25.0, Modifiers::NONE);
        wheel(&mut h, MouseWheelUnit::Point, 25.0, Modifiers::NONE);
        assert!((h.state().opacity - 0.3).abs() < 1e-5);
        wheel(&mut h, MouseWheelUnit::Line, 20.0, Modifiers::NONE);
        assert_eq!(h.state().opacity, 1.0, "no more than opaque");
        assert_eq!(h.state().size, Vec2::new(200.0, 100.0), "fading doesn't zoom");

        assert_eq!(opacity_after(1.0, -1.0), 0.9);
        assert_eq!(opacity_after(0.25, -3.0), MIN_OPACITY);
    }

    #[test]
    fn command_scrolling_and_pinching_zoom_it_keeping_its_shape() {
        let mut h = pin("pin-zoom", Ok(picture(400, 200)), Vec2::new(200.0, 100.0), 2.0);
        assert_eq!(h.state().zoom(2.0), 1.0, "at its actual size: 400 pixels in 200 points");
        wheel(&mut h, MouseWheelUnit::Line, 1.0, Modifiers::COMMAND);
        let size = h.state().size;
        assert!((size.x - 220.0).abs() < 0.01 && (size.y - 110.0).abs() < 0.01, "10% bigger: {size:?}");
        assert!(asked(&h).contains(&ViewportCommand::InnerSize(size + Vec2::splat(2.0 * BORDER))), "{:?}", asked(&h));
        assert_eq!(h.state().opacity, 1.0, "zooming doesn't fade");
        wheel(&mut h, MouseWheelUnit::Line, 40.0, Modifiers::COMMAND);
        assert_eq!(h.state().size, Vec2::new(800.0, 400.0), "no more than 400%");
        wheel(&mut h, MouseWheelUnit::Line, -60.0, Modifiers::COMMAND);
        assert_eq!(h.state().size, Vec2::new(50.0, 25.0), "no less than 25%");
        // A pinch zooms by as much as the fingers spread.
        h.event(Event::Zoom(2.0));
        h.step();
        assert_eq!(h.state().size, Vec2::new(100.0, 50.0));
        h.event(Event::Zoom(100.0));
        h.step();
        assert_eq!(h.state().size, Vec2::new(800.0, 400.0), "the same limits");

        assert!((zoom_after(1.0, 1.0) - 1.1).abs() < 1e-5);
        assert_eq!(zoom_after(3.9, 5.0), MAX_ZOOM);
        assert_eq!(zoom_after(0.3, -5.0), MIN_ZOOM);
    }

    #[test]
    fn its_window_stays_within_what_the_graphics_card_can_draw() {
        // 5,000 pixels across at 4× would be 20,000.
        let mut h = pin("pin-zoom-gpu", Ok(picture(5000, 100)), Vec2::new(500.0, 10.0), 1.0);
        wheel(&mut h, MouseWheelUnit::Line, 40.0, Modifiers::COMMAND);
        let window = h.state().size + Vec2::splat(2.0 * BORDER);
        assert!(window.x <= 16384.0 && window.x > 16300.0, "{window:?}");
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer() {
        // 102 points into a window at 100 (100 into the picture): doubled, that point of the
        // picture is 200 in, so the window goes 100 to the left.
        assert_eq!(anchored(100.0, 102.0, 400.0, 800.0), 0.0);
        assert_eq!(anchored(100.0, 102.0, 400.0, 400.0), 100.0);
    }

    #[test]
    fn actual_size_puts_it_back_at_a_point_for_each_of_the_displays_pixels() {
        let mut h = pin("pin-actual", Ok(picture(400, 200)), Vec2::new(100.0, 50.0), 2.0);
        h.key_press_modifiers(Modifiers::COMMAND, Key::Num0);
        h.step();
        assert_eq!(h.state().size, Vec2::new(200.0, 100.0), "⌘0");
        wheel(&mut h, MouseWheelUnit::Line, 3.0, Modifiers::COMMAND);
        assert_ne!(h.state().size, Vec2::new(200.0, 100.0));
        let ctx = h.ctx.clone();
        h.state_mut().command(&ctx, Command::ActualSize);
        assert_eq!(h.state().size, Vec2::new(200.0, 100.0), "from the menu");
    }

    #[test]
    fn double_click_or_esc_closes_it() {
        let mut h = pin("pin-esc", Ok(picture(200, 100)), Vec2::new(200.0, 100.0), 1.0);
        press_esc(&mut h);
        assert!(asked(&h).contains(&ViewportCommand::Close));

        let mut h = pin("pin-double-click", Ok(picture(200, 100)), Vec2::new(200.0, 100.0), 1.0);
        let at = Pos2::new(60.0, 40.0);
        h.hover_at(at);
        h.step();
        assert!(!asked(&h).contains(&ViewportCommand::Close));
        for _ in 0..2 {
            for pressed in [true, false] {
                h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
            }
        }
        let mut closed = false;
        for _ in 0..4 {
            h.step();
            closed |= asked(&h).contains(&ViewportCommand::Close);
        }
        assert!(closed, "a double click closes it");
        assert_eq!(h.state().menus, 0, "a click isn't the menu");
    }

    #[test]
    fn dragging_moves_it() {
        let mut h = pin("pin-drag", Ok(picture(200, 100)), Vec2::new(200.0, 100.0), 1.0);
        h.drag_at(Pos2::new(60.0, 40.0));
        h.step();
        h.hover_at(Pos2::new(90.0, 60.0));
        h.step();
        assert!(asked(&h).contains(&ViewportCommand::StartDrag));
    }

    #[test]
    fn right_click_or_control_click_opens_the_menu() {
        let mut h = pin("pin-menu", Ok(picture(200, 100)), Vec2::new(200.0, 100.0), 1.0);
        let at = Pos2::new(60.0, 40.0);
        h.hover_at(at);
        h.step();
        for pressed in [true, false] {
            h.event(Event::PointerButton { pos: at, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE });
        }
        h.step();
        h.step();
        assert_eq!(h.state().menus, 1, "right-click");
        // Not so soon after that the two are a double click.
        h.run_steps(30);
        h.event(Event::ModifiersChanged(Modifiers::CTRL));
        for pressed in [true, false] {
            h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::CTRL });
        }
        h.event(Event::ModifiersChanged(Modifiers::NONE));
        h.run_steps(2);
        assert_eq!(h.state().menus, 2, "Control-click");
    }

    #[test]
    fn its_menu_is_windows_with_macs_keys() {
        let items: Vec<_> = MENU.iter().filter_map(|e| if let Entry::Item(title, command) = e { Some((*title, *command)) } else { None }).collect();
        assert_eq!(items, [("Copy", Command::Copy), ("Save to library", Command::Save), ("Actual size", Command::ActualSize), ("Close", Command::Close)]);
        assert_eq!(MENU[3], Entry::Separator);
        assert!(matches!(MENU[4], Entry::Note(hint) if hint.contains("fade") && hint.contains("zoom")));
        assert_eq!(Command::Copy.key(), ("c", true), "⌘C");
        assert_eq!(Command::ActualSize.key(), ("0", true), "⌘0");
        assert_eq!(Command::Close.key(), ("\u{1b}", false), "Esc");
        for (i, command) in Command::ALL.iter().enumerate() {
            assert_eq!(*command as usize, i, "what AppKit's menu gives back is which");
        }
    }

    #[test]
    fn copy_and_save_take_the_whole_picture() {
        let img = picture(300, 120);
        let mut h = pin("pin-copy-save", Ok(img.clone()), Vec2::new(75.0, 30.0), 1.0);
        h.key_press_modifiers(Modifiers::COMMAND, Key::C);
        h.step();
        assert_eq!(h.state().env.sandboxed().clipboard_image.as_ref(), Some(&img), "⌘C: as it is, not as shown");
        h.state().env.sandboxed().clipboard_image = None;
        h.event(Event::Copy);
        h.step();
        assert_eq!(h.state().env.sandboxed().clipboard_image.as_ref(), Some(&img), "what egui makes of ⌘C on a Mac");
        h.state().env.sandboxed().clipboard_image = None;
        let ctx = h.ctx.clone();
        h.state_mut().command(&ctx, Command::Copy);
        assert_eq!(h.state().env.sandboxed().clipboard_image.as_ref(), Some(&img), "from the menu");

        let dir = h.state().env.dir.clone();
        h.state_mut().command(&ctx, Command::Save);
        let saved: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "png")).collect();
        assert_eq!(saved.len(), 1, "{saved:?}");
        let name = saved[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("Screenshot "), "named as captures are: {name}");
        assert_eq!(image::open(&saved[0]).unwrap().to_rgba8(), img, "in the library, at its own size");
        assert!(h.state().note.is_none(), "nothing went wrong");
        h.state_mut().command(&ctx, Command::Close);
        h.step();
        assert!(asked(&h).contains(&ViewportCommand::Close), "from the menu");
    }

    #[test]
    fn a_save_that_fails_says_why_on_the_pin() {
        let mut h = pin("pin-save-fails", Ok(picture(100, 100)), Vec2::new(100.0, 100.0), 1.0);
        // The library's folder is a file.
        let blocked = h.state().env.dir.join("blocked");
        std::fs::write(&blocked, "").unwrap();
        h.state_mut().env.dir = blocked;
        let ctx = h.ctx.clone();
        h.state_mut().command(&ctx, Command::Save);
        assert!(h.state().note.as_ref().is_some_and(|(note, _)| note.starts_with("Couldn't save: ")), "{:?}", h.state().note);
    }

    #[test]
    fn a_file_that_cant_be_read_says_why() {
        let dir = gallery::sandbox_dir("pin-unreadable");
        let not_a_picture = dir.join("notes.png");
        std::fs::write(&not_a_picture, "not a picture").unwrap();
        let why = read(&not_a_picture, false).unwrap_err();
        assert!(why.starts_with("Couldn't read notes.png: "), "{why}");
        assert!(read(&dir.join("gone.png"), false).unwrap_err().starts_with("Couldn't read gone.png: "));

        let mut h = pin("pin-unreadable-window", Err(why.clone()), FAILED_SIZE - Vec2::splat(2.0 * BORDER), 1.0);
        h.step();
        assert!(h.query_by_label_contains("Couldn't read notes.png").is_some(), "it says so, rather than being empty");
        assert!(h.query_by_label_contains("Esc or double-click to close").is_some());
        let at = Pos2::new(40.0, 40.0);
        for pressed in [true, false] {
            h.event(Event::PointerButton { pos: at, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE });
        }
        h.run_steps(2);
        assert_eq!(h.state().menus, 0, "nothing to copy or save");
        press_esc(&mut h);
        assert!(asked(&h).contains(&ViewportCommand::Close));
    }

    #[test]
    fn the_editors_picture_is_deleted_once_read_and_a_librarys_file_never_is() {
        let dir = gallery::sandbox_dir("pin-temporary");
        let img = picture(64, 32);
        let temporary = write_temporary(&img, &dir.join("run")).unwrap();
        assert!(temporary.starts_with(dir.join("run")) && temporary.exists());
        assert_eq!(read(&temporary, true).unwrap(), img);
        assert!(!temporary.exists(), "deleted once read");
        // Even when it can't be read: it was only ever for the pin.
        let broken = dir.join("run").join("pin-broken.png");
        std::fs::write(&broken, "half a picture").unwrap();
        assert!(read(&broken, true).is_err());
        assert!(!broken.exists());

        let library = dir.join("Screenshot a.png");
        img.save(&library).unwrap();
        assert_eq!(read(&library, false).unwrap(), img);
        assert!(library.exists(), "the library's file stays");
    }

    #[test]
    fn its_shown_opaque_as_windows_does() {
        let dir = gallery::sandbox_dir("pin-opaque");
        let path = dir.join("see-through.png");
        RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 0])).save(&path).unwrap();
        assert!(read(&path, false).unwrap().pixels().all(|p| *p == image::Rgba([10, 20, 30, 255])));
    }
}
