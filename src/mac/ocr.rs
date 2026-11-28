//! Text recognition with Vision's `VNRecognizeTextRequest` (accurate, languages chosen
//! automatically), giving the words and boxes `gallery::words` works with: for search, the Copy
//! text tool and `rsnip --text`. Filled in by P3; until then `AVAILABLE` is false, so the library
//! offers none (see `gallery::platform::ocr`).

use std::path::Path;

use image::RgbaImage;

use crate::gallery::words::Word;

/// Whether text can be read here yet.
pub const AVAILABLE: bool = false;

const NOT_YET: &str = "Reading text isn't available on macOS yet";

/// The text in the image file at `path`, for search, read in the background.
pub fn read_text(_path: &Path) -> Result<String, String> {
    Err(NOT_YET.into())
}

/// The words in `img`, with where each is, in reading order.
pub fn read_words(_img: &RgbaImage) -> Result<Vec<Word>, String> {
    Err(NOT_YET.into())
}
