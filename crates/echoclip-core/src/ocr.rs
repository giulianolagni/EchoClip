//! Local OCR, perceptual hashing and the screenshot cache.
//!
//! OCR works entirely in memory, so that the Privacy Firewall can inspect the
//! recognized text before anything is written. Callers must call
//! [`save_compressed_image`] only after the firewall allowed the image.
//!
//! OCR is best effort: without an engine (no Windows OCR language, or no
//! `tesseract` on Linux) it returns `Ok(None)`.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};

/// Wider images are downscaled before they are cached.
const MAX_CACHED_WIDTH: u32 = 2560;

#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
    #[error("file error: {0}")]
    Io(#[from] std::io::Error),
    #[cfg(target_os = "windows")]
    #[error("Windows OCR error: {0}")]
    Windows(#[from] windows::core::Error),
    #[cfg(target_os = "linux")]
    #[error("tesseract failed: {0}")]
    Tesseract(std::process::ExitStatus),
    #[cfg(target_os = "windows")]
    #[error("the OCR thread panicked")]
    ThreadPanicked,
}

/// 64-bit difference hash: one bit per horizontally adjacent pair of a 9x8
/// grayscale thumbnail.
pub fn compute_dhash(img: &DynamicImage) -> u64 {
    let small = imageops::resize(&img.to_luma8(), 9, 8, FilterType::Triangle);
    let mut hash = 0;
    for y in 0..8 {
        for x in 0..8 {
            let brighter = small.get_pixel(x, y).0[0] > small.get_pixel(x + 1, y).0[0];
            hash = (hash << 1) | u64::from(brighter);
        }
    }
    hash
}

/// Writes `img` to `{cache_dir}/{stem}.png`, downscaled if very wide.
pub fn save_compressed_image(
    img: &DynamicImage,
    cache_dir: &Path,
    stem: &str,
) -> Result<PathBuf, OcrError> {
    std::fs::create_dir_all(cache_dir)?;
    let resized = (img.width() > MAX_CACHED_WIDTH)
        .then(|| img.resize(MAX_CACHED_WIDTH, img.height(), FilterType::Triangle));
    let mut bytes = Vec::new();
    resized
        .as_ref()
        .unwrap_or(img)
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)?;
    let path = cache_dir.join(format!("{stem}.png"));
    // Renamed into place, so a failed write never leaves a truncated image.
    let partial = cache_dir.join(format!("{stem}.png.partial"));
    let written = std::fs::write(&partial, bytes).and_then(|()| std::fs::rename(&partial, &path));
    if let Err(error) = written {
        // Best effort: the original error is the one worth reporting.
        let _ = std::fs::remove_file(&partial);
        return Err(error.into());
    }
    Ok(path)
}

/// Recognizes the text in an encoded image. Returns `Ok(None)` if there is no
/// text or no OCR engine.
pub fn run_ocr(image_bytes: &[u8]) -> Result<Option<String>, OcrError> {
    ocr_image(&image::load_from_memory(image_bytes)?)
}

/// Like [`run_ocr`], for an already decoded image.
pub(crate) fn ocr_image(img: &DynamicImage) -> Result<Option<String>, OcrError> {
    let text = platform::recognize(&flatten(img))?;
    Ok(text
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty()))
}

/// Composites over white. Engines ignore alpha, which would turn dark text on a
/// transparent background into dark text on black.
fn flatten(img: &DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let over_white = |channel: u8| {
            let alpha = u32::from(a);
            ((u32::from(channel) * alpha + 255 * (255 - alpha)) / 255) as u8
        };
        Rgb([over_white(r), over_white(g), over_white(b)])
    })
}

#[cfg(target_os = "windows")]
mod platform {
    use std::io::Cursor;
    use std::thread;

