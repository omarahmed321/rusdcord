//! Animated profile pictures and avatar decorations (animated WebP, GIF and
//! APNG), decoded once into small frames that are shown by time.
//!
//! Memory and CPU stay low: frames are cut to the size they're drawn at,
//! played at 30 fps at most, and long animations are thinned to
//! `MAX_FRAMES` frames by merging neighbours.

use iced_core::image::Handle;
use image::{AnimationDecoder, ImageFormat, RgbaImage};
use std::io::Cursor;

/// Shortest time a frame stays up: a 30 fps cap.
const MIN_FRAME_MS: u32 = 33;
/// The most frames kept per animation (about 1 MB for a 64 px picture).
const MAX_FRAMES: usize = 60;
/// Stop reading a file with more frames than this.
const MAX_SOURCE_FRAMES: usize = 1500;

/// How each frame is cut.
#[derive(Debug, Clone, Copy)]
pub enum Shape {
    /// A round profile picture of this side.
    Face(u32),
    /// Fitted inside this box, keeping its shape.
    Fit(u32, u32),
}

pub struct Anim {
    frames: Vec<Handle>,
    /// When each frame ends, in ms from the start of the loop.
    ends: Vec<u32>,
    pub bytes: usize,
}

impl std::fmt::Debug for Anim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Anim({} frames, {} ms)", self.frames.len(), self.ends.last().copied().unwrap_or(0))
    }
}

impl Anim {
    /// The frame to show `ms` milliseconds after the clock started.
    pub fn frame(&self, ms: u64) -> &Handle {
        let total = self.ends.last().copied().unwrap_or(1).max(1);
        let t = (ms % total as u64) as u32;
        let i = self.ends.partition_point(|&e| e <= t);
        &self.frames[i.min(self.frames.len() - 1)]
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.frames.len()
    }
}

struct Kept {
    img: RgbaImage,
    ms: u32,
}

/// Decodes an animated picture. A file with a single frame is an error,
/// because the still picture already covers it.
pub fn decode(bytes: &[u8], shape: Shape) -> Result<Anim, String> {
    let err = |e: image::ImageError| e.to_string();
    let format = image::guess_format(bytes).map_err(err)?;
    let frames: image::Frames<'_> = match format {
        ImageFormat::Gif => image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).map_err(err)?.into_frames(),
        ImageFormat::WebP => {
            let d = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).map_err(err)?;
            if !d.has_animation() {
                return Err("not animated".into());
            }
            d.into_frames()
        }
        ImageFormat::Png => {
            let d = image::codecs::png::PngDecoder::new(Cursor::new(bytes)).map_err(err)?;
            if !d.is_apng().map_err(err)? {
                return Err("not animated".into());
            }
            d.apng().map_err(err)?.into_frames()
        }
        _ => return Err("not an animation format".into()),
    };
    let mut kept: Vec<Kept> = Vec::new();
    for (n, f) in frames.enumerate() {
        if n >= MAX_SOURCE_FRAMES {
            break;
        }
        let f = f.map_err(err)?;
        let (num, den) = f.delay().numer_denom_ms();
        let ms = num.checked_div(den).unwrap_or(100);
        // Like browsers: a 0 or 10 ms delay means "as fast as you like",
        // which they slow to 100 ms.
        let ms = if ms <= 10 { 100 } else { ms };
        // A frame shown for less than the cap is folded into the one before.
        if let Some(last) = kept.last_mut()
            && last.ms < MIN_FRAME_MS
        {
            last.ms += ms;
            continue;
        }
        kept.push(Kept { img: cut(f.into_buffer(), shape), ms });
    }
    if kept.len() < 2 {
        return Err("not animated".into());
    }
    // Thin long animations by merging runs of neighbours.
    if kept.len() > MAX_FRAMES {
        let k = kept.len().div_ceil(MAX_FRAMES);
        let mut thin = Vec::with_capacity(MAX_FRAMES);
        let mut it = kept.into_iter();
        while let Some(mut first) = it.next() {
            for other in it.by_ref().take(k - 1) {
                first.ms += other.ms;
            }
            thin.push(first);
        }
        kept = thin;
    }
    let mut ends = Vec::with_capacity(kept.len());
    let mut frames = Vec::with_capacity(kept.len());
    let (mut t, mut bytes) = (0u32, 0usize);
    for k in kept {
        t += k.ms;
        ends.push(t);
        let (w, h) = k.img.dimensions();
        bytes += (w * h * 4) as usize;
        frames.push(Handle::from_rgba(w, h, k.img.into_raw()));
    }
    Ok(Anim { frames, ends, bytes })
}

