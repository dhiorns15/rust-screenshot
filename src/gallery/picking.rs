//! The plain reckoning behind the area picker (see `pick_area`), apart from any window, so every
//! system builds and tests it: which window is under the pointer, when a press is a click rather
//! than a drag, where the magnifier goes and what it shows, and how the picker's answer names the
//! display it was picked on. The picker does these things on macOS, given the windows that were on
//! the screen when it was frozen; Windows' own overlay (`overlay.rs`) is the model they follow.

// The picker (Linux and macOS) reads the windows and gives the answer; only macOS's captures,
// which freeze every display, hand it windows and read a numbered answer. Windows builds it all
// for the tests.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use eframe::egui::{Pos2, Rect, Vec2};

/// A rectangle of a frame of the screen, in its pixels.
pub type Area = image::math::Rect;

/// How far the pointer goes with the button down before it's a drag rather than a click, in points
/// either way: Windows' overlay's 3 pixels at 100 % (`overlay::State::on_mouse_move`).
pub const DRAG_AFTER: f32 = 3.0;

/// Whether the pointer pressed at `from` and now at `to` (in points) is dragging.
pub fn is_drag(from: Pos2, to: Pos2) -> bool {
    (to.x - from.x).abs() >= DRAG_AFTER || (to.y - from.y).abs() >= DRAG_AFTER
}

/// The pixel at `p` (in a frame's pixels, which can be fractional: a point on a Retina display is
/// half of one) of a frame `size` pixels, kept inside it.
pub fn pixel_at(p: Pos2, size: (u32, u32)) -> (u32, u32) {
    let inside = |v: f32, side: u32| (v.max(0.0).floor() as u32).min(side.saturating_sub(1));
    (inside(p.x, size.0), inside(p.y, size.1))
}

/// The pixels a drag from pixel `a` to pixel `b` covers, both of them included, as on Windows: the
/// pixel the pointer is on (which the magnifier marks) is the selection's edge.
pub fn dragged(a: (u32, u32), b: (u32, u32)) -> Area {
    let (x, y) = (a.0.min(b.0), a.1.min(b.1));
    Area { x, y, width: a.0.max(b.0) - x + 1, height: a.1.max(b.1) - y + 1 }
}

/// Whether `pixel` is in `area`.
fn contains(area: &Area, (x, y): (u32, u32)) -> bool {
    x >= area.x && y >= area.y && x - area.x < area.width && y - area.y < area.height
}

/// The frontmost of `windows` (front to back) that `pixel` is on.
pub fn window_under(windows: &[Area], pixel: (u32, u32)) -> Option<Area> {
    windows.iter().find(|w| contains(w, pixel)).copied()
}

/// A window as the window server listed it when the screen was frozen (on macOS,
/// `CGWindowListCopyWindowInfo`): where it was, in points from the top left of the main display,
/// its layer, how opaque, and whether it's one of RSnip's.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Seen {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub layer: i64,
    pub alpha: f64,
    pub ours: bool,
}

/// The first layer not clicked in the picker: macOS's Dock (20), then the menu bar (24), its status
/// items (25), pop-up menus, the screen saver and the pointer. Below it are apps' ordinary windows
/// (0), floating ones (3), modal panels (8) and utility windows (19); the Desktop is below 0.
const DOCK_LAYER: i64 = 20;

/// Windows narrower or shorter than this, in points, aren't clicked: the one-point and hidden
/// helper windows apps keep on screen.
const SMALLEST: f64 = 4.0;

impl Seen {
    /// Whether it can be clicked in the picker: an app's window, not the Desktop or the menu bar
    /// and Dock, visible and not tiny. RSnip's own windows above the ordinary ones (the capture panel,
    /// the camera's bubble) would be in the way, so they're left out too, as Windows' overlay
    /// leaves out its own; the library and the editor are windows like any other.
    pub fn clickable(&self) -> bool {
        (0..DOCK_LAYER).contains(&self.layer) && self.alpha > 0.0 && self.width >= SMALLEST && self.height >= SMALLEST && !(self.ours && self.layer > 0)
    }
}

/// A display, as the picker's windows are placed on it: its frame in points from the top left of
/// the main display (as `Seen` has them), pixels to a point, and its size in pixels (its frame's).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub scale: f64,
    pub pixels: (u32, u32),
}

