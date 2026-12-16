//! The rusdcord mark: a white speech bubble with a lightning bolt in it, on a
//! blurple-to-violet rounded square. Chat, made fast.
//!
//! It is drawn here from its shapes rather than loaded from a file, so the
//! window icon, the tray icon and the login screen need no image decoder and
//! stay sharp at any size. `assets/rusdcord.svg` is the same drawing for the
//! desktop file and the packages; keep the two in step.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// All shapes are laid out on a 256 by 256 square.
const UNIT: f32 = 256.0;
/// The background's top-left and bottom-right colours.
const FROM: [f32; 3] = [0x58 as f32, 0x65 as f32, 0xf2 as f32];
const TO: [f32; 3] = [0x8b as f32, 0x5c as f32, 0xf6 as f32];
/// The bolt is the background's darker blurple, so it reads as cut out.
const BOLT: [f32; 3] = [0x40 as f32, 0x47 as f32, 0xc8 as f32];
const BOLT_POINTS: [(f32, f32); 6] = [(146.0, 72.0), (96.0, 126.0), (124.0, 126.0), (110.0, 164.0), (162.0, 106.0), (133.0, 106.0)];
const TAIL_POINTS: [(f32, f32); 3] = [(78.0, 150.0), (66.0, 204.0), (124.0, 166.0)];

/// The mark as straight RGBA, `size` pixels per side. Cached, since the
/// window, the tray and the login screen ask for the same few sizes.
pub fn rgba(size: u32) -> Vec<u8> {
    static CACHE: OnceLock<Mutex<HashMap<u32, Vec<u8>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    cache.lock().unwrap_or_else(|e| e.into_inner()).entry(size).or_insert_with(|| paint(size)).clone()
}

/// What colour (and how much of it) covers one point of the 256 square.
fn sample(x: f32, y: f32) -> Option<[f32; 3]> {
    if !rounded_rect(x, y, (0.0, 0.0, UNIT, UNIT), 72.0) {
        return None;
    }
    if inside(x, y, &BOLT_POINTS) {
        return Some(BOLT);
    }
    if rounded_rect(x, y, (44.0, 56.0, 212.0, 176.0), 48.0) || inside(x, y, &TAIL_POINTS) {
        return Some([255.0; 3]);
    }
    let t = ((x + y) / (2.0 * UNIT)).clamp(0.0, 1.0);
    Some([0, 1, 2].map(|i| FROM[i] + (TO[i] - FROM[i]) * t))
}

/// Four by four samples per pixel smooth the edges well enough for an icon,
/// with no distance maths per shape.
fn paint(size: u32) -> Vec<u8> {
    const N: u32 = 4;
    let step = UNIT / size as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut rgb, mut hits) = ([0.0f32; 3], 0u32);
            for sy in 0..N {
                for sx in 0..N {
                    let x = (px as f32 + (sx as f32 + 0.5) / N as f32) * step;
                    let y = (py as f32 + (sy as f32 + 0.5) / N as f32) * step;
                    if let Some(c) = sample(x, y) {
                        rgb.iter_mut().zip(c).for_each(|(a, b)| *a += b);
                        hits += 1;
                    }
                }
            }
            if hits == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let [r, g, b] = rgb.map(|v| (v / hits as f32).round() as u8);
                out.extend_from_slice(&[r, g, b, (hits * 255 / (N * N)) as u8]);
            }
        }
    }
    out
}

fn rounded_rect(x: f32, y: f32, (x0, y0, x1, y1): (f32, f32, f32, f32), r: f32) -> bool {
    let cx = x.clamp(x0 + r, x1 - r);
    let cy = y.clamp(y0 + r, y1 - r);
    x >= x0 && x <= x1 && y >= y0 && y <= y1 && (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

/// Even-odd point-in-polygon test.
fn inside(x: f32, y: f32, poly: &[(f32, f32)]) -> bool {
    let mut odd = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let ((xi, yi), (xj, yj)) = (poly[i], poly[j]);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            odd = !odd;
        }
        j = i;
    }
    odd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_are_clear_and_middle_is_drawn() {
        let px = |img: &[u8], s: u32, x: u32, y: u32| img[((y * s + x) * 4) as usize..][..4].to_vec();
        let img = rgba(64);
        assert_eq!(img.len(), 64 * 64 * 4);
        assert_eq!(px(&img, 64, 0, 0)[3], 0, "the rounded corner is see-through");
        assert_eq!(px(&img, 64, 32, 32)[3], 255);
        // The bubble is white just right of the bolt.
        assert_eq!(px(&img, 64, 46, 22), vec![255, 255, 255, 255]);
    }

    /// Writes the mark as PNGs for the packages: `cargo test -- --ignored write_pngs`.
    #[test]
    #[ignore]
    fn write_pngs() {
        for s in [16, 32, 48, 64, 128, 256, 512] {
            let img = image::RgbaImage::from_raw(s, s, rgba(s)).unwrap();
            img.save(format!("{}/target/rusdcord-{s}.png", env!("CARGO_MANIFEST_DIR"))).unwrap();
        }
    }
}
