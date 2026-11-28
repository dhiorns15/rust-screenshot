//! Text recognition with Vision's `VNRecognizeTextRequest` (accurate, languages chosen
//! automatically), giving the words and boxes `gallery::words` works with: for search, the Copy
//! text tool and `rsnip --text`. It needs no permission and works offline, on whichever thread
//! calls it (no run loop needed), and blocks while it reads, so call it off the UI thread.

use std::path::Path;

use eframe::egui::{pos2, vec2, Rect};
use image::RgbaImage;
use objc2::rc::{autoreleasepool, Retained};
use objc2::{msg_send, AnyThread};
use objc2_core_foundation::{CFData, CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{kCGColorSpaceSRGB, CGBitmapContextCreate, CGBitmapContextCreateImage, CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGContext, CGDataProvider, CGImage, CGImageAlphaInfo, CGInterpolationQuality};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSRange};
use objc2_vision::{VNErrorCode, VNErrorDomain, VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedText, VNRectangleObservation, VNRequest, VNRequestTextRecognitionLevel};

use crate::gallery::words::{self, Word};

/// Whether text can be read here: Vision has it on every macOS RSnip runs on.
pub const AVAILABLE: bool = true;

/// The text in the image file at `path`, for search: a line of text per line, words joined by
/// spaces. It reads the whole library in the background, so at a low priority (see `QUIET`), as Linux
/// reads it at the lowest. A GIF is read by its first frame.
pub fn read_text(path: &Path) -> Result<String, String> {
    let _quiet = Lowered::start();
    let img = image::open(path).map_err(|e| e.to_string())?.to_rgba8();
    read_words(&img).map(|words| words::text(&words))
}

/// The words in `img`, with where each is in its pixels (top-left origin), in reading order.
/// Each line Vision finds is a line; its words are what's between whitespace. A long, narrow
/// image (a scrolling capture) is read in overlapping bands (see `bands`), top to bottom or left
/// to right.
pub fn read_words(img: &RgbaImage) -> Result<Vec<Word>, String> {
    let (w, h) = img.dimensions();
    if w.min(h) < MIN_SIDE {
        return Ok(Vec::new());
    }
    let bands = bands(w, h);
    if let [_] = bands[..] {
        // A plain thread has no autorelease pool, and the reader's lives as long as the library.
        return autoreleasepool(|_| recognize(img));
    }
    // One band at a time, so only one band's copies are held at once. Each keeps the words
    // centred on its side of the middle of the overlap with the next (and a little past it, in
    // case the two put a word a pixel apart), less any the band before already has.
    let tall = h > w;
    let along = |r: Rect| if tall { r.center().y } else { r.center().x };
    let middle = |a: (u32, u32), b: (u32, u32)| (b.0 + a.1) as f32 / 2.0;
    let mut out: Vec<Word> = Vec::new();
    let mut before: Vec<Rect> = Vec::new();
    let mut line = 0;
    for (i, &(start, end)) in bands.iter().enumerate() {
        let (x, y) = if tall { (0, start) } else { (start, 0) };
        let (bw, bh) = if tall { (w, end - start) } else { (end - start, h) };
        let band = image::imageops::crop_imm(img, x, y, bw, bh).to_image();
        let words = autoreleasepool(|_| recognize(&band))?;
        drop(band);
        let from = if i == 0 { f32::NEG_INFINITY } else { middle(bands[i - 1], bands[i]) - SLACK };
        let to = bands.get(i + 1).map_or(f32::INFINITY, |&next| middle(bands[i], next) + SLACK);
        let mut kept = Vec::new();
        let mut band_line = None;
        for mut word in words {
            word.rect = word.rect.translate(vec2(x as f32, y as f32));
            let at = along(word.rect);
            if at < from || at >= to || before.iter().any(|&r| same_place(r, word.rect)) {
                continue;
            }
            if band_line != Some(word.line) {
                if band_line.is_some() || !out.is_empty() {
                    line += 1;
                }
                band_line = Some(word.line);
            }
            word.line = line;
            kept.push(word.rect);
            out.push(word);
        }
        before = kept;
    }
    Ok(out)
}