fn cut(img: RgbaImage, shape: Shape) -> RgbaImage {
    use image::imageops::{self, FilterType};
    match shape {
        Shape::Face(side) => {
            let (w, h) = img.dimensions();
            let s = w.min(h);
            let sq = imageops::crop_imm(&img, (w - s) / 2, (h - s) / 2, s, s).to_image();
            let mut out = if s == side { sq } else { imageops::resize(&sq, side, side, FilterType::Triangle) };
            crate::net::round_mask(&mut out);
            out
        }
        Shape::Fit(mw, mh) => {
            let (w, h) = img.dimensions();
            if w <= mw && h <= mh {
                return img;
            }
            let scale = (mw as f32 / w as f32).min(mh as f32 / h as f32);
            let (nw, nh) = (((w as f32 * scale).round() as u32).max(1), ((h as f32 * scale).round() as u32).max(1));
            imageops::resize(&img, nw, nh, FilterType::Triangle)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gif(frames: usize, delay_cs: u16) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
            for i in 0..frames {
                let img = RgbaImage::from_pixel(8, 8, image::Rgba([i as u8, 0, 0, 255]));
                let f = image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(delay_cs as u32 * 10, 1));
                enc.encode_frame(f).unwrap();
            }
        }
        out
    }

    #[test]
    fn plays_frames_by_time() {
        let a = decode(&gif(4, 10), Shape::Fit(8, 8)).unwrap();
        assert_eq!(a.len(), 4);
        // 100 ms per frame, 400 ms loop.
        let first = a.frame(0).id();
        assert_eq!(a.frame(50).id(), first);
        assert_ne!(a.frame(150).id(), first);
        assert_eq!(a.frame(400).id(), first);
    }

    #[test]
    fn fast_frames_are_merged_to_the_cap() {
        // 20 ms frames: every other one is folded in, about 30 fps.
        let a = decode(&gif(10, 2), Shape::Fit(8, 8)).unwrap();
        assert_eq!(a.len(), 5);
    }

    #[test]
    fn long_animations_are_thinned() {
        let a = decode(&gif(200, 5), Shape::Face(16)).unwrap();
        assert!(a.len() <= MAX_FRAMES);
        assert_eq!(a.bytes, a.len() * 16 * 16 * 4);
        // The loop keeps its length: 200 frames of 50 ms.
        assert_eq!(*a.ends.last().unwrap(), 10_000);
    }

    #[test]
    fn reads_animated_webp_and_apng() {
        // The test server's files: a 24-frame WebP avatar and a 30-frame APNG decoration.
        let a = decode(include_bytes!("../../../tools/anim_avatar.webp"), Shape::Face(64)).unwrap();
        assert_eq!(a.len(), 24);
        assert_eq!(*a.ends.last().unwrap(), 24 * 50);
        let d = decode(include_bytes!("../../../tools/deco_anim.png"), Shape::Fit(96, 96)).unwrap();
        assert_eq!(d.len(), 30);
        // A plain PNG is not an animation.
        assert!(decode(include_bytes!("../../../tools/deco.png"), Shape::Fit(96, 96)).is_err());
    }

    #[test]
    fn a_still_picture_is_not_an_animation() {
        assert!(decode(&gif(1, 10), Shape::Fit(8, 8)).is_err());
    }
}
