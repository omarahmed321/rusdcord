//! The sign-in screen's background, painted once in code: soft coloured
//! glows over a deep blue, a few light waves and faint stars. Made only while
//! the sign-in screen is up and dropped after login, so it costs no memory
//! during normal use.

/// Painted at this size and stretched to fill the window.
pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 800;

struct Glow {
    x: f32,
    y: f32,
    r: f32,
    color: [f32; 3],
    strength: f32,
}

fn rgb(c: u32) -> [f32; 3] {
    [((c >> 16) & 0xff) as f32, ((c >> 8) & 0xff) as f32, (c & 0xff) as f32]
}

/// Cheap integer hash for stars and dithering, so the picture is the same every time.
fn hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

/// RGBA pixels, `alpha` applied to the whole picture (below 1 for a see-through window).
pub fn paint(alpha: f32) -> Vec<u8> {
    let (w, h) = (WIDTH as usize, HEIGHT as usize);
    let glows = [
        Glow { x: 0.16, y: 0.22, r: 0.62, color: rgb(0x5865f2), strength: 0.85 },
        Glow { x: 0.88, y: 0.86, r: 0.58, color: rgb(0xeb459f), strength: 0.55 },
        Glow { x: 0.92, y: 0.12, r: 0.38, color: rgb(0x1fb6c9), strength: 0.45 },
        Glow { x: 0.42, y: 0.98, r: 0.42, color: rgb(0x7b3fe4), strength: 0.5 },
    ];
    let top = rgb(0x0d0f2b);
    let bottom = rgb(0x1a1036);
    let aspect = w as f32 / h as f32;
    let a = (alpha.clamp(0.0, 1.0) * 255.0) as u8;
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let fy = y as f32 / h as f32;
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let t = (fy * 0.8 + fx * 0.2).clamp(0.0, 1.0);
            let mut c = [0.0f32; 3];
            for (i, ch) in c.iter_mut().enumerate() {
                *ch = top[i] + (bottom[i] - top[i]) * t;
            }
            for g in &glows {
                let dx = (fx - g.x) * aspect;
                let dy = fy - g.y;
                let d = (dx * dx + dy * dy).sqrt() / (g.r * aspect.sqrt());
                if d < 1.0 {
                    let k = (1.0 - d) * (1.0 - d) * g.strength;
                    for (i, ch) in c.iter_mut().enumerate() {
                        *ch += (g.color[i] - *ch) * k;
                    }
                }
            }
            // Two thin light waves across the screen.
            for (amp, base, freq, phase, s) in [(0.06f32, 0.62f32, 5.0f32, 0.3f32, 0.10f32), (0.05, 0.70, 3.6, 1.7, 0.07)] {
                let wave = base + amp * (fx * freq + phase).sin();
                let dist = ((fy - wave) * h as f32).abs();
                if dist < 2.0 {
                    let k = (1.0 - dist / 2.0) * s;
                    for ch in c.iter_mut() {
                        *ch += (255.0 - *ch) * k;
                    }
                }
            }
            let n = hash((y * w + x) as u32);
            // Faint stars in the upper part.
            if n.is_multiple_of(1900) && fy < 0.75 {
                let k = 0.25 + (n >> 20) as f32 / 4096.0 * 0.45;
                for ch in c.iter_mut() {
                    *ch += (255.0 - *ch) * k;
                }
            }
            // Dither so the smooth gradients don't show bands.
            let dither = ((n >> 8) & 3) as f32 - 1.5;
            let p = (y * w + x) * 4;
            out[p] = (c[0] + dither).clamp(0.0, 255.0) as u8;
            out[p + 1] = (c[1] + dither).clamp(0.0, 255.0) as u8;
            out[p + 2] = (c[2] + dither).clamp(0.0, 255.0) as u8;
            out[p + 3] = a;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn paints_the_whole_picture() {
        let px = super::paint(1.0);
        assert_eq!(px.len(), (super::WIDTH * super::HEIGHT * 4) as usize);
        assert!(px.chunks(4).all(|p| p[3] == 255));
        // The top-left glow is blue-ish, brighter than the dark base.
        let p = ((super::HEIGHT as usize / 5) * super::WIDTH as usize + super::WIDTH as usize / 6) * 4;
        assert!(px[p + 2] > 120);
    }
}