/// Narrower than this, an image has no room for a line of text.
const MIN_SIDE: u32 = 8;

/// The most Vision reads along an image's longer side: it shrinks a longer one to this (macOS 15
/// says so when that leaves too little of the shorter side), and a scrolling capture 30,000 px
/// tall shrunk to it keeps no text (macOS 27 read none of 1280×12,000 either).
const VISION_SIDE: u32 = 2800;

/// How far apart words read from two bands may be put and still count as the same word.
const SLACK: f32 = 16.0;

/// The bands along `w`×`h`'s longer side to read it in, as (start, end): the whole of it, unless
/// Vision would shrink it and it's long and narrow (a scrolling capture). Then each band is as long
/// as the image is wide (from half Vision's size, so it's enlarged too, up to all of it), and
/// overlaps the next by a quarter, so text up to that size that one cuts, the other has whole.
fn bands(w: u32, h: u32) -> Vec<(u32, u32)> {
    let (long, short) = (w.max(h), w.min(h));
    if long <= VISION_SIDE || long <= 2 * short {
        return vec![(0, long)];
    }
    let len = short.clamp(VISION_SIDE / 2, VISION_SIDE);
    let step = len - len / 4;
    let mut bands = Vec::new();
    let mut start = 0;
    while start + len < long {
        bands.push((start, start + len));
        start += step;
    }
    bands.push((long - len, long));
    bands
}

/// Whether two boxes are mostly the same place: they share over half the smaller one.
fn same_place(a: Rect, b: Rect) -> bool {
    let shared = a.intersect(b);
    shared.is_positive() && shared.area() > 0.5 * a.area().min(b.area())
}

/// Images up to this size across are read enlarged twice over: Vision misses some small text
/// (9–10 px) at its own size and reads it at double, and ordinary text the same either way.
const ENLARGE_UP_TO: u32 = 2000;

fn recognize(img: &RgbaImage) -> Result<Vec<Word>, String> {
    let mut image = cg_image(img).ok_or("Couldn't hand the image to Vision")?;
    if img.width().max(img.height()) <= ENLARGE_UP_TO {
        image = enlarged(&image, img.width() as usize * 2, img.height() as usize * 2).ok_or("Couldn't enlarge the image for Vision")?;
    }
    let request = VNRecognizeTextRequest::new();
    request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    request.setUsesLanguageCorrection(true);
    // The languages are left to Vision: Apple documents `recognitionLanguages` as an order of
    // preference and automatic detection as for when the language isn't known, but not what
    // setting both does.
    request.setAutomaticallyDetectsLanguage(true);
    // SAFETY: an empty options dictionary is of the right type.
    let handler = unsafe { VNImageRequestHandler::initWithCGImage_options(VNImageRequestHandler::alloc(), &image, &NSDictionary::new()) };
    let requests = NSArray::from_slice(&[AsRef::<VNRequest>::as_ref(&*request)]);
    if let Err(e) = handler.performRequests_error(&requests) {
        // Vision calls an image it can't take (too small, after what it does to it) invalid; one
        // made here is otherwise fine, so there's no text in it.
        // SAFETY: VNErrorDomain is a constant Vision defines.
        let vision = unsafe { VNErrorDomain }.is_some_and(|domain| &*e.domain() == domain);
        if vision && e.code() == VNErrorCode::InvalidImage.0 {
            return Ok(Vec::new());
        }
        return Err(format!("Text recognition failed: {}", e.localizedDescription()));
    }
    let (w, h) = (img.width() as f32, img.height() as f32);
    let mut out = Vec::new();
    let mut line = 0;
    for observation in request.results().unwrap_or_default().iter() {
        let Some(candidate) = observation.topCandidates(1).firstObject() else { continue };
        let text = candidate.string().to_string();
        let found = split_words(&text);
        if found.is_empty() {
            continue;
        }
        // SAFETY: plain getters on the observation.
        let line_box = unsafe { corners(&observation) };
        let utf16_len = text.encode_utf16().count();
        for (word, start, len) in found {
            let quad = word_box(&candidate, start, len).unwrap_or_else(|| {
                // Vision didn't say, so a share of the line's box, by position in it.
                let [x0, y0, x1, y1] = line_box;
                let at = |i: usize| x0 + (x1 - x0) * i as f64 / utf16_len.max(1) as f64;
                [at(start), y0, at(start + len), y1]
            });
            out.push(Word { text: word.to_owned(), rect: to_pixels(quad, w, h), line });
        }
        line += 1;
    }
    Ok(out)
}

