//! Picking the part of the screen to record or capture, on Linux and macOS: a full-screen window
//! showing a frame of the screen to drag a rectangle on.
//! `rsnip --pick-area <frame.png> [capture|text|scroll]` prints the area in the frame's pixels as
//! "x y width height", or nothing if it was cancelled.
//!
//! On macOS it's shown on every display at once, as Windows' overlay is (see `Request`): a window
//! on each over its own frame (`--frame <frame.png>` for each display after the first), and the
//! answer then ends with the number of the frame it was picked on (see `picking::Picked`). Given
//! the windows that were on the screen (`--windows <file>`), the window under the pointer is
//! outlined and a click takes it; M shows or hides a magnifier by the pointer (`--magnifier`: shown
//! from the start).
//!
//! The area is measured on the frame as shown, so it's right whichever screen the window opens on.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Key, Pos2, Rect, Sense, Stroke, StrokeKind, TextureFilter, TextureOptions, Vec2, ViewportBuilder, ViewportCommand, ViewportId};

use super::picking::{self, Picked};
use super::recorder::Area;
use super::theme::ACCENT;

/// Areas smaller than this (in frame pixels) are taken as a click, not a drag.
const MIN_SIZE: f32 = 16.0;

/// What the area is for, which the window says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Purpose {
    Record,
    Capture,
    /// Copying the text in it.
    Text,
    /// A scrolling capture of what's in it.
    Scroll,
}

impl Purpose {
    /// As given to `rsnip --pick-area`; recording, if it's missing.
    pub fn parse(name: Option<&str>) -> Purpose {
        match name {
            Some("capture") => Purpose::Capture,
            Some("text") => Purpose::Text,
            Some("scroll") => Purpose::Scroll,
            _ => Purpose::Record,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Purpose::Record => "record",
            Purpose::Capture => "capture",
            Purpose::Text => "text",
            Purpose::Scroll => "scroll",
        }
    }

    /// What to choose, for the window's title and hint.
    fn what(self) -> &'static str {
        match self {
            Purpose::Record => "the area to record",
            Purpose::Capture => "the area to capture",
            Purpose::Text => "the text to copy",
            Purpose::Scroll => "the part that scrolls",
        }
    }
}

/// What `rsnip --pick-area` is asked: `<frame.png> [purpose] [--frame <frame.png>]…
/// [--windows <file>] [--magnifier]`. The first frame and the purpose are as they always were; each
/// `--frame` is another display's, shown in a window of its own; `--windows` names the file of the
/// windows that can be clicked (see `picking::write_windows`), which turns on what macOS's picker
/// does beyond Linux's (clicking a window, the magnifier, Windows' click and drag); `--magnifier`
/// shows the magnifier from the start.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Request {
    pub frames: Vec<PathBuf>,
    pub purpose: Purpose,
    pub windows: Option<PathBuf>,
    pub magnifier: bool,
}

impl Request {
    /// What follows `--pick-area` on the command line; `None` if there's no frame, or a `--frame` or
    /// `--windows` without its file. Anything else it doesn't know is ignored, as before.
    pub fn parse(args: &[String]) -> Option<Request> {
        let (first, rest) = args.split_first()?;
        let named = rest.first().filter(|a| !a.starts_with("--"));
        let mut request = Request { frames: vec![first.into()], purpose: Purpose::parse(named.map(String::as_str)), windows: None, magnifier: false };
        let mut flags = rest[usize::from(named.is_some())..].iter();
        let file = |flags: &mut std::slice::Iter<String>| flags.next().filter(|f| !f.starts_with("--")).map(PathBuf::from);
        while let Some(flag) = flags.next() {
            match flag.as_str() {
                "--frame" => request.frames.push(file(&mut flags)?),
                "--windows" => request.windows = Some(file(&mut flags)?),
                "--magnifier" => request.magnifier = true,
                _ => {}
            }
        }
        Some(request)
    }

    /// What to give `rsnip --pick-area` to ask this (what `parse` reads).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))] // Linux's captures give one frame by hand.
    pub fn arguments(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::new();
        let mut frames = self.frames.iter();
        if let Some(first) = frames.next() {
            args.extend([first.into(), self.purpose.name().into()]);
        }
        for frame in frames {
            args.extend(["--frame".into(), frame.into()]);
        }
        if let Some(windows) = &self.windows {
            args.extend(["--windows".into(), windows.into()]);
        }
        if self.magnifier {
            args.push("--magnifier".into());
        }
        args
    }
}

/// Shows the frames and waits for an area on one of them; `None` if cancelled, or a frame or the
/// windows file can't be read.
pub fn run(request: &Request) -> Option<Picked> {
    let frames: Vec<image::RgbaImage> = request.frames.iter().map(|f| image::open(f).ok().map(|i| i.to_rgba8())).collect::<Option<_>>()?;
    let windows = match &request.windows {
        Some(file) => match std::fs::read_to_string(file).map_err(|e| e.to_string()).and_then(|text| picking::read_windows(&text, frames.len())) {
            Ok(windows) => Some(windows),
            Err(e) => {
                eprintln!("Couldn't read the windows to pick from in {}: {e}", file.display());
                return None;
            }
        },
        None => None,
    };
    let picked = Arc::new(Mutex::new(None));
    let result = picked.clone();
    let purpose = request.purpose;
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title(purpose, 0))
            .with_app_id("rsnip")
            .with_fullscreen(true)
            .with_decorations(false),
        ..Default::default()
    };
    #[allow(unused_mut)] // Only macOS changes them.
    let mut others: Vec<ViewportBuilder> = (1..frames.len()).map(|i| options.viewport.clone().with_title(title(purpose, i))).collect();
    #[cfg(target_os = "macos")]
    let on = on_displays(&request.frames, &mut others);
    let magnifier = request.magnifier;
    let app = Box::new(move |cc: &eframe::CreationContext| -> Result<Box<dyn eframe::App>, _> {
        let report = Box::new(move |answer: Option<Picked>| {
            if let Ok(mut picked) = result.lock() {
                *picked = answer;
            }
        });
        #[allow(unused_mut)]
        let mut picker = Picker::with(&cc.egui_ctx, frames, purpose, windows, magnifier, others, report);
        #[cfg(target_os = "macos")]
        {
            picker.on = on;
        }
        Ok(Box::new(picker))
    });
    #[cfg(target_os = "macos")]
    let app = over_the_display(&request.frames[0], &mut options, app);
    super::platform::launch_options(super::platform::Role::Picker, &mut options);
    eframe::run_native("RSnip area", options, app).ok()?;
    let area = picked.lock().ok()?.take();
    area
}

