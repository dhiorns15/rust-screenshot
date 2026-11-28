//! The app icon drawn in code (blue tile with white selection brackets). Pure Rust, so the build
//! script can also use it to embed the exe icon.

const BLUE: [f32; 3] = [37.0, 99.0, 235.0];
const WHITE: [f32; 3] = [255.0; 3];

fn inside_rounded_square(u: f32, v: f32, inset: f32, radius: f32) -> bool {
    let half = 0.5 - inset - radius;
    let (qx, qy) = ((u - 0.5).abs() - half, (v - 0.5).abs() - half);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) <= radius
}

fn sample(u: f32, v: f32) -> Option<[f32; 3]> {
    if !inside_rounded_square(u, v, 0.03, 0.2) {
        return None;
    }
    let (a, b, t, len) = (0.22, 0.78, 0.09, 0.2);
    let within = |p: f32, lo: f32, hi: f32| p >= lo && p <= hi;
    let on_side = |p: f32| within(p, a, a + t) || within(p, b - t, b);
    let near_corner = |p: f32| within(p, a, a + len) || within(p, b - len, b);
    let bracket = (on_side(u) && near_corner(v)) || (on_side(v) && near_corner(u));
    let dot = (u - 0.5).powi(2) + (v - 0.5).powi(2) <= 0.08f32.powi(2);
    Some(if bracket || dot { WHITE } else { BLUE })
}

/// The icon as BGRA pixels with straight alpha.
pub fn render(size: i32) -> Vec<u8> {
    const SS: usize = 4; // supersampling per axis
    let n = size as usize;
    let mut data = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let mut sum = [0f32; 3];
            let mut hits = 0f32;
            for sy in 0..SS {
                for sx in 0..SS {
                    let u = (x as f32 + (sx as f32 + 0.5) / SS as f32) / n as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / SS as f32) / n as f32;
                    if let Some(c) = sample(u, v) {
                        sum.iter_mut().zip(c).for_each(|(s, c)| *s += c);
                        hits += 1.0;
                    }
                }
            }
            if hits > 0.0 {
                let i = (y * n + x) * 4;
                data[i] = (sum[2] / hits) as u8;
                data[i + 1] = (sum[1] / hits) as u8;
                data[i + 2] = (sum[0] / hits) as u8;
                data[i + 3] = (hits / (SS * SS) as f32 * 255.0).round() as u8;
            }
        }
    }
    data
}

/// How far a point is outside the rounded square of `inside_rounded_square` (negative inside).
#[cfg(target_os = "macos")]
fn rounded_square_distance(u: f32, v: f32, inset: f32, radius: f32) -> f32 {
    let half = 0.5 - inset - radius;
    let (qx, qy) = ((u - 0.5).abs() - half, (v - 0.5).abs() - half);
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - radius
}

/// The icon as macOS app icons are drawn, for RSnip.app (see installer/macos/build.sh): the same
/// tile inside Apple's icon grid, 824 of 1024 pixels across with a soft shadow below, so it's the
/// size of the other apps' icons in the Dock and Finder (full-bleed, as `render` draws it, it looks
/// a size too big beside them). BGRA with straight alpha, as `render`.
#[cfg(target_os = "macos")]
#[allow(dead_code, reason = "build.rs includes this file too, and draws only the Windows icon")]
pub fn render_mac(size: i32) -> Vec<u8> {
    const SS: usize = 4;
    // The tile spans 0.03..0.97 in `sample`; this shrinks it to 824/1024 of the icon, centred.
    let scale = 0.94 / (824.0 / 1024.0);
    // The shadow: 12/1024 lower than the tile, fading over 20/1024 either side of its edge, at most 30%.
    let (drop, blur, darkest) = (12.0 / 1024.0, 20.0 / 1024.0, 0.3);
    let n = size as usize;
    let mut data = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let (mut sum, mut alpha) = ([0f32; 3], 0f32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let u = (x as f32 + (sx as f32 + 0.5) / SS as f32) / n as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / SS as f32) / n as f32;
                    let (tu, tv) = ((u - 0.5) * scale + 0.5, (v - 0.5) * scale + 0.5);
                    if let Some(c) = sample(tu, tv) {
                        sum.iter_mut().zip(c).for_each(|(s, c)| *s += c);
                        alpha += 1.0;
                    } else {
                        let d = rounded_square_distance(tu, tv - drop * scale, 0.03, 0.2) / scale;
                        let t = ((d + blur) / (2.0 * blur)).clamp(0.0, 1.0);
                        alpha += darkest * (1.0 - t * t * (3.0 - 2.0 * t));
                    }
                }
            }
            if alpha > 0.0 {
                // The shadow is black: it adds to the coverage, not to the colour.
                let i = (y * n + x) * 4;
                data[i] = (sum[2] / alpha).round() as u8;
                data[i + 1] = (sum[1] / alpha).round() as u8;
                data[i + 2] = (sum[0] / alpha).round() as u8;
                data[i + 3] = (alpha / (SS * SS) as f32 * 255.0).round() as u8;
            }
        }
    }
    data
}

