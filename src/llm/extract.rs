//! Reading files: text out of documents, images into a form every vision API
//! accepts. Errors are phrased to be shown to the user and the model, as in
//! "Luna can't read this file: {error}".

use super::attachments::InlineImage;
use super::file_utils::FileType;
use super::mime;
use base64::Engine;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Mutex;

/// Longest side of an image sent to a model; larger ones are scaled down by
/// the providers anyway, or rejected.
const MAX_IMAGE_SIDE: u32 = 2048;
/// Images up to this size are sent untouched.
const MAX_UNTOUCHED_BYTES: usize = 1024 * 1024;
/// Prepared images kept in memory: the history is re-sent on every turn.
const IMAGE_CACHE_ENTRIES: usize = 16;

/// Text of a document or text file.
pub fn text(path: &Path) -> Result<String, String> {
    let ext = path.extension().and_then(std::ffi::OsStr::to_str).unwrap_or("").to_ascii_lowercase();
    let read = || std::fs::read(path).map_err(|_| "the file is missing on the server".to_string());
    let text = match FileType::from_extension(&ext) {
        FileType::Image => return Err("it is an image".into()),
        FileType::Document if ext == "pdf" => {
            let bytes = read()?;
            // The parser can panic on malformed files.
            match std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem(&bytes)) {
                Ok(Ok(text)) if text.chars().any(char::is_alphanumeric) => text,
                Ok(Ok(_)) => {
                    return Err("this PDF contains no text, it is probably a scan. Attach the pages as images instead".into());
                }
                Ok(Err(e)) => {
                    tracing::warn!(path = %path.display(), error = %e, "PDF extraction failed");
                    return Err("this PDF is damaged or password-protected".into());
                }
                Err(_) => return Err("this PDF could not be processed".into()),
            }
        }
        FileType::Document => {
            let path = path.to_path_buf();
            let converted = std::panic::catch_unwind(move || {
                markdownify::MarkdownifyInput::from_path(&path).and_then(|input| input.convert())
            });
            match converted {
                Ok(Ok(text)) => text,
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "Document conversion failed");
                    return Err(format!("this .{ext} document could not be converted to text"));
                }
                Err(_) => return Err(format!("this .{ext} document could not be processed")),
            }
        }
        FileType::Text | FileType::Unsupported => mime::decode_text(&read()?),
    };
    if text.trim().is_empty() {
        return Err("the file contains no text".into());
    }
    Ok(text)
}

/// The image at `path`, converted and scaled down when needed.
pub fn image(path: &Path) -> Result<InlineImage, String> {
    static CACHE: Mutex<VecDeque<(std::path::PathBuf, InlineImage)>> = Mutex::new(VecDeque::new());
    let cache = || CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, hit)) = cache().iter().find(|(p, _)| p == path) {
        return Ok(hit.clone());
    }
    let bytes = std::fs::read(path).map_err(|_| "the file is missing on the server".to_string())?;
    let prepared = prepare_image(&bytes)?;
    let mut cache = cache();
    if cache.len() >= IMAGE_CACHE_ENTRIES {
        cache.pop_front();
    }
    cache.push_back((path.to_path_buf(), prepared.clone()));
    Ok(prepared)
}