/// The whitespace-separated words in `text`, each with where it starts and how long it is in
/// UTF-16 units (what `NSRange` counts in Vision's strings).
fn split_words(text: &str) -> Vec<(&str, usize, usize)> {
    let mut out = Vec::new();
    let mut utf16 = 0;
    let mut start: Option<(usize, usize)> = None;
    for (i, c) in text.char_indices() {
        match (c.is_whitespace(), start) {
            (true, Some((byte, unit))) => {
                out.push((&text[byte..i], unit, utf16 - unit));
                start = None;
            }
            (false, None) => start = Some((i, utf16)),
            _ => {}
        }
        utf16 += c.len_utf16();
    }
    if let Some((byte, unit)) = start {
        out.push((&text[byte..], unit, utf16 - unit));
    }
    out
}

/// The box Vision gives for `len` UTF-16 units from `start` of `candidate`'s string, as
/// normalised `[left, bottom, right, top]`.
fn word_box(candidate: &VNRecognizedText, start: usize, len: usize) -> Option<[f64; 4]> {
    let range = NSRange::new(start, len);
    // SAFETY: `boundingBoxForRange:error:` takes an NSRange within the string and gives a
    // rectangle observation or an error; objc2-vision doesn't bind it.
    let found: Result<Retained<VNRectangleObservation>, Retained<NSError>> = unsafe { msg_send![candidate, boundingBoxForRange: range, error: _] };
    // SAFETY: plain getters on the observation.
    found.ok().map(|quad| unsafe { corners(&quad) })
}

/// The smallest upright box around `quad`'s corners, normalised `[left, bottom, right, top]`
/// (text that's turned a little still gets all of itself in its box).
///
/// # Safety
/// Only calls the observation's corner getters.
unsafe fn corners(quad: &VNRectangleObservation) -> [f64; 4] {
    let points: [CGPoint; 4] = unsafe { [quad.topLeft(), quad.topRight(), quad.bottomLeft(), quad.bottomRight()] };
    let xs = points.map(|p| p.x);
    let ys = points.map(|p| p.y);
    let min = |v: [f64; 4]| v.into_iter().fold(f64::INFINITY, f64::min);
    let max = |v: [f64; 4]| v.into_iter().fold(f64::NEG_INFINITY, f64::max);
    [min(xs), min(ys), max(xs), max(ys)]
}

/// A normalised box with its origin at the bottom left, as pixels in a `w`×`h` image with the
/// origin at the top left, kept inside the image.
fn to_pixels([left, bottom, right, top]: [f64; 4], w: f32, h: f32) -> Rect {
    let x = |v: f64| (v as f32 * w).clamp(0.0, w);
    let y = |v: f64| ((1.0 - v as f32) * h).clamp(0.0, h);
    Rect::from_min_max(pos2(x(left), y(top)), pos2(x(right), y(bottom)))
}

