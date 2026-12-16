//! The app's icons, painted on first use from simple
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
    /// A phone handset lying flat: hang up.
    Phone,
    /// A phone handset held up: start, join or answer a call.
    Call,
    /// Two sheets: copy text.
    Copy,
    /// Two chain links: copy a message's link.
    Link,
    Speaker,
    Screen,
    Gear,
    Plus,
    Close,
    CameraOff,
    /// A page with a folded corner: upload a file.
    File,
    Play,
    Pause,
    /// A compass: Discord's sign for Quests.
    Compass,
    /// Speech bubbles: direct messages.
    Chat,
    /// A hooked arrow pointing back: reply.
    Reply,
    Pencil,
    Trash,
    /// A smiling face: add a reaction.
    Smile,
    /// Two heads: friends, and the member list toggle.
    People,
    /// A push pin: pinned messages.
    Pin,
    /// An open tray: the mentions inbox.
    Inbox,
    /// A paper plane: send.
    Send,
    /// A closed folder with a tab: an open server folder's header.
    Folder,
    /// The reply arrow turned the other way: forward a message.
    Forward,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Tint {
    Light,
    Muted,
    Red,
    /// Dark grey, for an icon on a light button.
    Dark,
    /// Any colour, such as a server folder's own.
    Rgb(u8, u8, u8),
}