/// The menu bar's icon is this many points square, as macOS's own are.
#[cfg(target_os = "macos")]
#[allow(dead_code, reason = "build.rs includes this file too, and draws only the Windows icon")]
pub const MENU_BAR_POINTS: f64 = 18.0;

/// RSnip's mark for macOS's menu bar (see `mac::tray`): the brackets and, if `dot`, the dot of the
/// app icon without its tile, black on clear, `size` pixels square (18 for one pixel a point, 36
/// for two). macOS takes it as a template image, tinting it to suit the menu bar. The lines are put
/// on whole pixels at either size, so they're sharp. RGBA, premultiplied (black is the same either
/// way).
#[cfg(target_os = "macos")]
#[allow(dead_code, reason = "build.rs includes this file too, and draws only the Windows icon")]
pub fn render_template(size: i32, dot: bool) -> Vec<u8> {
    let s = size as f32 / MENU_BAR_POINTS as f32;
    // The brackets' outer corners 2 points in, 1.5 points thick (2 pixels at one pixel a point).
    let (a, b) = ((2.0 * s).round(), size as f32 - (2.0 * s).round());
    let t = (1.5 * s).round().max(2.0);
    let len = (5.0 * s).round();
    let within = |p: f32, lo: f32, hi: f32| p >= lo && p < hi;
    let on_side = |p: f32| within(p, a, a + t) || within(p, b - t, b);
    let near_corner = |p: f32| within(p, a, a + len) || within(p, b - len, b);
    let centre = size as f32 / 2.0;
    let radius = 2.5 * s;
    coverage(size, |x, y| (on_side(x) && near_corner(y)) || (on_side(y) && near_corner(x)) || (dot && (x - centre).powi(2) + (y - centre).powi(2) <= radius * radius))
        .into_iter()
        .flat_map(|alpha| [0, 0, 0, alpha])
        .collect()
}

/// The red dot drawn in the middle of the menu bar's icon while RSnip is recording, in place of
/// its own (see `render_template`): `size` pixels square, RGBA, premultiplied.
#[cfg(target_os = "macos")]
#[allow(dead_code, reason = "build.rs includes this file too, and draws only the Windows icon")]
pub fn render_recording_dot(size: i32) -> Vec<u8> {
    // macOS's system red.
    const RED: [f32; 3] = [255.0, 59.0, 48.0];
    let s = size as f32 / MENU_BAR_POINTS as f32;
    let (centre, radius) = (size as f32 / 2.0, 4.0 * s);
    coverage(size, |x, y| (x - centre).powi(2) + (y - centre).powi(2) <= radius * radius)
        .into_iter()
        .flat_map(|alpha| {
            let [r, g, b] = RED.map(|c| (c * alpha as f32 / 255.0).round() as u8);
            [r, g, b, alpha]
        })
        .collect()
}