    use image::imageops::{self, FilterType};
    use image::{ImageFormat, RgbImage};
    use windows::core::HSTRING;
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, SoftwareBitmap,
    };
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

    use super::OcrError;

    /// Overlap between the strips of a tall image, enough for a line of text.
    const STRIP_OVERLAP: u32 = 120;

    pub(super) fn recognize(img: &RgbImage) -> Result<Option<String>, OcrError> {
        // A fresh thread has no single-threaded apartment, in which waiting on
        // a WinRT operation would fail or deadlock.
        thread::scope(|scope| {
            thread::Builder::new()
                .name("echoclip-ocr".into())
                .spawn_scoped(scope, || recognize_here(img))?
                .join()
                .map_err(|_| OcrError::ThreadPanicked)?
        })
    }

    fn engine() -> Option<OcrEngine> {
        OcrEngine::TryCreateFromUserProfileLanguages()
            .ok()
            .or_else(|| {
                ["en-US", "pt-BR"].iter().find_map(|tag| {
                    let language = Language::CreateLanguage(&HSTRING::from(*tag)).ok()?;
                    OcrEngine::TryCreateFromLanguage(&language).ok()
                })
            })
    }

    fn recognize_here(img: &RgbImage) -> Result<Option<String>, OcrError> {
        let Some(engine) = engine() else {
            return Ok(None);
        };
        let limit = OcrEngine::MaxImageDimension()?;
        let narrowed = (img.width() > limit).then(|| {
            let height = u64::from(img.height()) * u64::from(limit) / u64::from(img.width());
            imageops::resize(img, limit, (height as u32).max(1), FilterType::Triangle)
        });
        let img = narrowed.as_ref().unwrap_or(img);

        // Tall images are read in strips: shrinking them to fit could make
        // small text, and therefore secrets, unreadable.
        let mut lines = Vec::new();
        let mut top = 0;
        loop {
            let height = limit.min(img.height() - top);
            let strip = imageops::crop_imm(img, 0, top, img.width(), height).to_image();
            recognize_strip(&engine, &strip, &mut lines)?;
            if top + height >= img.height() {
                break;
            }
            top += limit.saturating_sub(STRIP_OVERLAP).max(1);
        }
        Ok((!lines.is_empty()).then(|| lines.join("\n")))
    }

    fn recognize_strip(
        engine: &OcrEngine,
        img: &RgbImage,
        lines: &mut Vec<String>,
    ) -> Result<(), OcrError> {
        // BMP is the cheapest format for the Windows decoder to read back.
        let mut bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Bmp)?;
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream)?;
        writer.WriteBytes(&bytes)?;
        writer.StoreAsync()?.get()?;
        writer.DetachStream()?;
        stream.Seek(0)?;

        let decoder = BitmapDecoder::CreateAsync(&stream)?.get()?;
        let bitmap = decoder.GetSoftwareBitmapAsync()?.get()?;
        let bitmap = SoftwareBitmap::ConvertWithAlpha(
            &bitmap,
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Premultiplied,
        )?;
        for line in engine.RecognizeAsync(&bitmap)?.get()?.Lines()? {
            lines.push(line.Text()?.to_string());
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::io::{Cursor, ErrorKind, Write};
    use std::process::{Command, Output, Stdio};
    use std::thread;

    use image::{ImageFormat, RgbImage};

    use super::OcrError;

    /// The image is piped, never written to disk: it has not been inspected yet.
    fn tesseract(png: &[u8], languages: &str) -> std::io::Result<Output> {
        let mut child = Command::new("tesseract")
            .args(["stdin", "stdout", "-l", languages])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take();
        thread::scope(|scope| {
            scope.spawn(move || {
                if let Some(mut stdin) = stdin {
                    // A failure here shows up in the exit status.
                    let _ = stdin.write_all(png);
                }
            });
            child.wait_with_output()
        })
    }

    pub(super) fn recognize(img: &RgbImage) -> Result<Option<String>, OcrError> {
        let mut png = Vec::new();
        img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)?;
        let mut output = match tesseract(&png, "por+eng") {
            Ok(output) => output,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !output.status.success() {
            // The Portuguese data may not be installed.
            output = tesseract(&png, "eng")?;
        }
        if !output.status.success() {
            return Err(OcrError::Tesseract(output.status));
        }
        Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()))
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
mod platform {
    use image::RgbImage;

    use super::OcrError;

    pub(super) fn recognize(_img: &RgbImage) -> Result<Option<String>, OcrError> {
        Ok(None)
    }
}

/// Renders text with a tiny bitmap font, for the OCR and capture tests.
#[cfg(test)]
pub(crate) mod test_image {
    use std::io::Cursor;