impl Tint {
    fn rgb(self) -> [u8; 3] {
        match self {
            Tint::Light => [0xdb, 0xde, 0xe1],
            Tint::Muted => [0x94, 0x9b, 0xa4],
            Tint::Red => [0xf2, 0x3f, 0x43],
            Tint::Dark => [0x31, 0x33, 0x38],
            Tint::Rgb(r, g, b) => [r, g, b],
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
        ring(p, (20.0, 22.0), 12.5, 1.5, |_, dy| dy <= 0.0).max(line(p, (9.5, 23.0), (9.5, 30.0), 3.2)).max(line(
            p,
            (30.5, 23.0),
            (30.5, 30.0),
            3.2,
        ))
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
        Icon::Phone => ring(p, (20.0, 27.0), 12.0, 2.6, |_, dy| dy <= -3.0).max(line(p, (9.0, 21.5), (9.5, 27.5), 3.6)).max(line(
            p,
            (31.0, 21.5),
            (30.5, 27.5),
            3.6,
        )),
        // A tilted handset: a curved grip between the ear and mouth pieces.
        Icon::Call => ring(p, (29.0, 11.0), 16.0, 2.6, |dx, dy| dx <= 0.0 && dy >= 0.0)
            .max(line(p, (11.0, 8.5), (14.0, 15.5), 3.8))
            .max(line(p, (24.5, 26.0), (31.5, 29.0), 3.8)),
        Icon::Screen => {
            // A monitor outline on a small stand.
            let (x, y) = p;
            let edge = ((x - 20.0).abs() - 13.0).max((y - 18.0).abs() - 9.0);
            cover(edge.abs() - 1.3).max(line(p, (20.0, 27.5), (20.0, 31.0), 1.3)).max(line(p, (14.0, 32.0), (26.0, 32.0), 1.4))
        }
        Icon::Gear => {
            let (dx, dy) = (p.0 - 20.0, p.1 - 20.0);
            let r = (dx * dx + dy * dy).sqrt();
            let a = dy.atan2(dx);
            // Eight teeth: the outer edge steps out where cos(8a) is high.
            let tooth = if (a * 8.0).cos() > 0.25 { 15.0 } else { 11.5 };
            cover(r - tooth).min(cover(4.5 - r))
        }
        Icon::Plus => line(p, (20.0, 10.0), (20.0, 30.0), 2.2).max(line(p, (10.0, 20.0), (30.0, 20.0), 2.2)),
        Icon::Close => line(p, (12.0, 12.0), (28.0, 28.0), 2.0).max(line(p, (28.0, 12.0), (12.0, 28.0), 2.0)),
        Icon::CameraOff => slashed(camera(p), p),
        Icon::File => {
            let (x, y) = p;
            let body = ((x - 19.0).abs() - 9.0).max((y - 20.0).abs() - 12.0);
            // The folded corner: cut off the top right and draw its fold.
            let corner = (x - 21.0) - (y - 8.0);
            let outline = cover(body.abs() - 1.3) * if corner > 0.0 { 0.0 } else { 1.0 };
            outline.max(line(p, (21.0, 8.0), (28.0, 15.0), 1.3)).max(line(p, (21.0, 8.0), (21.0, 15.0), 1.3)).max(line(
                p,
                (21.0, 15.0),
                (28.0, 15.0),
                1.3,
            ))
        }
        Icon::Play => {
            let (x, y) = p;
            let half = 10.8 * (30.0 - x) / 18.0;
            if (12.0..=30.0).contains(&x) { cover((y - 20.0).abs() - half) } else { 0.0 }
        }
        Icon::Pause => line(p, (15.0, 11.0), (15.0, 29.0), 3.0).max(line(p, (25.0, 11.0), (25.0, 29.0), 3.0)),
        Icon::Compass => {
            let (dx, dy) = (p.0 - 20.0, p.1 - 20.0);
            let ring = cover(((dx * dx + dy * dy).sqrt() - 13.0).abs() - 1.6);
            // A needle: a thin diamond from top right to bottom left.
            let (u, v) = ((dx + dy) * std::f32::consts::FRAC_1_SQRT_2, (dx - dy) * std::f32::consts::FRAC_1_SQRT_2);
            ring.max(cover(u.abs() * 2.2 + v.abs() * 0.55 - 5.0))
        }
        Icon::Chat => {
            let (x, y) = p;
            let bubble = cover((((x - 20.0) / 14.0).powi(2) + ((y - 18.0) / 10.0).powi(2)).sqrt() * 10.0 - 10.0);
            bubble.max(line(p, (12.0, 24.0), (9.0, 31.0), 2.5))
        }
        Icon::Reply => line(p, (10.0, 17.0), (16.0, 11.0), 1.6)
            .max(line(p, (10.0, 17.0), (16.0, 23.0), 1.6))
            .max(line(p, (11.0, 17.0), (23.0, 17.0), 1.6))
            .max(ring(p, (23.0, 25.0), 8.0, 1.6, |dx, dy| dx >= 0.0 && dy <= 0.0))
            .max(line(p, (31.0, 25.0), (31.0, 30.0), 1.6)),
        // Discord draws forward as reply's mirror image.
        Icon::Forward => shape(Icon::Reply, (SIZE as f32 - p.0, p.1)),
        Icon::Pencil => line(p, (13.0, 27.0), (27.0, 13.0), 3.4).max(line(p, (9.5, 30.5), (12.0, 28.0), 1.6)),
        Icon::Copy => {
            let sheet = |c: (f32, f32)| ((p.0 - c.0).abs() - 7.0).max((p.1 - c.1).abs() - 7.0);
            let front = sheet((17.0, 23.0));
            // The back sheet shows only where the front one leaves a gap.
            let back = if front < 2.6 { 0.0 } else { cover(sheet((23.0, 17.0)).abs() - 1.3) };
            cover(front.abs() - 1.3).max(back)
        }
        Icon::Link => {
            let link = |a, b| cover((seg(p, a, b) - 4.8).abs() - 1.4);
            link((10.0, 30.0), (15.0, 25.0)).max(link((25.0, 15.0), (30.0, 10.0))).max(line(p, (15.0, 25.0), (25.0, 15.0), 1.4))
        }
        Icon::Trash => {
            let (x, y) = p;
            let body = ((x - 20.0).abs() - 7.0).max((y - 23.0).abs() - 8.5);
            cover(body.abs() - 1.3)
                .max(line(p, (10.0, 12.5), (30.0, 12.5), 1.5))
                .max(line(p, (16.5, 9.0), (23.5, 9.0), 1.4))
                .max(line(p, (17.0, 18.0), (17.0, 27.5), 1.1))
                .max(line(p, (23.0, 18.0), (23.0, 27.5), 1.1))
        }
        Icon::Smile => {
            let (dx, dy) = (p.0 - 20.0, p.1 - 20.0);
            let face = cover(((dx * dx + dy * dy).sqrt() - 12.5).abs() - 1.5);
            let eye = |cx: f32| cover(((p.0 - cx).powi(2) + (p.1 - 16.5).powi(2)).sqrt() - 2.0);
            face.max(eye(15.5)).max(eye(24.5)).max(ring(p, (20.0, 20.0), 7.0, 1.4, |_, dy| dy > 2.5))
        }
        Icon::People => {
            let head = |cx: f32, cy: f32, r: f32| cover(((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt() - r);
            let shoulders = |cx: f32, w: f32| {
                let (dx, dy) = (p.0 - cx, p.1 - 33.0);
                if dy > 0.0 { 0.0 } else { cover((dx * dx + dy * dy * 1.6).sqrt() - w) }
            };
            head(16.0, 14.0, 5.0).max(shoulders(16.0, 10.0)).max(head(27.0, 16.0, 3.8)).max(shoulders(28.5, 7.0) * cover(14.0 - p.0 + 13.0))
        }
        Icon::Pin => {
            // A pin head, a collar and a needle, tilted like Discord's.
            let (u, v) = ((p.0 - 20.0 + p.1 - 20.0) * std::f32::consts::FRAC_1_SQRT_2, (p.0 - p.1) * std::f32::consts::FRAC_1_SQRT_2);
            let q = (20.0 + v, 20.0 + u);
            line(q, (20.0, 8.0), (20.0, 15.0), 4.0).max(line(q, (12.0, 18.0), (28.0, 18.0), 2.2)).max(line(
                q,
                (20.0, 19.0),
                (20.0, 32.0),
                1.2,
            ))
        }
        Icon::Inbox => {
            // A tray seen from the front: its outline, and the rim that dips
            // in the middle where letters go.
            let (x, y) = p;
            let tray = cover((((x - 20.0).abs() - 11.0).max((y - 21.0).abs() - 9.0)).abs() - 1.4);
            let rim = [(9.0, 22.0), (15.0, 22.0), (17.0, 26.0), (23.0, 26.0), (25.0, 22.0), (31.0, 22.0)];
            rim.windows(2).map(|w| line(p, w[0], w[1], 1.4)).fold(tray, f32::max)
        }
        Icon::Folder => {
            // A filled folder: the body, and the tab on its top left.
            let (x, y) = p;
            let body = cover(((x - 20.0).abs() - 12.0).max((y - 22.5).abs() - 8.5) - 1.0);
            let tab = cover(((x - 13.5).abs() - 5.5).max((y - 13.0).abs() - 2.5) - 1.0);
            body.max(tab)
        }
        Icon::Send => {
            // A paper plane pointing right, with a fold line.
            let (x, y) = p;
            let half = 11.0 * (31.0 - x) / 22.0;
            let wing = if (9.0..=31.0).contains(&x) { cover((y - 20.0).abs() - half) } else { 0.0 };
            let notch = if x < 16.0 { cover(1.6 - (y - 20.0).abs()) * cover(x - 9.0) } else { 0.0 };
            (wing - notch).max(0.0)
        }
        Icon::Speaker => {
            let body = line(p, (10.0, 17.0), (10.0, 23.0), 3.0);
            // The cone: a triangle from the body out to the right.
            let cone = {
                let (x, y) = p;
                let half = 3.0 + (x - 12.0) * 0.75;
                if (12.0..=21.0).contains(&x) { cover((y - 20.0).abs() - half) } else { 0.0 }
            };
            body.max(cone).max(ring(p, (21.0, 20.0), 5.5, 1.3, |dx, dy| dx > 0.0 && dy.abs() < dx * 1.3)).max(ring(
                p,
                (21.0, 20.0),
                10.5,
                1.3,
                |dx, dy| dx > 0.0 && dy.abs() < dx * 1.3,
            ))
        }
    }
}

fn camera(p: (f32, f32)) -> f32 {
    let (x, y) = p;
    let body = ((x - 16.0).abs() - 9.0).max((y - 20.0).abs() - 7.5);
    let lens = {
        let half = 3.0 + (x - 26.0) * 0.6;
        if (26.0..=33.0).contains(&x) { cover((y - 20.0).abs() - half) } else { 0.0 }
    };
    cover(body).max(lens)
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

    const ALL: [Icon; 29] = [
        Icon::Mic,
        Icon::MicOff,
        Icon::Headphones,
        Icon::HeadphonesOff,
        Icon::Phone,
        Icon::Call,
        Icon::Copy,
        Icon::Link,
        Icon::Speaker,
        Icon::Screen,
        Icon::Gear,
        Icon::Plus,
        Icon::Close,
        Icon::CameraOff,
        Icon::File,
        Icon::Play,
        Icon::Pause,
        Icon::Compass,
        Icon::Chat,
        Icon::Reply,
        Icon::Pencil,
        Icon::Trash,
        Icon::Smile,
        Icon::People,
        Icon::Pin,
        Icon::Inbox,
        Icon::Send,
        Icon::Folder,
        Icon::Forward,
    ];

    #[test]
    fn icons_have_ink() {
        for icon in ALL {
            let px = paint(icon, Tint::Light);
            let ink = px.chunks(4).filter(|p| p[3] > 128).count();
            assert!(ink > 60 && ink < (SIZE * SIZE / 2) as usize, "{icon:?}: {ink}");
        }
    }
}
