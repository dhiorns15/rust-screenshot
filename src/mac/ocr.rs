//! Text recognition with Vision's `VNRecognizeTextRequest` (accurate, languages chosen
//! automatically), giving the words and boxes `gallery::words` works with: for search, the Copy
//! text tool and `rsnip --text`. It needs no permission and works offline, on whichever thread
//! calls it (no run loop needed), and blocks while it reads, so call it off the UI thread.

use std::path::Path;

use eframe::egui::{pos2, Rect};
use image::RgbaImage;
use objc2::rc::{autoreleasepool, Retained};
use objc2::{msg_send, AnyThread};
use objc2_core_foundation::{CFData, CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{kCGColorSpaceSRGB, CGBitmapContextCreate, CGBitmapContextCreateImage, CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGContext, CGDataProvider, CGImage, CGImageAlphaInfo, CGInterpolationQuality};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSRange};
use objc2_vision::{VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedText, VNRectangleObservation, VNRequest, VNRequestTextRecognitionLevel};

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
/// Each line Vision finds is a line; its words are what's between whitespace.
pub fn read_words(img: &RgbaImage) -> Result<Vec<Word>, String> {
    // Vision refuses anything 2 pixels or less across, and there's no text in it anyway.
    if img.width() <= 2 || img.height() <= 2 {
        return Ok(Vec::new());
    }
    // A plain thread has no autorelease pool, and the reader's lives as long as the library.
    autoreleasepool(|_| recognize(img))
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
    request.setAutomaticallyDetectsLanguage(true);
    // SAFETY: an empty options dictionary is of the right type.
    let handler = unsafe { VNImageRequestHandler::initWithCGImage_options(VNImageRequestHandler::alloc(), &image, &NSDictionary::new()) };
    let requests = NSArray::from_slice(&[AsRef::<VNRequest>::as_ref(&*request)]);
    handler.performRequests_error(&requests).map_err(|e| format!("Text recognition failed: {}", e.localizedDescription()))?;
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
        for (w, h) in [(0, 0), (0, 10), (10, 0), (1, 1), (2, 2), (3, 3), (2, 500), (5, 300), (4000, 3)] {
            assert_eq!(read_words(&RgbaImage::from_pixel(w, h, image::Rgba([255, 255, 255, 255]))), Ok(Vec::new()), "{w}×{h}");
        }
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

        let (tall, drawn) = draw(120, 1900, &[("Top", 20.0, 20.0, 28.0), ("Bottom", 10.0, 1840.0, 28.0)]);
        let words = read_words(&tall).unwrap();
        assert_eq!(texts(&words), ["Top", "Bottom"]);
        assert_eq!(words[1].line, 1);
        check_boxes(&words, &drawn, &tall);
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