/// The parts of the clickable `windows` (front to back) on the display at `place`, in its frame's
/// pixels and in the same order: a window partly off it is cut to it, and one across two displays
/// gives each its part.
pub fn on_display(windows: &[Seen], place: &Place) -> Vec<Area> {
    let pixel = |points: f64, from: f64, side: u32| ((points - from) * place.scale).round().clamp(0.0, f64::from(side)) as u32;
    windows
        .iter()
        .filter(|w| w.clickable())
        .filter_map(|w| {
            let (left, right) = (pixel(w.x, place.x, place.pixels.0), pixel(w.x + w.width, place.x, place.pixels.0));
            let (top, bottom) = (pixel(w.y, place.y, place.pixels.1), pixel(w.y + w.height, place.y, place.pixels.1));
            (right > left && bottom > top).then_some(Area { x: left, y: top, width: right - left, height: bottom - top })
        })
        .collect()
}

/// The windows file handed to the picker (`rsnip --pick-area … --windows <file>`): a line for each
/// window, front to back, "frame x y width height", the frame counted from 0 in the order the
/// frames are given, and the rest in its pixels.
pub fn write_windows(per_frame: &[Vec<Area>]) -> String {
    let mut text = String::new();
    for (frame, windows) in per_frame.iter().enumerate() {
        for w in windows {
            text.push_str(&format!("{frame} {} {} {} {}\n", w.x, w.y, w.width, w.height));
        }
    }
    text
}

/// The windows on each of `frames` frames, front to back, from a file `write_windows` wrote; why
/// not if it isn't one.
pub fn read_windows(text: &str, frames: usize) -> Result<Vec<Vec<Area>>, String> {
    let mut per_frame = vec![Vec::new(); frames];
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let numbers: Option<Vec<u32>> = line.split_whitespace().map(|n| n.parse().ok()).collect();
        let Some([frame, x, y, width, height]) = numbers.as_deref().and_then(|n| <[u32; 5]>::try_from(n).ok()) else {
            return Err(format!("not a window: {line:?}"));
        };
        let windows = per_frame.get_mut(frame as usize).ok_or_else(|| format!("no frame {frame} for {line:?}"))?;
        windows.push(Area { x, y, width, height });
    }
    Ok(per_frame)
}

/// What was picked: on which frame (counted from 0, in the order they were given), and the area of
/// it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Picked {
    pub frame: usize,
    pub area: Area,
}

impl Picked {
    /// How `rsnip --pick-area` prints it, picked among `frames` frames: "x y width height" in the
    /// frame's pixels, as it always has, and then the frame's number if there was more than one.
    pub fn answer(&self, frames: usize) -> String {
        let a = self.area;
        match frames {
            0 | 1 => format!("{} {} {} {}", a.x, a.y, a.width, a.height),
            _ => format!("{} {} {} {} {}", a.x, a.y, a.width, a.height, self.frame),
        }
    }

    /// The answer `answer` printed for `frames` frames; `None` for nothing (it was cancelled) or
    /// anything else.
    pub fn parse(text: &str, frames: usize) -> Option<Picked> {
        let numbers: Vec<u32> = text.split_whitespace().map(|n| n.parse().ok()).collect::<Option<_>>()?;
        let (frame, [x, y, width, height]) = match numbers[..] {
            [x, y, width, height] if frames == 1 => (0, [x, y, width, height]),
            [x, y, width, height, frame] if frames > 1 && (frame as usize) < frames => (frame as usize, [x, y, width, height]),
            _ => return None,
        };
        (width > 0 && height > 0).then_some(Picked { frame, area: Area { x, y, width, height } })
    }
}

/// How many of the frame's pixels the magnifier shows across and down: odd, so the one under the
/// pointer is in the middle (Windows' `MAG_SPAN`).
pub const MAGNIFIER_SPAN: u32 = 15;

/// Points across each magnified pixel (Windows' 8 pixels at 100 %), so the magnifier is 120 points
/// square.
pub const MAGNIFIER_ZOOM: f32 = 8.0;

/// How far the magnifier is from the pointer, in points.
pub const MAGNIFIER_GAP: f32 = 20.0;

/// The frame's pixels the magnifier shows around `pixel`, of a frame `size` pixels: `MAGNIFIER_SPAN`
/// across with `pixel` in the middle, cut to the frame, and which of the magnifier's cells (across,
/// down) the first of them goes in. Near an edge the cells past it are left empty, so the pixel
/// under the pointer stays in the middle.
pub fn magnifier_source(pixel: (u32, u32), size: (u32, u32)) -> (Area, (u32, u32)) {
    let half = MAGNIFIER_SPAN / 2;
    let span = |at: u32, side: u32| {
        let start = at.saturating_sub(half);
        let end = (at + half + 1).min(side);
        (start, end - start, half - (at - start))
    };
    let (x, width, cell_x) = span(pixel.0, size.0);
    let (y, height, cell_y) = span(pixel.1, size.1);
    (Area { x, y, width, height }, (cell_x, cell_y))
}