/// How much of each of `size` × `size` pixels `inside` (given a point in pixels) covers, 0 to 255.
#[cfg(target_os = "macos")]
#[allow(dead_code, reason = "build.rs includes this file too, and draws only the Windows icon")]
fn coverage(size: i32, inside: impl Fn(f32, f32) -> bool) -> Vec<u8> {
    const SS: usize = 4;
    let n = size as usize;
    let mut alpha = vec![0u8; n * n];
    for y in 0..n {
        for x in 0..n {
            let hits = (0..SS * SS).filter(|i| inside(x as f32 + (i % SS) as f32 / SS as f32 + 0.5 / SS as f32, y as f32 + (i / SS) as f32 / SS as f32 + 0.5 / SS as f32)).count();
            alpha[y * n + x] = (hits as f32 / (SS * SS) as f32 * 255.0).round() as u8;
        }
    }
    alpha
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    #[test]
    fn draws_the_menu_bar_mark_in_black_on_clear() {
        // At one pixel a point and two: where the brackets' corners are, and how thick and long.
        for (size, corner, line, arm) in [(18, 2, 2, 5), (36, 4, 3, 10)] {
            let px = super::render_template(size, true);
            let n = size as usize;
            assert_eq!(px.len(), n * n * 4);
            let at = |x: usize, y: usize| &px[(y * n + x) * 4..][..4];
            assert!(px.chunks_exact(4).all(|p| p[..3] == [0, 0, 0]), "only black, for macOS to tint");
            assert_eq!(at(0, 0)[3], 0, "clear at the edge");
            assert_eq!(at(corner, corner), &[0, 0, 0, 255], "{size}: a bracket's corner");
            // Sharp: whole pixels, with nothing half-covered beside them.
            let top: Vec<u8> = (0..n / 2).map(|x| at(x, corner)[3]).collect();
            assert!(top.iter().all(|&a| a == 0 || a == 255), "{size}: {top:?}");
            assert_eq!(top.iter().filter(|&&a| a == 255).count(), arm, "{size}: the top left arm");
            assert_eq!((0..n).filter(|&y| at(corner, y)[3] == 255).count(), 2 * arm, "{size}: the left arms");
            let side: Vec<u8> = (0..n / 4).map(|x| at(x, corner + line)[3]).collect();
            assert!(side.iter().all(|&a| a == 0 || a == 255), "{size}: {side:?}");
            assert_eq!(side.iter().filter(|&&a| a == 255).count(), line, "{size}: the side is {line} pixels thick: {side:?}");
            assert_eq!(at(n / 2, n / 2), &[0, 0, 0, 255], "the dot in the middle");
            assert_eq!(at(n / 2 - n / 4, n / 2)[3], 0, "clear between the dot and the brackets");
            assert_eq!(at(n / 2, corner + line + 1)[3], 0, "and inside the brackets");
            let recording = super::render_template(size, false);
            assert_eq!(recording[(n / 2 * n + n / 2) * 4 + 3], 0, "no dot of its own while recording");
            assert_eq!(recording[(corner * n + corner) * 4 + 3], 255, "but the brackets");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn draws_a_red_dot_for_recording() {
        let n = 36;
        let px = super::render_recording_dot(n as i32);
        let at = |x: usize, y: usize| &px[(y * n + x) * 4..][..4];
        assert_eq!(at(n / 2, n / 2), &[255, 59, 48, 255], "red in the middle");
        assert_eq!(at(n / 2 - 7, n / 2), &[255, 59, 48, 255], "8 points across");
        assert_eq!(at(n / 2 + 9, n / 2), &[0, 0, 0, 0], "clear outside it, where the brackets are");
        assert_eq!(at(0, 0), &[0, 0, 0, 0]);
        let edge = at(25, 21);
        assert!(edge[3] > 0 && edge[3] < 255 && edge[0] <= edge[3] && edge[1] < edge[0], "a smooth, premultiplied red edge: {edge:?}");
    }

    #[test]
    fn renders_square_bgra_with_transparent_corners() {
        let px = super::render(32);
        assert_eq!(px.len(), 32 * 32 * 4);
        assert_eq!(px[3], 0, "rounded corner is transparent");
        let centre = (16 * 32 + 16) * 4;
        assert_eq!(&px[centre..centre + 4], &[255, 255, 255, 255], "white dot in the middle");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn draws_the_mac_icon_inside_apples_grid() {
        let n = 1024;
        let px = super::render_mac(n as i32);
        let at = |x: usize, y: usize| &px[(y * n + x) * 4..][..4];
        assert_eq!(at(512, 512), &[255, 255, 255, 255], "white dot in the middle");
        assert_eq!(at(512, 60), &[0, 0, 0, 0], "clear above the tile");
        assert_eq!(at(60, 512)[3], 0, "clear beside it");
        assert_eq!(at(512, 104)[3], 255, "which starts 100 pixels in");
        assert!(at(512, 930)[3] > 0 && at(512, 930)[3] < 255, "a soft shadow below it");
        assert_eq!(at(512, 1000)[3], 0, "fading out before the edge");
    }
}