    use image::imageops::FilterType;
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage};

    /// Pixels per font dot.
    const SCALE: u32 = 6;
    const MARGIN: u32 = 48;

    /// Rows of 5-bit dots, for the characters the tests draw.
    fn glyph(c: char) -> [u8; 7] {
        match c {
            ' ' => [0; 7],
            '0' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
            '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
            '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
            '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
            '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
            'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
            'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
            'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
            'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
            'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
            'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
            'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
            other => panic!("no glyph for {other:?}"),
        }
    }

    /// Black `text` on white.
    pub(crate) fn text(text: &str) -> DynamicImage {
        let columns = text.chars().count() as u32 * 6;
        let mut img = RgbImage::from_pixel(
            columns * SCALE + 2 * MARGIN,
            7 * SCALE + 2 * MARGIN,
            Rgb([255; 3]),
        );
        for (index, c) in text.chars().enumerate() {
            for (row, bits) in (0..).zip(glyph(c)) {
                for column in (0..5).filter(|column| bits & (0x10 >> column) != 0) {
                    let left = MARGIN + (index as u32 * 6 + column) * SCALE;
                    let top = MARGIN + row * SCALE;
                    for (dx, dy) in (0..SCALE).flat_map(|x| (0..SCALE).map(move |y| (x, y))) {
                        img.put_pixel(left + dx, top + dy, Rgb([0; 3]));
                    }
                }
            }
        }
        // Windows OCR misreads hard pixel edges; resampling smooths them.
        let (width, height) = (img.width() * 4 / 3, img.height() * 4 / 3);
        DynamicImage::ImageRgb8(img).resize_exact(width, height, FilterType::Triangle)
    }

    pub(crate) fn png(img: &DynamicImage) -> Vec<u8> {
        let mut bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .expect("encode png");
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::hamming_distance_u64;

    fn pattern(width: u32, height: u32, brightness: u8) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(width, height, |x, y| {
            let (fx, fy) = (
                f64::from(x) / f64::from(width),
                f64::from(y) / f64::from(height),
            );
            let wave = (fx * 9.0 + fy * 4.0).sin() * (fy * 7.0 + fx * 2.0).cos();
            Rgb([(wave * 90.0 + 110.0) as u8 + brightness; 3])
        }))
    }

    #[test]
    fn dhash_survives_rescaling_and_brightness_only() {
        let original = compute_dhash(&pattern(320, 240, 0));
        assert_eq!(original, compute_dhash(&pattern(320, 240, 0)));
        for similar in [pattern(320, 240, 20), pattern(640, 480, 0)] {
            let distance = hamming_distance_u64(original, compute_dhash(&similar));
            assert!(distance <= 4, "{distance}");
        }
        let inverted = {
            let mut img = pattern(320, 240, 0);
            img.invert();
            img
        };
        let distance = hamming_distance_u64(original, compute_dhash(&inverted));
        assert!(distance > 32, "{distance}");
    }

    #[test]
    fn saved_images_decode_back_and_wide_ones_are_downscaled() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let cache = dir.path().join("images");
        let small = pattern(64, 48, 0);
        let path = save_compressed_image(&small, &cache, "small").expect("save");
        assert_eq!(path, cache.join("small.png"));
        let decoded = image::open(&path).expect("decode");
        assert_eq!(decoded.to_rgb8(), small.to_rgb8());

        let wide = save_compressed_image(&pattern(5120, 200, 0), &cache, "wide").expect("save");
        let decoded = image::open(wide).expect("decode");
        assert_eq!((decoded.width(), decoded.height()), (2560, 100));
        assert_eq!(std::fs::read_dir(&cache).expect("list").count(), 2);
    }

    #[test]
    fn transparent_pixels_become_white() {
        let clear = DynamicImage::ImageRgba8(image::RgbaImage::new(2, 2));
        assert!(flatten(&clear).pixels().all(|p| p.0 == [255; 3]));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_ocr_reads_rendered_text() {
        let bytes = test_image::png(&test_image::text("ECHOCLIP 2026"));
        let text = run_ocr(&bytes).expect("ocr").expect("text").to_uppercase();
        assert!(text.contains("ECHOCLIP"), "{text:?}");
        assert!(text.contains("2026"), "{text:?}");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_ocr_returns_none_for_a_blank_image() {
        let blank = DynamicImage::ImageRgb8(RgbImage::from_pixel(200, 100, Rgb([255; 3])));
        assert_eq!(ocr_image(&blank).expect("ocr"), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_ocr_reads_the_bottom_of_a_tall_image() {
        let text = test_image::text("ECHOCLIP 2026").to_rgb8();
        let mut tall = RgbImage::from_pixel(text.width(), 12_000, Rgb([255; 3]));
        imageops::replace(&mut tall, &text, 0, i64::from(12_000 - text.height()));
        let found = ocr_image(&DynamicImage::ImageRgb8(tall))
            .expect("ocr")
            .expect("text");
        assert!(found.to_uppercase().contains("ECHOCLIP"), "{found:?}");
    }
}