fn prepare_image(bytes: &[u8]) -> Result<InlineImage, String> {
    use image::{DynamicImage, ImageDecoder, ImageReader};
    let encode = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let reader = || ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok();

    // Formats all providers accept.
    let accepted = mime::sniff(bytes).map(|s| s.mime).filter(|m| {
        matches!(*m, "image/png" | "image/jpeg" | "image/gif" | "image/webp")
    });
    if let Some(mime) = accepted
        && bytes.len() <= MAX_UNTOUCHED_BYTES
        && reader().and_then(|r| r.into_dimensions().ok()).is_none_or(|(w, h)| w.max(h) <= MAX_IMAGE_SIDE)
    {
        return Ok(InlineImage { mime: mime.into(), data: encode(bytes) });
    }

    let failed = "the image is damaged or in an unsupported format".to_string();
    let mut decoder = reader().and_then(|r| r.into_decoder().ok()).ok_or_else(|| failed.clone())?;
    // Phone photos store their rotation separately; it is lost on conversion.
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).map_err(|_| failed.clone())?;
    if let Some(orientation) = orientation {
        img.apply_orientation(orientation);
    }
    if img.width().max(img.height()) > MAX_IMAGE_SIDE {
        img = img.resize(MAX_IMAGE_SIDE, MAX_IMAGE_SIDE, image::imageops::FilterType::Triangle);
    }
    // JPEG has no transparency: put it on white rather than black.
    let rgba = img.to_rgba8();
    let rgb = image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let on_white = |c: u8| ((u32::from(c) * u32::from(a) + 255 * (255 - u32::from(a))) / 255) as u8;
        image::Rgb([on_white(r), on_white(g), on_white(b)])
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85).encode_image(&rgb).map_err(|_| failed)?;
    Ok(InlineImage { mime: "image/jpeg".into(), data: encode(&out) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pdf(content: &str) -> Vec<u8> {
        let objects = [
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(),
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 300]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>".to_string(),
            format!("<</Length {}>>stream\n{content}\nendstream", content.len()),
            "<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>".to_string(),
        ];
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(out.len());
            out += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
        }
        let xref = out.len();
        out += "xref\n0 6\n0000000000 65535 f \n";
        for o in offsets {
            out += &format!("{o:010} 00000 n \n");
        }
        out += &format!("trailer<</Size 6/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF");
        out.into_bytes()
    }

    fn with_file<T>(name: &str, bytes: &[u8], f: impl FnOnce(&Path) -> T) -> T {
        let dir = std::env::temp_dir().join(format!("luna_extract_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let out = f(&path);
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    #[test]
    fn pdf_text_is_read_and_scans_are_reported() {
        let ok = with_file("a.pdf", &pdf("BT /F1 12 Tf 20 200 Td (Hello invoice) Tj ET"), text).unwrap();
        assert!(ok.contains("Hello invoice") && !ok.contains("%PDF"), "{ok}");
        assert!(with_file("s.pdf", &pdf("0 0 100 100 re f"), text).unwrap_err().contains("scan"));
        assert!(with_file("b.pdf", b"%PDF-1.4 garbage", text).is_err());
    }

    #[test]
    fn text_in_old_encodings_is_read() {
        // "Zażółć" in windows-1250 and in UTF-16.
        let cp1250 = b"To jest zwyk\xb3y tekst. Za\xbf\xf3\xb3\xe6 g\xea\x9cl\xb9 ja\x9f\xf1, dzi\xeakuj\xea.";
        assert!(with_file("a.txt", cp1250, text).unwrap().contains("Zażółć gęślą jaźń"));
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("Zażółć".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(with_file("b.txt", &utf16, text).unwrap(), "Zażółć");
        assert!(with_file("c.txt", b"  \n", text).is_err());
    }

    #[test]
    fn large_and_unusual_images_are_converted() {
        let png = |w, h| {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(w, h, image::Rgba([0, 0, 0, 0])).write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        };
        let small = prepare_image(&png(8, 8)).unwrap();
        assert_eq!(small.mime, "image/png");
        let big = prepare_image(&png(3000, 30)).unwrap();
        assert_eq!(big.mime, "image/jpeg");
        let bytes = base64::engine::general_purpose::STANDARD.decode(&big.data).unwrap();
        let img = image::load_from_memory(&bytes).unwrap();
        assert_eq!((img.width(), img.height()), (2048, 20));
        assert!(img.to_rgb8().get_pixel(5, 5).0[0] > 250, "transparent becomes white");

        let mut bmp = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 4).write_to(&mut bmp, image::ImageFormat::Bmp).unwrap();
        assert_eq!(prepare_image(&bmp.into_inner()).unwrap().mime, "image/jpeg");
        assert!(prepare_image(b"BMnot an image").is_err());
    }
}
