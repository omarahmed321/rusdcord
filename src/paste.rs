//! Reading a copied picture from the clipboard so it can be sent like in
//! Discord: copy an image anywhere, press Ctrl+V in the message box.

use std::sync::Arc;

use image::{ImageEncoder, RgbaImage};

/// Discord's upload limit without Nitro.
pub const MAX_UPLOAD: usize = 10 * 1024 * 1024;

#[derive(Clone)]
pub struct Pasted {
    pub bytes: Arc<Vec<u8>>,
    pub filename: &'static str,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
    pub thumb: iced::widget::image::Handle,
}

impl std::fmt::Debug for Pasted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pasted({}, {}x{}, {} bytes)", self.filename, self.width, self.height, self.bytes.len())
    }
}

/// The picture on the clipboard, if there is one. Ok(None) means the
/// clipboard holds something else (usually text, which the box pastes itself).
pub fn read() -> Result<Option<Pasted>, String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    // Any failure here means "no picture" (X11 reports text as a type error);
    // the text box handles text pastes on its own.
    let Ok(img) = cb.get_image() else {
        return Ok(None);
    };
    let (w, h) = (img.width as u32, img.height as u32);
    let rgba = RgbaImage::from_raw(w, h, img.bytes.into_owned()).ok_or("the copied picture is damaged")?;
    drop(cb);
    encode(rgba).map(Some)
}

/// PNG like Discord's client; a JPEG instead when the PNG would be over the
/// upload limit (big photos and screenshots of photos).
pub fn encode(rgba: RgbaImage) -> Result<Pasted, String> {
    let (w, h) = rgba.dimensions();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(
        &mut png,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::Adaptive,
    )
    .write_image(rgba.as_raw(), w, h, image::ExtendedColorType::Rgba8)
    .map_err(|e| e.to_string())?;
    let (bytes, filename, mime) = if png.len() <= MAX_UPLOAD {
        (png, "image.png", "image/png")
    } else {
        drop(png);
        let rgb = image::DynamicImage::ImageRgba8(rgba.clone()).into_rgb8();
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 88)
            .write_image(rgb.as_raw(), w, h, image::ExtendedColorType::Rgb8)
            .map_err(|e| e.to_string())?;
        if jpg.len() > MAX_UPLOAD {
            return Err("The picture is over Discord's 10 MB limit.".into());
        }
        (jpg, "image.jpg", "image/jpeg")
    };
    let scale = (240.0 / w as f32).min(96.0 / h as f32).min(1.0);
    let thumb = image::imageops::thumbnail(&rgba, ((w as f32 * scale) as u32).max(1), ((h as f32 * scale) as u32).max(1));
    let (tw, th) = thumb.dimensions();
    Ok(Pasted {
        bytes: Arc::new(bytes),
        filename,
        mime,
        width: w,
        height: h,
        thumb: iced::widget::image::Handle::from_rgba(tw, th, thumb.into_raw()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_picture_becomes_png() {
        let img = RgbaImage::from_pixel(300, 200, image::Rgba([10, 200, 30, 255]));
        let p = encode(img).unwrap();
        assert_eq!(p.mime, "image/png");
        assert_eq!((p.width, p.height), (300, 200));
        assert!(p.bytes.starts_with(b"\x89PNG"));
        let back = image::load_from_memory(&p.bytes).unwrap();
        assert_eq!(back.width(), 300);
    }
}
