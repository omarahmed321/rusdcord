//! The few icons the voice controls need, painted once at start from simple
//! shapes (no icon font or SVG renderer to carry). Each is drawn at twice the
//! size it's shown at, so it stays sharp on HiDPI screens too.

use std::collections::HashMap;
use std::sync::OnceLock;

use iced::widget::image::Handle;

/// Pixels per side of each painted icon.
const SIZE: u32 = 40;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Icon {
    Mic,
    MicOff,
    Headphones,
    HeadphonesOff,
    /// A phone handset: start a call, or (on red) hang up.
    Phone,
    Speaker,
    Screen,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Tint {
    Light,
    Muted,
    Red,
}

impl Tint {
    fn rgb(self) -> [u8; 3] {
        match self {
            Tint::Light => [0xdb, 0xde, 0xe1],
            Tint::Muted => [0x94, 0x9b, 0xa4],
            Tint::Red => [0xf2, 0x3f, 0x43],
        }
    }
}

pub fn get(icon: Icon, tint: Tint) -> Handle {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<(Icon, Tint), Handle>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
    c.entry((icon, tint)).or_insert_with(|| Handle::from_rgba(SIZE, SIZE, paint(icon, tint))).clone()
}

/// Distance from p to the segment a-b.
fn seg(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (px, py) = (p.0 - a.0, p.1 - a.1);
    let (bx, by) = (b.0 - a.0, b.1 - a.1);
    let t = ((px * bx + py * by) / (bx * bx + by * by).max(1e-6)).clamp(0.0, 1.0);
    ((px - bx * t).powi(2) + (py - by * t).powi(2)).sqrt()
}

/// Coverage of a shape at signed distance d (negative inside), anti-aliased.
fn cover(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

/// A thick line with round ends.
fn line(p: (f32, f32), a: (f32, f32), b: (f32, f32), r: f32) -> f32 {
    cover(seg(p, a, b) - r)
}

/// A ring of radius r and half-thickness w, kept only where `keep` says.
fn ring(p: (f32, f32), c: (f32, f32), r: f32, w: f32, keep: impl Fn(f32, f32) -> bool) -> f32 {
    let (dx, dy) = (p.0 - c.0, p.1 - c.1);
    if !keep(dx, dy) {
        return 0.0;
    }
    cover(((dx * dx + dy * dy).sqrt() - r).abs() - w)
}

fn shape(icon: Icon, p: (f32, f32)) -> f32 {
    let mic = |p| {
        line(p, (20.0, 9.5), (20.0, 19.0), 5.5)
            .max(ring(p, (20.0, 19.0), 10.0, 1.4, |_, dy| dy >= 0.0))
            .max(line(p, (20.0, 29.0), (20.0, 33.0), 1.4))
            .max(line(p, (14.5, 33.5), (25.5, 33.5), 1.4))
    };
    let phones = |p| {
        ring(p, (20.0, 22.0), 12.5, 1.5, |_, dy| dy <= 0.0)
            .max(line(p, (9.5, 23.0), (9.5, 30.0), 3.2))
            .max(line(p, (30.5, 23.0), (30.5, 30.0), 3.2))
    };
    // A slash through the icon, with a gap cut on each side so it reads clearly.
    let slashed = |base: f32, p| {
        let d = seg(p, (8.0, 8.0), (32.0, 32.0));
        (base * (1.0 - cover(d - 3.8))).max(cover(d - 1.6))
    };
    match icon {
        Icon::Mic => mic(p),
        Icon::MicOff => slashed(mic(p), p),
        Icon::Headphones => phones(p),
        Icon::HeadphonesOff => slashed(phones(p), p),
        Icon::Phone => {
            ring(p, (20.0, 27.0), 12.0, 2.6, |_, dy| dy <= -3.0)
                .max(line(p, (9.0, 21.5), (9.5, 27.5), 3.6))
                .max(line(p, (31.0, 21.5), (30.5, 27.5), 3.6))
        }
        Icon::Screen => {
            // A monitor outline on a small stand.
            let (x, y) = p;
            let edge = ((x - 20.0).abs() - 13.0).max((y - 18.0).abs() - 9.0);
            cover(edge.abs() - 1.3).max(line(p, (20.0, 27.5), (20.0, 31.0), 1.3)).max(line(p, (14.0, 32.0), (26.0, 32.0), 1.4))
        }
        Icon::Speaker => {
            let body = line(p, (10.0, 17.0), (10.0, 23.0), 3.0);
            // The cone: a triangle from the body out to the right.
            let cone = {
                let (x, y) = p;
                let half = 3.0 + (x - 12.0) * 0.75;
                if (12.0..=21.0).contains(&x) { cover((y - 20.0).abs() - half) } else { 0.0 }
            };
            body.max(cone)
                .max(ring(p, (21.0, 20.0), 5.5, 1.3, |dx, dy| dx > 0.0 && dy.abs() < dx * 1.3))
                .max(ring(p, (21.0, 20.0), 10.5, 1.3, |dx, dy| dx > 0.0 && dy.abs() < dx * 1.3))
        }
    }
}

fn paint(icon: Icon, tint: Tint) -> Vec<u8> {
    let [r, g, b] = tint.rgb();
    let mut px = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    let k = 40.0 / SIZE as f32;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let p = ((x as f32 + 0.5) * k, (y as f32 + 0.5) * k);
            let a = (shape(icon, p).clamp(0.0, 1.0) * 255.0).round() as u8;
            px.extend_from_slice(&[r, g, b, a]);
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_have_ink() {
        for icon in [Icon::Mic, Icon::MicOff, Icon::Headphones, Icon::HeadphonesOff, Icon::Phone, Icon::Speaker, Icon::Screen] {
            let px = paint(icon, Tint::Light);
            let ink = px.chunks(4).filter(|p| p[3] > 128).count();
            assert!(ink > 60 && ink < (SIZE * SIZE / 2) as usize, "{icon:?}: {ink}");
        }
    }
}