/// The magnifier's cell for the pixel under the pointer, in a magnifier at `magnifier`.
pub fn marked_cell(magnifier: Rect) -> Rect {
    let half = (MAGNIFIER_SPAN / 2) as f32 * MAGNIFIER_ZOOM;
    Rect::from_min_size(magnifier.min + Vec2::splat(half), Vec2::splat(MAGNIFIER_ZOOM))
}

/// Where a magnifier `size` points square goes, with its `label` under it, for the pointer at `p`
/// on `screen` (all in points): `gap` below and right of the pointer, flipping to its other side
/// where it would leave the screen, and kept on it. The label is at least as wide as the magnifier;
/// left of the pointer their right edges line up, so the magnifier stays next to it. As Windows'
/// `overlay::magnifier_layout`, which works in pixels.
pub fn magnifier_layout(p: Pos2, size: f32, label: Vec2, gap: f32, screen: Rect) -> (Rect, Rect) {
    let label_width = label.x.max(size);
    let block = Vec2::new(label_width, size + gap / 4.0 + label.y);
    let right_side = p.x + gap + block.x <= screen.max.x;
    let x = if right_side { p.x + gap } else { p.x - gap - block.x };
    let y = if p.y + gap + block.y <= screen.max.y { p.y + gap } else { p.y - gap - block.y };
    let x = x.clamp(screen.min.x, (screen.max.x - block.x).max(screen.min.x));
    let y = y.clamp(screen.min.y, (screen.max.y - block.y).max(screen.min.y));
    let box_x = if right_side { x } else { x + label_width - size };
    let label_top = y + size + gap / 4.0;
    (Rect::from_min_size(Pos2::new(box_x, y), Vec2::splat(size)), Rect::from_min_size(Pos2::new(x, label_top), Vec2::new(label_width, label.y)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: u32, y: u32, width: u32, height: u32) -> Area {
        Area { x, y, width, height }
    }

    fn window(x: f64, y: f64, width: f64, height: f64) -> Seen {
        Seen { x, y, width, height, layer: 0, alpha: 1.0, ours: false }
    }

    /// The main display: a Retina laptop.
    fn laptop() -> Place {
        Place { x: 0.0, y: 0.0, width: 1512.0, height: 982.0, scale: 2.0, pixels: (3024, 1964) }
    }

    /// A 1080p display to the left of the laptop and 200 points higher.
    fn left() -> Place {
        Place { x: -1920.0, y: -200.0, width: 1920.0, height: 1080.0, scale: 1.0, pixels: (1920, 1080) }
    }

    #[test]
    fn a_press_is_a_click_until_it_moves_three_points() {
        let at = Pos2::new(100.0, 100.0);
        assert!(!is_drag(at, at));
        assert!(!is_drag(at, Pos2::new(102.9, 97.1)), "under 3 points either way");
        assert!(is_drag(at, Pos2::new(103.0, 100.0)));
        assert!(is_drag(at, Pos2::new(100.0, 97.0)), "upwards too");
    }

    #[test]
    fn a_drag_takes_the_pixels_at_both_ends() {
        assert_eq!(dragged((10, 20), (13, 20)), area(10, 20, 4, 1), "a line is a pixel high");
        assert_eq!(dragged((300, 200), (100, 50)), area(100, 50, 201, 151), "either way round");
        assert_eq!(pixel_at(Pos2::new(10.5, 3.99), (100, 100)), (10, 3));
        assert_eq!(pixel_at(Pos2::new(-4.0, 100.0), (100, 100)), (0, 99), "kept inside");
    }

    #[test]
    fn the_frontmost_window_under_a_pixel_wins() {
        let front = area(100, 100, 200, 100);
        let back = area(0, 0, 1000, 800);
        let windows = [front, back];
        assert_eq!(window_under(&windows, (150, 150)), Some(front));
        assert_eq!(window_under(&windows, (50, 50)), Some(back), "where the front one isn't");
        assert_eq!(window_under(&windows, (299, 199)), Some(front), "its last pixel");
        assert_eq!(window_under(&windows, (300, 150)), Some(back), "past its right edge");
        assert_eq!(window_under(&windows, (1000, 10)), None, "bare desktop");
        assert_eq!(window_under(&[], (0, 0)), None);
    }

    #[test]
    fn windows_are_in_the_displays_pixels() {
        let windows = [window(100.0, 50.0, 400.0, 300.0)];
        assert_eq!(on_display(&windows, &laptop()), vec![area(200, 100, 800, 600)], "twice the points on a Retina display");
        let plain = Place { scale: 1.0, pixels: (1512, 982), ..laptop() };
        assert_eq!(on_display(&windows, &plain), vec![area(100, 50, 400, 300)], "the points at 1×");
        // On the display to the left: from its own top left corner, which is at -1920, -200.
        let there = [window(-1800.0, -150.0, 600.0, 400.0)];
        assert_eq!(on_display(&there, &left()), vec![area(120, 50, 600, 400)]);
        assert_eq!(on_display(&there, &laptop()), vec![], "not on the laptop");
        // A display above the main one.
        let above = Place { x: 200.0, y: -1440.0, width: 2560.0, height: 1440.0, scale: 2.0, pixels: (5120, 2880) };
        assert_eq!(on_display(&[window(300.0, -1400.0, 100.0, 100.0)], &above), vec![area(200, 80, 200, 200)]);
    }

    #[test]
    fn a_window_off_the_edge_or_across_two_displays_gives_each_its_part() {
        // Across the laptop's left edge into the display beside it.
        let across = [window(-200.0, 100.0, 1800.0, 400.0)];
        assert_eq!(on_display(&across, &laptop()), vec![area(0, 200, 3024, 800)], "cut at both sides of the laptop");
        assert_eq!(on_display(&across, &left()), vec![area(1720, 300, 200, 400)], "and its part on the left");
        // Hanging off the bottom of the laptop, where there's no display.
        assert_eq!(on_display(&[window(10.0, 900.0, 100.0, 200.0)], &laptop()), vec![area(20, 1800, 200, 164)]);
    }

    #[test]
    fn leaves_out_what_cannot_be_clicked() {
        let ordinary = window(10.0, 10.0, 300.0, 200.0);
        assert!(ordinary.clickable());
        assert!(Seen { layer: 3, ..ordinary }.clickable(), "another app's floating window");
        assert!(Seen { layer: 8, ..ordinary }.clickable(), "a modal panel");
        assert!(Seen { ours: true, ..ordinary }.clickable(), "RSnip's library is a window like any other");
        assert!(!Seen { ours: true, layer: 3, ..ordinary }.clickable(), "the capture panel");
        assert!(!Seen { layer: 20, ..ordinary }.clickable(), "the Dock");
        assert!(!Seen { layer: 24, ..ordinary }.clickable(), "the menu bar");
        assert!(!Seen { layer: 25, ..ordinary }.clickable(), "its status items");
        assert!(!Seen { layer: -2147483601, ..ordinary }.clickable(), "the Desktop's widgets");
        assert!(!Seen { alpha: 0.0, ..ordinary }.clickable(), "invisible");
        assert!(!Seen { width: 1.0, ..ordinary }.clickable() && !Seen { height: 3.0, ..ordinary }.clickable(), "tiny");
        let windows = [Seen { ours: true, layer: 3, ..ordinary }, ordinary];
        assert_eq!(on_display(&windows, &laptop()), vec![area(20, 20, 600, 400)], "only the app's window behind the panel");
    }

    #[test]
    fn hands_the_windows_over_in_a_file() {
        let per_frame = vec![vec![area(1, 2, 3, 4), area(0, 0, 3024, 1964)], vec![], vec![area(5, 6, 7, 8)]];
        let text = write_windows(&per_frame);
        assert_eq!(text, "0 1 2 3 4\n0 0 0 3024 1964\n2 5 6 7 8\n");
        assert_eq!(read_windows(&text, 3), Ok(per_frame));
        assert_eq!(read_windows("", 1), Ok(vec![vec![]]), "no windows");
        assert!(read_windows("0 1 2 3\n", 1).is_err(), "a number short");
        assert!(read_windows("0 1 2 3 4 5\n", 1).is_err(), "one too many");
        assert!(read_windows("0 1 -2 3 4\n", 1).is_err(), "negative");
        assert!(read_windows("1 1 2 3 4\n", 1).is_err(), "no such frame");
    }

    #[test]
    fn answers_as_before_with_one_frame_and_names_the_frame_with_more() {
        let picked = Picked { frame: 0, area: area(100, 50, 600, 400) };
        assert_eq!(picked.answer(1), "100 50 600 400", "as it always has");
        assert_eq!(Picked::parse("100 50 600 400\n", 1), Some(picked));
        let second = Picked { frame: 1, area: area(10, 20, 30, 40) };
        assert_eq!(second.answer(2), "10 20 30 40 1");
        assert_eq!(Picked::parse("10 20 30 40 1\n", 2), Some(second));
        assert_eq!(Picked::parse(&picked.answer(3), 3), Some(picked), "the first of three");
        assert_eq!(Picked::parse("", 1), None, "cancelled");
        assert_eq!(Picked::parse("", 2), None, "cancelled");
        assert_eq!(Picked::parse("10 20 30 40", 2), None, "which frame?");
        assert_eq!(Picked::parse("10 20 30 40 2", 2), None, "no such frame");
        assert_eq!(Picked::parse("10 20 30 40 0", 1), None, "one frame isn't named");
        assert_eq!(Picked::parse("10 20 0 40", 1), None, "no size");
        assert_eq!(Picked::parse("10 20 thirty 40", 1), None);
    }

    #[test]
    fn the_magnifier_shows_fifteen_pixels_round_the_one_under_the_pointer() {
        let size = (1920, 1080);
        assert_eq!(magnifier_source((500, 300), size), (area(493, 293, 15, 15), (0, 0)), "seven each side");
        assert_eq!(magnifier_source((0, 0), size), (area(0, 0, 8, 8), (7, 7)), "the top left corner, in the middle cell");
        assert_eq!(magnifier_source((3, 1079), size), (area(0, 1072, 11, 8), (4, 0)), "near the left, on the bottom row");
        assert_eq!(magnifier_source((1919, 5), size), (area(1912, 0, 8, 13), (0, 2)), "the right edge");
        assert_eq!(magnifier_source((1919, 1079), size), (area(1912, 1072, 8, 8), (0, 0)), "the bottom right corner");
        assert_eq!(magnifier_source((2, 2), (5, 5)), (area(0, 0, 5, 5), (5, 5)), "a frame smaller than the magnifier");
        let magnifier = Rect::from_min_size(Pos2::new(100.0, 40.0), Vec2::splat(120.0));
        assert_eq!(marked_cell(magnifier), Rect::from_min_size(Pos2::new(156.0, 96.0), Vec2::splat(8.0)), "the middle cell");
    }

    #[test]
    fn the_magnifier_keeps_away_from_the_screens_edges() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1512.0, 982.0));
        let label = Vec2::new(100.0, 24.0);
        let (magnifier, under) = magnifier_layout(Pos2::new(100.0, 100.0), 120.0, label, 20.0, screen);
        assert_eq!(magnifier.min, Pos2::new(120.0, 120.0), "below right of the pointer");
        assert_eq!((under.top(), under.width()), (245.0, 120.0), "the label under it, never narrower");
        let (magnifier, under) = magnifier_layout(Pos2::new(1500.0, 100.0), 120.0, label, 20.0, screen);
        assert_eq!((magnifier.right(), magnifier.top()), (1480.0, 120.0), "left of the pointer by the right edge");
        assert_eq!(under.right(), 1480.0);
        let (magnifier, under) = magnifier_layout(Pos2::new(100.0, 970.0), 120.0, label, 20.0, screen);
        assert_eq!((magnifier.left(), under.bottom()), (120.0, 950.0), "above the pointer by the bottom");
        let (magnifier, _) = magnifier_layout(Pos2::new(1505.0, 975.0), 120.0, label, 20.0, screen);
        assert_eq!(magnifier.max, Pos2::new(1485.0, 926.0), "above left in the bottom right corner");
        // Wherever the pointer is, on a screen that doesn't start at 0 too.
        let wide = Vec2::new(260.0, 30.0);
        let offset = screen.translate(Vec2::new(-1920.0, 40.0));
        for x in [0.0, 5.0, 756.0, 1300.0, 1511.0] {
            for y in [0.0, 5.0, 491.0, 850.0, 981.0] {
                let p = offset.min + Vec2::new(x, y);
                let (magnifier, under) = magnifier_layout(p, 120.0, wide, 20.0, offset);
                assert!(offset.contains_rect(magnifier) && offset.contains_rect(under), "{p:?}: {magnifier:?} {under:?}");
                assert_eq!(under.width(), 260.0, "the whole label fits");
                assert!(magnifier.left() >= under.left() && magnifier.right() <= under.right(), "over its label");
                assert!(!magnifier.contains(p), "{p:?}: never under the pointer");
            }
        }
    }
}