/// `img` as a CGImage, its alpha ignored (as Linux's Tesseract path drops it). Core Graphics
/// keeps its own copy of the pixels, so nothing here has to outlive what Vision holds on to.
fn cg_image(img: &RgbaImage) -> Option<CFRetained<CGImage>> {
    let data = CFData::from_bytes(img.as_raw());
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    let space = srgb()?;
    let (w, h) = (img.width() as usize, img.height() as usize);
    // SAFETY: the provider holds w×h tightly packed 8-bit RGBA pixels, and `decode` may be null.
    unsafe {
        CGImage::new(
            w,
            h,
            8,
            32,
            w * 4,
            Some(&space),
            CGBitmapInfo(CGImageAlphaInfo::NoneSkipLast.0),
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

/// `image` redrawn at `w`×`h` with Core Graphics' best smoothing. The boxes Vision gives are
/// fractions of the image, so they need no scaling back.
fn enlarged(image: &CGImage, w: usize, h: usize) -> Option<CFRetained<CGImage>> {
    let space = srgb()?;
    // SAFETY: a null `data` has Core Graphics allocate the pixels (and work out the row length).
    let context = unsafe { CGBitmapContextCreate(std::ptr::null_mut(), w, h, 8, 0, Some(&space), CGImageAlphaInfo::NoneSkipLast.0) }?;
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
    CGContext::draw_image(Some(&context), CGRect::new(CGPoint::ZERO, CGSize::new(w as f64, h as f64)), Some(image));
    CGBitmapContextCreateImage(Some(&context))
}

/// sRGB, what screenshots are in.
fn srgb() -> Option<CFRetained<CGColorSpace>> {
    // SAFETY: kCGColorSpaceSRGB is a constant Core Graphics defines.
    CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
}

/// How the library's text is read: below anything the user is waiting on (Vision's own work
/// follows it, as measured). Not the lowest class, "background": that also throttles reading
/// files, and on a busy machine Vision then took 35–85 s to load its models for the first read,
/// rather than 1–5 s.
const QUIET: libc::qos_class_t = libc::qos_class_t::QOS_CLASS_UTILITY;

/// This thread at `QUIET` priority until dropped, then back as it was: reading the library's
/// text shouldn't take time from anything the user is doing.
struct Lowered(Option<libc::qos_class_t>);

impl Lowered {
    fn start() -> Lowered {
        let mut was = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut priority = 0;
        // SAFETY: asks about and changes only the calling thread.
        unsafe {
            if libc::pthread_get_qos_class_np(libc::pthread_self(), &mut was, &mut priority) != 0 {
                return Lowered(None);
            }
            Lowered((libc::pthread_set_qos_class_self_np(QUIET, 0) == 0).then_some(was))
        }
    }
}

impl Drop for Lowered {
    fn drop(&mut self) {
        let Some(was) = self.0 else { return };
        // SAFETY: changes only the calling thread.
        unsafe {
            // If it had none and can't be given none again, the default is the nearest.
            if libc::pthread_set_qos_class_self_np(was, 0) != 0 {
                libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_DEFAULT, 0);
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use ab_glyph::{Font, FontVec, PxScale, ScaleFont};

    /// A font with Latin, accents and Japanese in it (Hiragino ships with every macOS).
    fn font() -> FontVec {
        let data = std::fs::read("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc").expect("Hiragino Sans");
        FontVec::try_from_vec_and_index(data, 0).expect("a font")
    }

    /// A white `w`×`h` image with each `(text, left, top, size)` drawn on it in black, and the
    /// words drawn with the box around each one's ink, in order.
    fn draw(w: u32, h: u32, lines: &[(&str, f32, f32, f32)]) -> (RgbaImage, Vec<(String, Rect)>) {
        let font = font();
        let mut img = RgbaImage::from_pixel(w, h, image::Rgba([255, 255, 255, 255]));
        let mut words: Vec<(String, Rect)> = Vec::new();
        for &(text, left, top, size) in lines {
            let scale = PxScale::from(size);
            let scaled = font.as_scaled(scale);
            let mut x = left;
            let mut in_word = false;
            for c in text.chars() {
                let id = font.glyph_id(c);
                if c.is_whitespace() {
                    in_word = false;
                } else {
                    if !in_word {
                        words.push((String::new(), Rect::NOTHING));
                        in_word = true;
                    }
                    let word = words.last_mut().unwrap();
                    word.0.push(c);
                    if let Some(outline) = font.outline_glyph(id.with_scale_and_position(scale, ab_glyph::point(x, top + scaled.ascent()))) {
                        let b = outline.px_bounds();
                        word.1 = word.1.union(Rect::from_min_max(pos2(b.min.x, b.min.y), pos2(b.max.x, b.max.y)));
                        outline.draw(|gx, gy, coverage| {
                            let (px, py) = (b.min.x as i64 + gx as i64, b.min.y as i64 + gy as i64);
                            if (0..w as i64).contains(&px) && (0..h as i64).contains(&py) {
                                let p = img.get_pixel_mut(px as u32, py as u32);
                                let v = ((255.0 * (1.0 - coverage.clamp(0.0, 1.0))) as u8).min(p.0[0]);
                                *p = image::Rgba([v, v, v, 255]);
                            }
                        });
                    }
                }
                x += scaled.h_advance(id);
            }
        }
        (img, words)
    }

    /// Checks each word read has the box of the word drawn at the same place in the list: around
    /// all its ink (give or take a few pixels), not reaching the next word's, and inside the image.
    fn check_boxes(read: &[Word], drawn: &[(String, Rect)], img: &RgbaImage) {
        assert_eq!(read.len(), drawn.len(), "{read:?}");
        let image = Rect::from_min_max(pos2(0.0, 0.0), pos2(img.width() as f32, img.height() as f32));
        for (i, (word, (text, ink))) in read.iter().zip(drawn).enumerate() {
            assert!(image.contains_rect(word.rect), "{word:?} is outside the image");
            assert!(word.rect.expand(4.0).contains_rect(*ink), "{word:?} doesn't cover {text:?} drawn at {ink:?}");
            assert!(ink.x_range().contains(word.rect.center().x), "{word:?} isn't centred on {text:?} drawn at {ink:?}");
            if let Some((_, next)) = drawn.get(i + 1).filter(|(_, next)| next.top() < ink.bottom()) {
                assert!(word.rect.right() < next.left() + 4.0, "{word:?} runs into the next word, drawn at {next:?}");
            }
        }
    }

    fn texts(words: &[Word]) -> Vec<&str> {
        words.iter().map(|w| w.text.as_str()).collect()
    }

    #[test]
    fn reads_words_in_order_with_their_boxes() {
        let (img, drawn) = draw(640, 120, &[("Hello RSnip 123", 20.0, 20.0, 28.0), ("second line here", 20.0, 70.0, 28.0)]);
        let words = read_words(&img).unwrap();
        assert_eq!(texts(&words), ["Hello", "RSnip", "123", "second", "line", "here"]);
        assert_eq!(words.iter().map(|w| w.line).collect::<Vec<_>>(), [0, 0, 0, 1, 1, 1], "two lines");
        assert_eq!(words::text(&words), "Hello RSnip 123\nsecond line here");
        check_boxes(&words, &drawn, &img);
    }

    #[test]
    fn reads_small_ui_text() {
        // A menu bar's worth at 13 px, as on a screen at its own size.
        let (img, drawn) = draw(400, 40, &[("File Edit View Window Help", 10.0, 12.0, 13.0)]);
        let words = read_words(&img).unwrap();
        assert_eq!(words::text(&words), "File Edit View Window Help");
        check_boxes(&words, &drawn, &img);
    }

    #[test]
    fn an_image_without_text_has_no_words() {
        let plain = RgbaImage::from_pixel(300, 80, image::Rgba([255, 255, 255, 255]));
        assert_eq!(read_words(&plain), Ok(Vec::new()));
    }

    #[test]
    fn tiny_images_have_no_words() {
        let white = |w, h| RgbaImage::from_pixel(w, h, image::Rgba([255, 255, 255, 255]));
        for (w, h) in [(0, 0), (0, 10), (10, 0), (1, 1), (2, 2), (3, 3), (2, 500), (5, 300), (7, 30000), (4000, 3), (12000, 7), (8, 8), (8, 4000)] {
            assert_eq!(read_words(&white(w, h)), Ok(Vec::new()), "{w}×{h}");
        }
        // What Vision says when it can't take an image (it wants each side over 2 px, after
        // shrinking a long one) counts as no text too.
        assert_eq!(autoreleasepool(|_| recognize(&white(1, 1))), Ok(Vec::new()));
    }

    #[test]
    fn keeps_the_boxes_of_text_beyond_ascii() {
        // Each line on its own: Vision picks one language per line, so a line mixing Latin and
        // Japanese comes back with the Japanese misread.
        let (img, drawn) = draw(440, 110, &[("café — naïve", 20.0, 16.0, 32.0), ("日本語のテキスト", 20.0, 62.0, 32.0)]);
        let words = read_words(&img).unwrap();
        let read = texts(&words);
        assert!(matches!(read[..], ["café", "—" | "–" | "-", "naïve", "日本語のテキスト"]), "{read:?}");
        assert_eq!(words.iter().map(|w| w.line).collect::<Vec<_>>(), [0, 0, 0, 1]);
        check_boxes(&words, &drawn, &img);
    }

    #[test]
    fn splits_words_counting_in_utf16() {
        // é and ï are one unit each, the dash and each kanji one, 𝄞 two; the bytes differ.
        let words = split_words("  café — naïve\t日本語 𝄞x ");
        assert_eq!(words, [("café", 2, 4), ("—", 7, 1), ("naïve", 9, 5), ("日本語", 15, 3), ("𝄞x", 19, 3)]);
        assert_eq!(split_words(""), []);
        assert_eq!(split_words(" \u{a0} "), [], "a no-break space is a space");
    }

    #[test]
    fn reads_tall_and_wide_images() {
        // Wide enough not to be enlarged. (Much wider for its height than this, 40 to 1 or so,
        // Vision now and then misses a word off on its own.)
        let (wide, drawn) = draw(2400, 120, &[("Start of it", 20.0, 46.0, 24.0), ("Finish here", 2240.0, 46.0, 24.0)]);
        let words = read_words(&wide).unwrap();
        assert_eq!(texts(&words), ["Start", "of", "it", "Finish", "here"]);
        assert_eq!(words[3].line, 1, "far apart, they're read as two lines");
        check_boxes(&words, &drawn, &wide);

        // No word asserted is all letters with Cyrillic or Greek look-alikes: macOS 15 read a lone
        // "Top" as Russian "Тор".
        let (tall, drawn) = draw(120, 1900, &[("First", 20.0, 20.0, 28.0), ("Last", 10.0, 1840.0, 28.0)]);
        let words = read_words(&tall).unwrap();
        assert_eq!(texts(&words), ["First", "Last"]);
        assert_eq!(words[1].line, 1);
        check_boxes(&words, &drawn, &tall);
    }

    #[test]
    fn reads_ordinary_images_whole_and_long_ones_in_bands() {
        // Screenshots, crops and everything the other tests read: one pass, as before.
        for (w, h) in [(3274, 2048), (5120, 2880), (1280, 800), (640, 120), (2400, 120), (120, 1900), (1280, 2560), (2800, 40)] {
            assert_eq!(bands(w, h), [(0, w.max(h))], "{w}×{h}");
        }
        // A scrolling capture: bands as long as it's wide, overlapping by a quarter, to the end.
        let tall = bands(1280, 30000);
        assert!(tall.iter().all(|&(start, end)| end - start == 1400), "{tall:?}");
        assert_eq!((tall[0].0, tall.last().unwrap().1), (0, 30000));
        assert!(tall.windows(2).all(|b| b[0].1 >= b[1].0 + 350 && b[1].0 > b[0].0), "{tall:?}");
        assert_eq!(tall.len(), 29);
        // Wider ones get longer bands, up to the most Vision reads unshrunk.
        assert!(bands(2560, 30000).iter().all(|&(start, end)| end - start == 2560));
        assert!(bands(3000, 30000).iter().all(|&(start, end)| end - start == 2800));
        assert!(bands(12000, 800).iter().all(|&(start, end)| end - start == 1400));
    }

    /// Draws "Line <n>" at 20 px centred on each of `at` along the long side of a `w`×`h` image,
    /// reads it, and checks each comes back once, in order, where it was drawn.
    fn check_banded(w: u32, h: u32, at: &[u32]) {
        let tall = h > w;
        let labels: Vec<String> = at.iter().map(|n| format!("Line {n}")).collect();
        let lines: Vec<_> = labels.iter().zip(at).map(|(label, &n)| if tall { (label.as_str(), 40.0, n as f32 - 10.0, 20.0) } else { (label.as_str(), n as f32 - 40.0, h as f32 / 2.0 - 10.0, 20.0) }).collect();
        let (img, drawn) = draw(w, h, &lines);
        let words = read_words(&img).unwrap();
        let expected: Vec<&str> = labels.iter().flat_map(|l| l.split(' ')).collect();
        assert_eq!(texts(&words), expected);
        check_boxes(&words, &drawn, &img);
        let lines: Vec<usize> = words.iter().map(|w| w.line).collect();
        if tall {
            let each: Vec<usize> = (0..at.len()).flat_map(|i| [i, i]).collect();
            assert_eq!(lines, each, "a line each, numbered from the top");
        } else {
            assert!(lines[0] == 0 && lines.windows(2).all(|l| l[1] == l[0] || l[1] == l[0] + 1), "numbered from the left: {lines:?}");
        }
    }

    #[test]
    fn reads_a_scrolling_capture_in_bands() {
        // 1280 wide: bands at 0–1400, 1050–2450, 2100–3500, 3150–4550, 4200–5600, 4600–6000.
        // Text at the top and bottom, on each band's edges, and on the middle of each overlap.
        let bands = bands(1280, 6000);
        assert_eq!(bands.len(), 6);
        let mut at = vec![20, 5980];
        for pair in bands.windows(2) {
            at.extend([pair[1].0, pair[0].1, (pair[1].0 + pair[0].1) / 2]);
        }
        at.sort();
        at.dedup();
        check_banded(1280, 6000, &at);
    }

    #[test]
    fn reads_a_wide_image_in_bands() {
        let bands = bands(6000, 300);
        let mut at = vec![60, 5940];
        for pair in bands.windows(2) {
            at.extend([pair[1].0, pair[0].1]);
        }
        at.sort();
        // Each label is about 90 px wide, so only edges far enough apart.
        at.dedup_by(|next, kept| *next < *kept + 200);
        check_banded(6000, 300, &at);
    }

    #[test]
    fn turns_visions_boxes_into_pixels() {
        assert_eq!(to_pixels([0.25, 0.5, 0.75, 1.0], 200.0, 100.0), Rect::from_min_max(pos2(50.0, 0.0), pos2(150.0, 50.0)), "the top half");
        assert_eq!(to_pixels([-0.1, -0.2, 1.3, 0.875], 200.0, 100.0), Rect::from_min_max(pos2(0.0, 12.5), pos2(200.0, 100.0)), "kept inside");
    }

    /// The calling thread's quality of service.
    fn qos() -> u32 {
        let (mut class, mut priority) = (libc::qos_class_t::QOS_CLASS_UNSPECIFIED, 0);
        // SAFETY: asks about the calling thread.
        assert_eq!(unsafe { libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut priority) }, 0);
        class as u32
    }

    #[test]
    fn reads_a_file_for_search_in_the_background() {
        let dir = std::env::temp_dir().join(format!("rsnip-vision-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (img, _) = draw(640, 120, &[("Hello RSnip 123", 20.0, 20.0, 28.0), ("second line here", 20.0, 70.0, 28.0)]);
        let (png, jpg, gif) = (dir.join("shot.png"), dir.join("shot.jpg"), dir.join("shot.gif"));
        img.save(&png).unwrap();
        image::DynamicImage::ImageRgba8(img.clone()).to_rgb8().save(&jpg).unwrap();
        img.save(&gif).unwrap();
        // On a plain thread, as the library's reader is: no run loop, no autorelease pool.
        let read = std::thread::spawn(move || {
            let before = qos();
            let read = [&png, &jpg, &gif].map(|path| read_text(path));
            assert_eq!(qos(), before, "the thread's priority is put back");
            let quiet = Lowered::start();
            assert_eq!(qos(), QUIET as u32);
            drop(quiet);
            assert_eq!(qos(), before);
            read
        })
        .join()
        .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        for text in read {
            assert_eq!(text.unwrap(), "Hello RSnip 123\nsecond line here");
        }
        assert!(read_text(&dir.join("gone.png")).is_err());
    }

    /// By hand: prints what's read from the screenshot `RSNIP_OCR_FILE`, how long it took and how
    /// much memory it used; with `RSNIP_OCR_CROP=x,y,w,h`, the words in that part with their boxes.
    #[test]
    #[ignore]
    fn reads_a_screenshot() {
        let path = std::env::var("RSNIP_OCR_FILE").expect("RSNIP_OCR_FILE");
        let footprint = || {
            let out = std::process::Command::new("footprint").args(["-p", &std::process::id().to_string()]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).lines().find_map(|l| l.split_once("Footprint: ").map(|(_, f)| f.to_owned())).unwrap_or_default()
        };
        println!("footprint before: {}", footprint());
        if let Ok(crop) = std::env::var("RSNIP_OCR_CROP") {
            let [x, y, w, h] = crop.split(',').map(|n| n.parse().unwrap()).collect::<Vec<u32>>()[..] else { panic!("x,y,w,h") };
            let mut img = image::imageops::crop_imm(&image::open(&path).unwrap().to_rgba8(), x, y, w, h).to_image();
            let start = std::time::Instant::now();
            let words = read_words(&img).unwrap();
            println!("{} words in {:?}", words.len(), start.elapsed());
            for w in &words {
                println!("{:>4} {:?} {:?}", w.line, w.text, w.rect);
            }
            // The crop with each word's box outlined in red, to compare with the text in it.
            for r in words.iter().map(|w| w.rect) {
                let (x0, y0, x1, y1) = (r.left() as u32, r.top() as u32, (r.right() as u32).min(w - 1), (r.bottom() as u32).min(h - 1));
                for x in x0..=x1 {
                    img.put_pixel(x, y0, image::Rgba([255, 0, 0, 255]));
                    img.put_pixel(x, y1, image::Rgba([255, 0, 0, 255]));
                }
                for y in y0..=y1 {
                    img.put_pixel(x0, y, image::Rgba([255, 0, 0, 255]));
                    img.put_pixel(x1, y, image::Rgba([255, 0, 0, 255]));
                }
            }
            img.save(std::env::temp_dir().join("rsnip-ocr-crop.png")).unwrap();
        } else {
            for _ in 0..3 {
                let start = std::time::Instant::now();
                let text = read_text(Path::new(&path)).unwrap();
                println!("--- {} lines in {:?}, footprint {}", text.lines().count(), start.elapsed(), footprint());
                if std::env::var_os("RSNIP_OCR_QUIET").is_none() {
                    println!("{text}");
                }
            }
        }
    }
}