/// The title of the window over the `n`th frame: the first as it always was, the others numbered
/// (on macOS they're found by it, see `OnDisplay`).
fn title(purpose: Purpose, n: usize) -> String {
    match n {
        0 => format!("RSnip: choose {}", purpose.what()),
        n => format!("RSnip: choose {} ({})", purpose.what(), n + 1),
    }
}

/// On macOS the window covers the display the frame came from (see `mac::screen::frame_name`), its
/// menu bar and Dock too, rather than going full screen, which would slide it into a Space of its
/// own: borderless, above everything, the frame pixel for pixel. Native full screen if there's no
/// display to be found.
#[cfg(target_os = "macos")]
fn over_the_display(frame: &std::path::Path, options: &mut eframe::NativeOptions, app: eframe::AppCreator<'static>) -> eframe::AppCreator<'static> {
    use crate::mac::{app, screen};
    let Some(display) = screen::display_of_frame(frame) else { return app };
    options.viewport = app::covering(options.viewport.clone(), &display);
    Box::new(move |cc| {
        if let Some(window) = app::ns_window(cc) {
            app::cover(&window, &display);
        }
        app(cc)
    })
}

/// What a window of the picker on macOS needs besides its frame: the display it covers, and for
/// the windows after the first (whose `NSWindow` eframe doesn't hand over), its title to find it by
/// and the window once found.
#[cfg(target_os = "macos")]
#[derive(Default)]
struct OnDisplay {
    display: Option<crate::mac::screen::Display>,
    title: String,
    window: Option<objc2::rc::Retained<objc2_app_kit::NSWindow>>,
    /// How far down its display's notch reaches, once the window's found.
    notch: f32,
    /// It's been asked to take the keyboard, and hasn't yet.
    asked_for_keys: bool,
}

/// What the windows over each frame have on macOS, the first's display as `over_the_display` finds
/// it; and the viewports of the frames after the first, made to cover their displays.
#[cfg(target_os = "macos")]
fn on_displays(frames: &[PathBuf], others: &mut [ViewportBuilder]) -> Vec<OnDisplay> {
    use crate::mac::{app, screen};
    let mut on = vec![OnDisplay { display: frames.first().and_then(|f| screen::display_of_frame(f)), ..Default::default() }];
    for (frame, viewport) in frames.iter().skip(1).zip(others) {
        let display = screen::display_named_in(frame);
        let title = viewport.title.clone().unwrap_or_default();
        if let Some(display) = &display {
            *viewport = app::covering(viewport.clone(), display);
        }
        on.push(OnDisplay { display, title, ..Default::default() });
    }
    on
}

#[cfg(target_os = "macos")]
impl OnDisplay {
    /// Puts the window over its display (as `over_the_display` does the first) once it's there:
    /// eframe makes it as the viewport is first shown, just before showing what's in it.
    fn cover(&mut self) {
        use crate::mac::app;
        if self.window.is_some() {
            return;
        }
        let (Some(display), Some(window)) = (self.display, app::window_titled(&self.title)) else { return };
        app::cover(&window, &display);
        self.notch = app::notch_height(&window);
        self.window = Some(window);
    }

    /// Gives the window the keyboard when the pointer comes onto its display. macOS only tells the
    /// window that has the keyboard where the pointer moves, so this is how another display's
    /// window comes to outline what's under the pointer, magnify it and take Esc, Return and M there.
    fn follow_pointer(&mut self, ctx: &egui::Context) {
        let Some(display) = self.display else { return };
        let at = crate::mac::app::pointer();
        let here = display.frame.contains((f64::from(at.x), f64::from(at.y)));
        if ctx.input(|i| i.viewport().focused) == Some(true) {
            self.asked_for_keys = false;
        } else if here && !self.asked_for_keys {
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            self.asked_for_keys = true;
        }
    }
}

/// What the windows over the frames share: what's picked for, how, and the answer once there is one.
struct Shared {
    purpose: Purpose,
    /// Clicking a window, the magnifier and Windows' click and drag, which macOS's picker has (it's
    /// given the windows); otherwise the picker is Linux's.
    overlay: bool,
    /// Whether the magnifier is showing (M shows or hides it).
    magnifier: bool,
    /// Each frame's size in pixels.
    sizes: Vec<(u32, u32)>,
    /// The frame the pointer was last over, for Return.
    pointer_on: Option<usize>,
    /// What was picked (`None` inside if it was cancelled), once it's done.
    answer: Option<Option<Picked>>,
}

impl Shared {
    /// Done: the answer kept, and every window closed with the first.
    fn finish(&mut self, ctx: &egui::Context, answer: Option<Picked>) {
        self.answer = Some(answer);
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
    }

    /// The line at the top, which says what can be done.
    fn hint(&self) -> String {
        if self.overlay {
            format!("Drag over {}   ·   Click a window   ·   Return: this whole screen   ·   M: magnifier   ·   Esc: cancel", self.purpose.what())
        } else {
            format!("Drag over {}   ·   Enter: the whole screen   ·   Esc: cancel", self.purpose.what())
        }
    }
}

/// The button held down on macOS's picker: where (in points), what a click there takes (the window
/// under it, or the whole frame), and whether it's moved far enough to be a drag.
#[derive(Clone, Copy, Debug)]
struct Press {
    at: Pos2,
    target: picking::Area,
    dragging: bool,
}

/// One frame, and the window it's shown in.
struct Pane {
    /// Its number among the frames.
    index: usize,
    /// The frame, until it's first shown (see `shown_frame`).
    frame: Option<image::RgbaImage>,
    texture: Option<egui::TextureHandle>,
    /// The frame's size in pixels.
    size: Vec2,
    /// Where the drag started, in frame pixels (Linux's picker).
    start: Option<Pos2>,
    /// The windows that can be clicked, front to back, in frame pixels (macOS's).
    windows: Vec<picking::Area>,
    press: Option<Press>,
    /// Where the pointer was last seen over it, in points.
    last: Option<Pos2>,
}

impl Pane {
    fn new(index: usize, image: image::RgbaImage, windows: Vec<picking::Area>) -> Pane {
        let size = Vec2::new(image.width() as f32, image.height() as f32);
        Pane { index, frame: Some(image), texture: None, size, start: None, windows, press: None, last: None }
    }

    fn pixels(&self) -> (u32, u32) {
        (self.size.x as u32, self.size.y as u32)
    }

    /// The frame as a texture, made when first shown: only then does egui know how large a texture
    /// the GPU takes (before, it assumes 2048, less than a 4K or Retina screen is wide). One larger
    /// still is shown smaller; areas are picked in the frame's own pixels all the same. The
    /// magnifier (`overlay`) enlarges it without smoothing, so its pixels stay square and sharp.
    fn shown_frame(&mut self, ctx: &egui::Context, overlay: bool) -> egui::TextureId {
        if let Some(frame) = self.frame.take() {
            let frame = fitting(frame, ctx.input(|i| i.max_texture_side) as u32);
            let size = [frame.width() as usize, frame.height() as usize];
            let options = if overlay { TextureOptions { magnification: TextureFilter::Nearest, ..TextureOptions::LINEAR } } else { TextureOptions::LINEAR };
            let name = if self.index == 0 { "frame".to_string() } else { format!("frame-{}", self.index) };
            self.texture = Some(ctx.load_texture(name, egui::ColorImage::from_rgba_unmultiplied(size, frame.as_raw()), options));
        }
        self.texture.as_ref().expect("made from the frame").id()
    }

    /// Where the pointer is in macOS's picker and what it marks (in frame pixels): the area being
    /// dragged, or else what a click takes, the window under the pointer or the whole frame. A
    /// release picks it. `to_frame` turns points into frame pixels.
    fn follow(&mut self, ctx: &egui::Context, shared: &mut Shared, to_frame: impl Fn(Pos2) -> Pos2) -> (Option<Pos2>, Option<picking::Area>) {
        let (hover, pressed, released, origin) = ctx.input(|i| (i.pointer.hover_pos(), i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.press_origin()));
        if let Some(p) = hover {
            self.last = Some(p);
            shared.pointer_on = Some(self.index);
        }
        let size = self.pixels();
        let pixel = |p: Pos2| picking::pixel_at(to_frame(p), size);
        let whole = picking::Area { x: 0, y: 0, width: size.0, height: size.1 };
        let under = |p: Pos2| picking::window_under(&self.windows, pixel(p)).unwrap_or(whole);
        if pressed {
            self.press = origin.or(hover).map(|at| Press { at, target: under(at), dragging: false });
        }
        if let (Some(press), Some(p)) = (self.press.as_mut(), hover) {
            press.dragging |= picking::is_drag(press.at, p);
        }
        let marked = match self.press {
            Some(press) if press.dragging => self.last.map(|p| picking::dragged(pixel(press.at), pixel(p))),
            Some(press) => Some(press.target),
            None => hover.map(under),
        };
        if released {
            if let Some(press) = self.press.take() {
                shared.finish(ctx, Some(Picked { frame: self.index, area: marked.unwrap_or(press.target) }));
            }
        }
        (hover, marked)
    }

    /// Shows the frame in `ui` (the whole of its window) and takes what's done there. `notch` is
    /// how far down the screen a MacBook's camera housing reaches.
    fn show(&mut self, ui: &mut egui::Ui, shared: &mut Shared, notch: f32) {
        let ctx = ui.ctx().clone();
        let frame = self.shown_frame(&ctx, shared.overlay);
        let screen = ui.max_rect();
        let size = self.size;
        // The frame fitted to the window.
        let scale = (screen.width() / size.x).min(screen.height() / size.y);
        let shown = Rect::from_center_size(screen.center(), size * scale);
        let to_frame = |p: Pos2| (((p - shown.min) / scale).to_pos2()).clamp(Pos2::ZERO, size.to_pos2());
        let to_screen = |p: Pos2| shown.min + p.to_vec2() * scale;

        let response = ui.allocate_rect(screen, Sense::drag());
        let painter = ui.painter();
        painter.rect_filled(screen, 0.0, Color32::BLACK);
        painter.image(frame, shown, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        ctx.set_cursor_icon(egui::CursorIcon::Crosshair);

        if !shared.overlay && response.drag_started() {
            self.start = response.interact_pointer_pos().map(to_frame);
        }
        let current = response.interact_pointer_pos().map(to_frame);
        let (pointer, selection) = if shared.overlay {
            let (pointer, marked) = self.follow(&ctx, shared, to_frame);
            let pixels = |a: picking::Area| Rect::from_min_max(to_screen(Pos2::new(a.x as f32, a.y as f32)), to_screen(Pos2::new((a.x + a.width) as f32, (a.y + a.height) as f32)));
            (pointer, marked.map(|a| (pixels(a), format!("{} × {}", a.width, a.height))))
        } else {
            let selection = self.start.zip(current).map(|(a, b)| Rect::from_two_pos(to_screen(a), to_screen(b)));
            (None, selection.map(|sel| (sel, format!("{} × {}", (sel.width() / scale).round(), (sel.height() / scale).round()))))
        };
        // Dim everything but the selection.
        let dim = Color32::from_black_alpha(130);
        match selection {
            Some((sel, label_text)) => {
                for r in [
                    Rect::from_min_max(shown.min, Pos2::new(shown.max.x, sel.min.y)),
                    Rect::from_min_max(Pos2::new(shown.min.x, sel.max.y), shown.max),
                    Rect::from_min_max(Pos2::new(shown.min.x, sel.min.y), Pos2::new(sel.min.x, sel.max.y)),
                    Rect::from_min_max(Pos2::new(sel.max.x, sel.min.y), Pos2::new(shown.max.x, sel.max.y)),
                ] {
                    painter.rect_filled(r, 0.0, dim);
                }
                painter.rect_stroke(sel, 0.0, Stroke::new(2.0f32, ACCENT), StrokeKind::Outside);
                let label = Pos2::new(sel.min.x, (sel.min.y - 6.0).max(screen.min.y + 18.0));
                painter.text(label, Align2::LEFT_BOTTOM, label_text, FontId::proportional(14.0), Color32::WHITE);
            }
            None => {
                painter.rect_filled(shown, 0.0, dim);
            }
        }

        let galley = painter.layout_no_wrap(shared.hint(), FontId::proportional(16.0), Color32::WHITE);
        // Below a MacBook's notch, which the window reaches up to.
        let hint_y = screen.min.y + 40.0 + notch;
        let pill = Rect::from_center_size(Pos2::new(screen.center().x, hint_y), galley.size() + Vec2::new(32.0, 16.0));
        painter.rect_filled(pill, CornerRadius::same(20), Color32::from_black_alpha(200));
        painter.galley(pill.center() - galley.size() / 2.0, galley, Color32::WHITE);

        if let Some(p) = pointer.filter(|_| shared.magnifier) {
            magnify(painter, frame, p, picking::pixel_at(to_frame(p), self.pixels()), self.pixels(), screen);
        }

        // One too small to be meant is ignored: drag again.
        if !shared.overlay && response.drag_stopped() {
            if let Some(area) = self.start.take().zip(current).and_then(|(a, b)| area_between(a, b, self.size)) {
                shared.finish(&ctx, Some(Picked { frame: self.index, area: picking::Area { x: area.x, y: area.y, width: area.width, height: area.height } }));
            }
        }
        if shared.overlay && ctx.input(|i| i.key_pressed(Key::M)) {
            shared.magnifier = !shared.magnifier;
        }
        if ctx.input(|i| i.key_pressed(Key::Enter)) {
            // On macOS's picker, the screen the pointer is on, whichever window has the keyboard.
            let on = if shared.overlay { shared.pointer_on.unwrap_or(self.index) } else { self.index };
            let (width, height) = shared.sizes.get(on).copied().unwrap_or(self.pixels());
            shared.finish(&ctx, Some(Picked { frame: on, area: picking::Area { x: 0, y: 0, width, height } }));
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) || ctx.input(|i| i.viewport().close_requested()) && shared.answer.is_none() {
            shared.finish(&ctx, None);
        }
    }
}

/// The magnifier's label: the pointer's pixel, and as wide as the widest it can say.
const MAGNIFIER_WIDEST: &str = "00000, 00000";

/// The magnifier's label's background (Windows' `PILL`).
const MAGNIFIER_PILL: Color32 = Color32::from_rgb(0x20, 0x20, 0x20);

/// Draws the magnifier for the pointer at `p` (in points) on `screen`, over `pixel` of a frame
/// `size` pixels shown from `frame`: the pixels round it enlarged, the one under the pointer marked
/// in white and black, framed in the accent colour, and its position under it, as Windows' overlay
/// draws its own (`overlay::State::draw_magnifier`).
fn magnify(painter: &egui::Painter, frame: egui::TextureId, p: Pos2, pixel: (u32, u32), size: (u32, u32), screen: Rect) {
    use picking::{MAGNIFIER_GAP, MAGNIFIER_SPAN, MAGNIFIER_ZOOM};
    let font = FontId::proportional(14.0);
    let widest = painter.layout_no_wrap(MAGNIFIER_WIDEST.into(), font.clone(), Color32::WHITE).size();
    let (magnifier, label) = picking::magnifier_layout(p, MAGNIFIER_SPAN as f32 * MAGNIFIER_ZOOM, widest + Vec2::new(20.0, 8.0), MAGNIFIER_GAP, screen);
    painter.rect_filled(magnifier, 0.0, Color32::BLACK);
    let (source, (cell_x, cell_y)) = picking::magnifier_source(pixel, size);
    let at = |x: u32, y: u32| Pos2::new(x as f32 / size.0 as f32, y as f32 / size.1 as f32);
    let uv = Rect::from_min_max(at(source.x, source.y), at(source.x + source.width, source.y + source.height));
    let drawn = Rect::from_min_size(magnifier.min + Vec2::new(cell_x as f32, cell_y as f32) * MAGNIFIER_ZOOM, Vec2::new(source.width as f32, source.height as f32) * MAGNIFIER_ZOOM);
    painter.image(frame, drawn, uv, Color32::WHITE);
    let marked = picking::marked_cell(magnifier);
    painter.rect_stroke(marked, 0.0, Stroke::new(1.0, Color32::WHITE), StrokeKind::Inside);
    painter.rect_stroke(marked, 0.0, Stroke::new(1.0, Color32::BLACK), StrokeKind::Outside);
    painter.rect_stroke(magnifier, 0.0, Stroke::new(1.0, ACCENT), StrokeKind::Outside);
    painter.rect_filled(label, CornerRadius::same(4), MAGNIFIER_PILL);
    painter.text(label.center(), Align2::CENTER_CENTER, format!("{}, {}", pixel.0, pixel.1), font, Color32::WHITE);
}

/// The picker: a window over each frame, the first eframe's own and the others viewports of it.
struct Picker {
    panes: Vec<Pane>,
    shared: Shared,
    /// The viewports of the frames after the first.
    others: Vec<ViewportBuilder>,
    /// Told the answer once there is one.
    report: Box<dyn FnMut(Option<Picked>)>,
    /// What each window needs on macOS (none in tests).
    #[cfg(target_os = "macos")]
    on: Vec<OnDisplay>,
}

impl Picker {
    /// Linux's picker, on one frame; `picked` is set to the area once it's picked.
    #[cfg(test)]
    fn new(ctx: &egui::Context, image: &image::RgbaImage, purpose: Purpose, picked: Arc<Mutex<Option<Area>>>) -> Picker {
        let report = Box::new(move |answer: Option<Picked>| {
            if let Ok(mut picked) = picked.lock() {
                *picked = answer.map(|p| Area { x: p.area.x, y: p.area.y, width: p.area.width, height: p.area.height });
            }
        });
        Picker::with(ctx, vec![image.clone()], purpose, None, false, Vec::new(), report)
    }

    /// The picker on `frames`, with the windows that can be clicked on each (macOS's picker) or
    /// without (Linux's); the magnifier showing from the start if `magnifier`. `others` are the
    /// viewports of the frames after the first.
    fn with(_ctx: &egui::Context, frames: Vec<image::RgbaImage>, purpose: Purpose, windows: Option<Vec<Vec<picking::Area>>>, magnifier: bool, others: Vec<ViewportBuilder>, report: Box<dyn FnMut(Option<Picked>)>) -> Picker {
        let overlay = windows.is_some();
        let mut windows = windows.unwrap_or_default().into_iter();
        let sizes = frames.iter().map(|f| f.dimensions()).collect();
        let panes = frames.into_iter().enumerate().map(|(i, frame)| Pane::new(i, frame, windows.next().unwrap_or_default())).collect();
        let shared = Shared { purpose, overlay, magnifier: overlay && magnifier, sizes, pointer_on: None, answer: None };
        Picker {
            panes,
            shared,
            others,
            report,
            #[cfg(target_os = "macos")]
            on: Vec::new(),
        }
    }
}

/// `frame`, made smaller if need be to have no side over `max`.
fn fitting(frame: image::RgbaImage, max: u32) -> image::RgbaImage {
    let longest = frame.width().max(frame.height());
    if longest <= max || max == 0 {
        return frame;
    }
    let side = |s: u32| ((u64::from(s) * u64::from(max) / u64::from(longest)) as u32).max(1);
    image::imageops::resize(&frame, side(frame.width()), side(frame.height()), image::imageops::FilterType::Triangle)
}

/// The selection between two points in frame pixels, inside the frame.
pub fn area_between(a: Pos2, b: Pos2, size: Vec2) -> Option<Area> {
    let r = Rect::from_two_pos(a, b).intersect(Rect::from_min_size(Pos2::ZERO, size));
    (r.width() >= MIN_SIZE && r.height() >= MIN_SIZE).then(|| Area {
        x: r.min.x.round() as u32,
        y: r.min.y.round() as u32,
        width: r.width().round() as u32,
        height: r.height().round() as u32,
    })
}

impl eframe::App for Picker {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        #[cfg(not(target_os = "macos"))]
        let notch = 0.0;
        #[cfg(target_os = "macos")]
        let notch = crate::mac::app::ns_window(_frame).map_or(0.0, |w| crate::mac::app::notch_height(&w));
        #[cfg(target_os = "macos")]
        if self.panes.len() > 1 {
            if let Some(on) = self.on.first_mut() {
                on.follow_pointer(&ctx);
            }
        }
        let (first, others) = self.panes.split_first_mut().expect("a frame at least");
        first.show(ui, &mut self.shared, notch);
        for (pane, viewport) in others.iter_mut().zip(&self.others) {
            let shared = &mut self.shared;
            #[cfg(target_os = "macos")]
            let mut on = self.on.get_mut(pane.index);
            ctx.show_viewport_immediate(ViewportId::from_hash_of(("rsnip-frame", pane.index)), viewport.clone(), |ui, _| {
                #[cfg(not(target_os = "macos"))]
                let notch = 0.0;
                #[cfg(target_os = "macos")]
                let notch = on.as_mut().map_or(0.0, |on| {
                    on.cover();
                    on.follow_pointer(ui.ctx());
                    on.notch
                });
                pane.show(ui, shared, notch);
            });
        }
        if let Some(answer) = self.shared.answer {
            (self.report)(answer);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use egui_kittest::Harness;

    use super::*;

    /// The picker on a 1920 × 1080 frame, in a window half that size.
    fn picker() -> (Harness<'static, Picker>, Arc<Mutex<Option<Area>>>) {
        let picked = Arc::new(Mutex::new(None));
        let result = picked.clone();
        let image = image::RgbaImage::from_pixel(1920, 1080, image::Rgba([40, 80, 160, 255]));
        let h = Harness::builder().with_size(Vec2::new(960.0, 540.0)).build_eframe(move |cc| Picker::new(&cc.egui_ctx, &image, Purpose::Record, result));
        (h, picked)
    }

    #[test]
    fn says_what_its_for() {
        assert_eq!(["record", "capture", "text", "scroll", "junk"].map(|n| Purpose::parse(Some(n))), [Purpose::Record, Purpose::Capture, Purpose::Text, Purpose::Scroll, Purpose::Record]);
        assert_eq!(Purpose::parse(None), Purpose::Record, "as it was before screenshots");
        for p in [Purpose::Record, Purpose::Capture, Purpose::Text, Purpose::Scroll] {
            assert_eq!(Purpose::parse(Some(p.name())), p);
        }
    }

    #[test]
    fn dragging_picks_the_area_in_the_frames_pixels() {
        let (mut h, picked) = picker();
        h.step();
        h.hover_at(Pos2::new(100.0, 50.0));
        h.drag_at(Pos2::new(100.0, 50.0));
        h.step();
        for x in [200.0, 300.0, 400.0] {
            h.hover_at(Pos2::new(x, 250.0));
            h.step();
        }
        h.drop_at(Pos2::new(400.0, 250.0));
        h.step();
        h.step();
        assert_eq!(*picked.lock().unwrap(), Some(Area { x: 200, y: 100, width: 600, height: 400 }));
    }

    /// A window exactly over a Retina display (as on macOS) shows its frame one pixel to a pixel, so
    /// a drag is measured in the screen's own pixels.
    #[test]
    fn picks_pixel_for_pixel_over_a_retina_display() {
        let picked = Arc::new(Mutex::new(None));
        let result = picked.clone();
        let image = image::RgbaImage::from_pixel(3274, 2048, image::Rgba([40, 80, 160, 255]));
        let mut h = Harness::builder().with_size(Vec2::new(1637.0, 1024.0)).with_pixels_per_point(2.0).build_eframe(move |cc| Picker::new(&cc.egui_ctx, &image, Purpose::Capture, result));
        h.step();
        h.hover_at(Pos2::new(100.5, 50.0));
        h.drag_at(Pos2::new(100.5, 50.0));
        h.step();
        for x in [200.0, 300.0] {
            h.hover_at(Pos2::new(x, 250.5));
            h.step();
        }
        h.drop_at(Pos2::new(300.0, 250.5));
        h.step();
        h.step();
        assert_eq!(*picked.lock().unwrap(), Some(Area { x: 201, y: 100, width: 399, height: 401 }), "points times two");
    }

    /// A 4K or Retina screen is wider than the 2048 egui allows a texture before its first frame.
    #[test]
    fn shows_a_frame_wider_than_egui_first_allows() {
        let picked = Arc::new(Mutex::new(None));
        let result = picked.clone();
        let image = image::RgbaImage::from_pixel(3840, 2160, image::Rgba([40, 80, 160, 255]));
        let mut h = Harness::builder().with_size(Vec2::new(960.0, 540.0)).build_eframe(move |cc| Picker::new(&cc.egui_ctx, &image, Purpose::Capture, result));
        h.step();
        h.key_press(Key::Enter);
        h.step();
        assert_eq!(*picked.lock().unwrap(), Some(Area { x: 0, y: 0, width: 3840, height: 2160 }), "in the frame's own pixels");
    }

    #[test]
    fn shrinks_a_frame_only_when_the_gpu_takes_less() {
        let frame = || image::RgbaImage::new(4000, 1000);
        assert_eq!(fitting(frame(), 8192).dimensions(), (4000, 1000));
        assert_eq!(fitting(frame(), 2000).dimensions(), (2000, 500));
        assert_eq!(fitting(image::RgbaImage::new(1000, 4000), 2000).dimensions(), (500, 2000));
    }

    #[test]
    fn enter_picks_the_whole_frame_and_esc_nothing() {
        let (mut h, picked) = picker();
        h.step();
        h.key_press(Key::Enter);
        h.step();
        assert_eq!(*picked.lock().unwrap(), Some(Area { x: 0, y: 0, width: 1920, height: 1080 }));

        let (mut h, picked) = picker();
        h.step();
        h.key_press(Key::Escape);
        h.step();
        assert_eq!(*picked.lock().unwrap(), None);
    }

    #[test]
    fn an_area_is_inside_the_frame_and_big_enough() {
        let size = Vec2::new(1920.0, 1080.0);
        assert_eq!(area_between(Pos2::new(500.0, 400.0), Pos2::new(100.0, 50.0), size), Some(Area { x: 100, y: 50, width: 400, height: 350 }));
        assert_eq!(area_between(Pos2::new(1800.0, 1000.0), Pos2::new(2500.0, 1500.0), size), Some(Area { x: 1800, y: 1000, width: 120, height: 80 }));
        assert_eq!(area_between(Pos2::new(10.0, 10.0), Pos2::new(15.0, 100.0), size), None, "a click, not a drag");
    }

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn reads_the_command_line_as_before_with_one_frame() {
        let one = |frame: &str, purpose| Request { frames: vec![frame.into()], purpose, windows: None, magnifier: false };
        assert_eq!(Request::parse(&args("/tmp/frame.png")), Some(one("/tmp/frame.png", Purpose::Record)));
        assert_eq!(Request::parse(&args("/tmp/frame.png capture")), Some(one("/tmp/frame.png", Purpose::Capture)));
        assert_eq!(Request::parse(&args("/tmp/frame.png junk")), Some(one("/tmp/frame.png", Purpose::Record)), "recording, as before");
        assert_eq!(Request::parse(&args("/tmp/frame.png --full")), Some(one("/tmp/frame.png", Purpose::Record)), "what it doesn't know is ignored");
        assert_eq!(Request::parse(&[]), None, "no frame");
        let request = one("/tmp/frame.png", Purpose::Text);
        assert_eq!(request.arguments(), ["/tmp/frame.png", "text"].map(OsString::from), "the command line Linux has always given");
    }

    #[test]
    fn reads_every_displays_frame_and_the_windows() {
        let request = Request::parse(&args("/tmp/a.png scroll --frame /tmp/b.png --frame /tmp/c.png --windows /tmp/w.txt --magnifier")).unwrap();
        assert_eq!(
            request,
            Request { frames: ["/tmp/a.png", "/tmp/b.png", "/tmp/c.png"].map(PathBuf::from).into(), purpose: Purpose::Scroll, windows: Some("/tmp/w.txt".into()), magnifier: true }
        );
        let given: Vec<String> = request.arguments().iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(Request::parse(&given), Some(request), "as it's given");
        let request = Request::parse(&args("/tmp/a.png --windows /tmp/w.txt")).unwrap();
        assert_eq!((request.purpose, request.windows.is_some(), request.magnifier), (Purpose::Record, true, false));
        for malformed in ["/tmp/a.png capture --frame", "/tmp/a.png --windows", "/tmp/a.png --frame --magnifier", "/tmp/a.png --windows --frame /tmp/b.png"] {
            assert_eq!(Request::parse(&args(malformed)), None, "{malformed}");
        }
    }

    /// What a picker answered once it's done: what was picked, or `None` inside if it was cancelled.
    type Answer = Arc<Mutex<Option<Option<Picked>>>>;

    /// A 1920 × 1080 frame and the windows on it, in a window half its size: a point is two pixels.
    fn overlay(windows: Vec<picking::Area>, magnifier: bool) -> (Harness<'static, Picker>, Answer) {
        let picked = Arc::new(Mutex::new(None));
        let result = picked.clone();
        let image = image::RgbaImage::from_fn(1920, 1080, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 160, 255]));
        let h = Harness::builder().with_size(Vec2::new(960.0, 540.0)).build_eframe(move |cc| {
            let report = Box::new(move |answer: Option<Picked>| *result.lock().unwrap() = Some(answer));
            Picker::with(&cc.egui_ctx, vec![image], Purpose::Capture, Some(vec![windows]), magnifier, Vec::new(), report)
        });
        (h, picked)
    }

    fn area(x: u32, y: u32, width: u32, height: u32) -> picking::Area {
        picking::Area { x, y, width, height }
    }

    /// The editor at the back, a dialog in front of it.
    fn two_windows() -> Vec<picking::Area> {
        vec![area(600, 300, 400, 200), area(200, 100, 1200, 800)]
    }

    /// What the frame of a harness's last pass drew: the rectangles outlined in the accent colour
    /// (the selection, or what a click takes), and every text.
    fn drawn<S>(h: &Harness<'_, S>) -> (Vec<Rect>, Vec<String>) {
        let (mut outlined, mut texts) = (Vec::new(), Vec::new());
        for clipped in &h.output().shapes {
            match &clipped.shape {
                egui::Shape::Rect(r) if r.stroke.color == ACCENT && r.stroke.width == 2.0 => outlined.push(r.rect),
                egui::Shape::Text(t) => texts.push(t.galley.text().to_string()),
                _ => {}
            }
        }
        (outlined, texts)
    }

    /// Where the magnifier's marked pixel is drawn, if it's showing.
    fn marked<S>(h: &Harness<'_, S>) -> Option<Rect> {
        h.output().shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Rect(r) if r.stroke.color == Color32::WHITE && r.stroke.width == 1.0 && r.rect.width() == picking::MAGNIFIER_ZOOM => Some(r.rect),
            _ => None,
        })
    }

    #[test]
    fn hovering_outlines_the_window_under_the_pointer() {
        let (mut h, _) = overlay(two_windows(), false);
        h.step();
        h.hover_at(Pos2::new(400.0, 200.0));
        h.step();
        let (outlined, texts) = drawn(&h);
        assert_eq!(outlined, [Rect::from_min_max(Pos2::new(300.0, 150.0), Pos2::new(500.0, 250.0))], "the dialog in front");
        assert!(texts.contains(&"400 × 200".to_string()), "its size in pixels: {texts:?}");
        h.hover_at(Pos2::new(150.0, 100.0));
        h.step();
        assert_eq!(drawn(&h).0, [Rect::from_min_max(Pos2::new(100.0, 50.0), Pos2::new(700.0, 450.0))], "the editor behind it");
        h.hover_at(Pos2::new(900.0, 500.0));
        h.step();
        assert_eq!(drawn(&h).0, [Rect::from_min_max(Pos2::ZERO, Pos2::new(960.0, 540.0))], "bare desktop: the whole screen");
    }

    #[test]
    fn a_click_takes_the_window_under_it() {
        let (mut h, picked) = overlay(two_windows(), false);
        h.step();
        h.hover_at(Pos2::new(400.0, 200.0));
        h.step();
        h.drag_at(Pos2::new(400.0, 200.0));
        h.step();
        // A wobble of under 3 points is still a click.
        h.hover_at(Pos2::new(402.5, 197.5));
        h.step();
        h.drop_at(Pos2::new(402.5, 197.5));
        h.step();
        assert_eq!(*picked.lock().unwrap(), Some(Some(Picked { frame: 0, area: area(600, 300, 400, 200) })));
    }

    #[test]
    fn a_click_on_bare_desktop_takes_the_whole_screen() {
        let (mut h, picked) = overlay(two_windows(), false);
        h.step();
        h.hover_at(Pos2::new(900.0, 20.0));
        h.drag_at(Pos2::new(900.0, 20.0));
        h.step();
        h.drop_at(Pos2::new(900.0, 20.0));
        h.step();
        assert_eq!(*picked.lock().unwrap(), Some(Some(Picked { frame: 0, area: area(0, 0, 1920, 1080) })));
    }

    #[test]
    fn a_drag_takes_the_dragged_area_however_small() {
        let (mut h, picked) = overlay(two_windows(), false);
        h.step();
        h.hover_at(Pos2::new(400.25, 200.25));
        h.drag_at(Pos2::new(400.25, 200.25));
        h.step();
        h.hover_at(Pos2::new(403.25, 201.25));
        h.step();
        let (outlined, texts) = drawn(&h);
        assert_eq!(outlined, [Rect::from_min_max(Pos2::new(400.0, 200.0), Pos2::new(403.5, 201.5))], "not the window: pixels 800 to 806");
        assert!(texts.contains(&"7 × 3".to_string()), "{texts:?}");
        h.drop_at(Pos2::new(403.25, 201.25));
        h.step();
        assert_eq!(*picked.lock().unwrap(), Some(Some(Picked { frame: 0, area: area(800, 400, 7, 3) })), "both end pixels in it");

        let (mut h, picked) = overlay(two_windows(), false);
        h.step();
        h.hover_at(Pos2::new(100.0, 50.0));
        h.drag_at(Pos2::new(100.0, 50.0));
        h.step();
        for x in [200.0, 300.0, 400.0] {
            h.hover_at(Pos2::new(x, 250.0));
            h.step();
        }
        h.drop_at(Pos2::new(400.0, 250.0));
        h.step();
        assert_eq!(*picked.lock().unwrap(), Some(Some(Picked { frame: 0, area: area(200, 100, 601, 401) })), "across both windows");
    }

    #[test]
    fn enter_takes_the_whole_screen_and_esc_nothing() {
        let (mut h, picked) = overlay(two_windows(), true);
        h.step();
        h.key_press(Key::Enter);
        h.step();
        assert_eq!(*picked.lock().unwrap(), Some(Some(Picked { frame: 0, area: area(0, 0, 1920, 1080) })));
        let (mut h, picked) = overlay(two_windows(), true);
        h.step();
        h.hover_at(Pos2::new(400.0, 200.0));
        h.step();
        h.key_press(Key::Escape);
        h.step();
        assert_eq!(*picked.lock().unwrap(), Some(None));
    }

    #[test]
    fn says_what_can_be_done_in_mac_terms() {
        let (mut h, _) = overlay(Vec::new(), false);
        h.step();
        let hint = "Drag over the area to capture   ·   Click a window   ·   Return: this whole screen   ·   M: magnifier   ·   Esc: cancel";
        assert!(drawn(&h).1.contains(&hint.to_string()), "{:?}", drawn(&h).1);
        let (mut h, _) = picker();
        h.step();
        assert!(drawn(&h).1.contains(&"Drag over the area to record   ·   Enter: the whole screen   ·   Esc: cancel".to_string()), "Linux's, as before");
    }

    #[test]
    fn m_shows_and_hides_the_magnifier() {
        let (mut h, _) = overlay(two_windows(), true);
        h.step();
        h.hover_at(Pos2::new(300.25, 150.25));
        h.step();
        // The pointer is on pixel 600, 300; the magnifier is 20 points below and right of it.
        let magnifier = Rect::from_min_size(Pos2::new(320.25, 170.25), Vec2::splat(120.0));
        assert_eq!(marked(&h), Some(picking::marked_cell(magnifier)), "showing from the start");
        assert!(drawn(&h).1.contains(&"600, 300".to_string()), "the pointer's pixel: {:?}", drawn(&h).1);
        h.key_press(Key::M);
        h.step();
        h.step();
        assert_eq!(marked(&h), None, "hidden");
        h.key_press(Key::M);
        h.step();
        h.step();
        assert!(marked(&h).is_some(), "shown again");
        // By the bottom right corner it goes above left of the pointer.
        h.hover_at(Pos2::new(950.0, 530.0));
        h.step();
        let cell = marked(&h).unwrap();
        assert!(cell.max.x < 950.0 && cell.max.y < 530.0, "{cell:?}");
        // It enlarges the frame's pixels without smoothing them.
        let texture = h.state().panes[0].texture.as_ref().unwrap().id();
        let options = h.ctx.tex_manager().read().meta(texture).unwrap().options;
        assert_eq!(options.magnification, TextureFilter::Nearest);

        let (mut h, _) = overlay(two_windows(), false);
        h.step();
        h.hover_at(Pos2::new(300.0, 150.0));
        h.step();
        assert_eq!(marked(&h), None, "hidden from the start, as Settings can have it");
        h.key_press(Key::M);
        h.step();
        h.step();
        assert!(marked(&h).is_some());
    }

    #[test]
    fn linux_has_no_magnifier_or_windows_to_click() {
        let (mut h, picked) = picker();
        h.step();
        h.hover_at(Pos2::new(300.0, 150.0));
        h.key_press(Key::M);
        h.step();
        h.step();
        assert_eq!(marked(&h), None);
        assert_eq!(drawn(&h).0, Vec::<Rect>::new(), "nothing outlined until it's dragged");
        h.drag_at(Pos2::new(300.0, 150.0));
        h.step();
        h.drop_at(Pos2::new(300.0, 150.0));
        h.step();
        assert_eq!(*picked.lock().unwrap(), None, "a click picks nothing");
    }

    /// Two displays as macOS's picker shows them: a window over each (here a harness each), sharing
    /// what's picked. The second is a 1080p display at 1×, shown in a window its own size.
    fn two_displays() -> (Harness<'static, Pane>, Harness<'static, Pane>, Rc<RefCell<Shared>>) {
        let shared = Rc::new(RefCell::new(Shared { purpose: Purpose::Record, overlay: true, magnifier: false, sizes: vec![(1920, 1080), (1280, 720)], pointer_on: None, answer: None }));
        let laptop = Pane::new(0, image::RgbaImage::new(1920, 1080), two_windows());
        let second = Pane::new(1, image::RgbaImage::new(1280, 720), vec![area(100, 100, 300, 200)]);
        let harness = |pane: Pane, size: Vec2| {
            let shared = shared.clone();
            // Over the whole window, as eframe's own `ui` is (a harness's has a panel's margin).
            let show = move |ui: &mut egui::Ui, pane: &mut Pane| {
                let whole = ui.ctx().content_rect();
                ui.scope_builder(egui::UiBuilder::new().max_rect(whole), |ui| pane.show(ui, &mut shared.borrow_mut(), 0.0));
            };
            Harness::builder().with_size(size).build_ui_state(show, pane)
        };
        (harness(laptop, Vec2::new(960.0, 540.0)), harness(second, Vec2::new(1280.0, 720.0)), shared)
    }

    #[test]
    fn picks_on_whichever_display_and_says_which() {
        let (mut first, mut second, shared) = two_displays();
        first.step();
        second.step();
        second.hover_at(Pos2::new(200.0, 150.0));
        second.step();
        assert_eq!(drawn(&second).0, [Rect::from_min_max(Pos2::new(100.0, 100.0), Pos2::new(400.0, 300.0))], "its own window");
        second.drag_at(Pos2::new(200.0, 150.0));
        second.step();
        second.drop_at(Pos2::new(200.0, 150.0));
        second.step();
        assert_eq!(shared.borrow().answer, Some(Some(Picked { frame: 1, area: area(100, 100, 300, 200) })));

        let (mut first, mut second, shared) = two_displays();
        first.step();
        second.step();
        second.hover_at(Pos2::new(1000.0, 600.0));
        second.drag_at(Pos2::new(1000.0, 600.0));
        second.step();
        // Dragged on past its edge, towards the other display: it stops at the edge.
        second.hover_at(Pos2::new(1279.9, 719.9));
        second.step();
        second.drop_at(Pos2::new(1279.9, 719.9));
        second.step();
        assert_eq!(shared.borrow().answer, Some(Some(Picked { frame: 1, area: area(1000, 600, 280, 120) })));
    }

    #[test]
    fn return_takes_the_display_the_pointer_is_on_and_esc_on_any_cancels() {
        let (mut first, mut second, shared) = two_displays();
        first.step();
        second.hover_at(Pos2::new(10.0, 10.0));
        second.step();
        // The first still has the keyboard.
        first.key_press(Key::Enter);
        first.step();
        assert_eq!(shared.borrow().answer, Some(Some(Picked { frame: 1, area: area(0, 0, 1280, 720) })), "the second, all of it");

        let (mut first, mut second, shared) = two_displays();
        first.step();
        second.step();
        second.key_press(Key::Escape);
        second.step();
        assert_eq!(shared.borrow().answer, Some(None));
        first.step();
        assert_eq!(shared.borrow().answer, Some(None), "the first doesn't pick after");
    }
}
