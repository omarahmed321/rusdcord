//! Screen share video: H.264 encoding and decoding (OpenH264), RTP packets
//! for H.264, and screen capture.

pub mod capture;

use openh264::encoder::{BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, UsageType};
use openh264::formats::{BgraSliceU8, YUVBuffer, YUVSource};
use openh264::{OpenH264API, Timestamp};

/// One captured screen image, BGRA, tightly packed (`w * 4` bytes a row).
#[derive(Clone)]
pub struct Frame {
    pub w: usize,
    pub h: usize,
    pub bgra: Vec<u8>,
}

impl Frame {
    /// Copies rows out of a buffer with any stride, keeping even dimensions
    /// (H.264 4:2:0 needs them).
    pub fn from_rows(w: usize, h: usize, stride: usize, data: &[u8], bgrx_to_bgra: bool) -> Frame {
        let (ew, eh) = (w & !1, h & !1);
        let mut bgra = Vec::with_capacity(ew * eh * 4);
        for y in 0..eh {
            let row = &data[y * stride..y * stride + ew * 4];
            bgra.extend_from_slice(row);
        }
        if bgrx_to_bgra {
            for px in bgra.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }
        Frame { w: ew, h: eh, bgra }
    }
}

/// Bits per second for a stream of this size and frame rate: about what
/// Discord itself uses for screen content, capped so a 4K/144 Hz screen
/// doesn't flood the connection.
pub fn bitrate_for(w: usize, h: usize, fps: f32) -> u32 {
    let raw = w as f32 * h as f32 * fps.max(1.0) * 0.045;
    raw.clamp(1_000_000.0, 10_000_000.0) as u32
}

pub struct H264Encoder {
    enc: Encoder,
    yuv: YUVBuffer,
    pub w: usize,
    pub h: usize,
    out: Vec<u8>,
}

impl H264Encoder {
    pub fn new(w: usize, h: usize, fps: f32) -> Result<Self, String> {
        let config = EncoderConfig::new()
            // The "camera" mode is three to four times faster than the "screen" one
            // with about the same picture at these bitrates, which keeps high
            // resolutions and refresh rates smooth.
            .usage_type(UsageType::CameraVideoRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(bitrate_for(w, h, fps)))
            .max_frame_rate(FrameRate::from_hz(fps.max(1.0)))
            .skip_frames(true)
            .complexity(Complexity::Low)
            // A key frame every few seconds lets people who start watching late see the picture.
            .intra_frame_period(IntraFramePeriod::from_num_frames((fps.max(1.0) * 4.0) as u32))
            // One slice a picture: end-to-end encryption (DAVE) has room for
            // only a few dozen NAL units a frame, and many small slices
            // overflow it. (Without slices, extra encoder threads do nothing.)
            .num_threads(1);
        let enc =
            Encoder::with_api_config(OpenH264API::from_source(), config).map_err(|e| format!("Couldn't start the video encoder ({e})"))?;
        Ok(H264Encoder { enc, yuv: YUVBuffer::new(w, h), w, h, out: Vec::new() })
    }

    /// Encodes one frame into an Annex B access unit (4-byte start codes).
    /// None when the encoder skipped the frame to stay under the bitrate.
    /// `ms` is the capture time: the rate control needs real times, since a
    /// screen only sends a new picture when something on it changes.
    pub fn encode(&mut self, f: &Frame, key: bool, ms: u64) -> Option<&[u8]> {
        if f.w != self.w || f.h != self.h {
            return None;
        }
        self.yuv.read_bgra8(BgraSliceU8::new(&f.bgra, (f.w, f.h)));
        if key {
            self.enc.force_intra_frame();
        }
        let bits = self.enc.encode_at(&self.yuv, Timestamp::from_millis(ms)).ok()?;
        self.out.clear();
        bits.write_vec(&mut self.out);
        if self.out.is_empty() {
            return None;
        }
        Some(&self.out)
    }
}

/// One decoded picture, as RGBA.
pub struct Picture {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
    /// The stream's own resolution (the picture may have been shrunk to the window).
    pub source: (u32, u32),
}

pub struct H264Decoder {
    dec: openh264::decoder::Decoder,
}

impl H264Decoder {
    pub fn new() -> Result<Self, String> {
        let dec = openh264::decoder::Decoder::with_api_config(OpenH264API::from_source(), Default::default())
            .map_err(|e| format!("Couldn't start the video decoder ({e})"))?;
        Ok(H264Decoder { dec })
    }

    /// Decodes one access unit. With `fit` set, also converts it to RGBA,
    /// shrunk to fit inside that many pixels (never enlarged). Every frame has
    /// to be decoded (the next ones build on it), but the conversion is only
    /// worth doing when someone will look at the result.
    /// None until a picture is ready (e.g. while waiting for the first key frame).
    pub fn decode(&mut self, au: &[u8], fit: Option<(u32, u32)>) -> Option<Picture> {
        let yuv = self.dec.decode(au).ok()??;
        let (bw, bh) = fit?;
        let (w, h) = yuv.dimensions();
        let scale = if bw == 0 || bh == 0 { 1.0 } else { (bw as f32 / w as f32).min(bh as f32 / h as f32).min(1.0) };
        let (ow, oh) = (((w as f32 * scale).round() as usize).max(1), ((h as f32 * scale).round() as usize).max(1));
        if (ow, oh) == (w, h) {
            let mut rgba = vec![0u8; w * h * 4];
            yuv.write_rgba8(&mut rgba);
            return Some(Picture { w: w as u32, h: h as u32, rgba, source: (w as u32, h as u32) });
        }
        let (ys, cs, _) = yuv.strides();
        let rgba = shrink_to_rgba(yuv.y(), yuv.u(), yuv.v(), (w, h), (ys, cs), (ow, oh));
        Some(Picture { w: ow as u32, h: oh as u32, rgba, source: (w as u32, h as u32) })
    }
}

/// Converts a YUV 4:2:0 picture to RGBA at a smaller size. Each output pixel
/// averages up to 3×3 samples of the area it covers, so small text stays
/// readable instead of flickering. Limited-range BT.601, like the decoder.
pub fn shrink_to_rgba(y: &[u8], u: &[u8], v: &[u8], (w, h): (usize, usize), (ys, cs): (usize, usize), (ow, oh): (usize, usize)) -> Vec<u8> {
    let taps = |src: usize, out: usize| ((src as f32 / out as f32).round() as usize).clamp(1, 3);
    let (tx, ty) = (taps(w, ow), taps(h, oh));
    // For each output column/row: the source positions to average, and the centre for colour.
    let spots = |src: usize, out: usize, t: usize| -> Vec<([usize; 3], usize)> {
        (0..out)
            .map(|o| {
                let at = |f: f32| (((o as f32 + f) * src as f32 / out as f32) as usize).min(src - 1);
                let mut p = [0; 3];
                for (k, slot) in p.iter_mut().enumerate().take(t) {
                    *slot = at((k as f32 + 0.5) / t as f32);
                }
                (p, at(0.5))
            })
            .collect()
    };
    let (xs, rows) = (spots(w, ow, tx), spots(h, oh, ty));
    let div = (tx * ty) as u32;
    let mut out = vec![0u8; ow * oh * 4];
    // The rows of each output line summed first (a plain loop the compiler
    // vectorizes), then the columns picked from that.
    let mut acc = vec![0u16; w];
    for (oy, (ry, cy)) in rows.iter().enumerate() {
        acc.fill(0);
        for &sy in &ry[..ty] {
            for (a, &p) in acc.iter_mut().zip(&y[sy * ys..sy * ys + w]) {
                *a += p as u16;
            }
        }
        let line = &mut out[oy * ow * 4..(oy + 1) * ow * 4];
        let (urow, vrow) = (&u[(cy / 2) * cs..], &v[(cy / 2) * cs..]);
        for ((cx_taps, cx), px) in xs.iter().zip(line.as_chunks_mut::<4>().0) {
            let sum: u32 = cx_taps[..tx].iter().map(|&sx| acc[sx] as u32).sum();
            let c = (sum / div) as i32 - 16;
            let (d, e) = (urow[cx / 2] as i32 - 128, vrow[cx / 2] as i32 - 128);
            let clamp = |x: i32| ((x + 128) >> 8).clamp(0, 255) as u8;
            px[0] = clamp(298 * c + 409 * e);
            px[1] = clamp(298 * c - 100 * d - 208 * e);
            px[2] = clamp(298 * c + 516 * d);
            px[3] = 255;
        }
    }
    out
}

/// Splits an Annex B buffer into NAL units (without start codes).
pub fn nal_units(buf: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, &(_, begin)) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map(|s| s.0).unwrap_or(buf.len());
        // A 4-byte start code's leading zero belongs to it, not to this NAL unit.
        while end > begin && buf[end - 1] == 0 && k + 1 < starts.len() {
            end -= 1;
        }
        if end > begin {
            out.push(&buf[begin..end]);
        }
    }
    out
}

/// RTP payloads for one access unit (RFC 6184): single NAL unit packets, or
/// FU-A fragments for NAL units bigger than `max`.
pub fn packetize(au: &[u8], max: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for nal in nal_units(au) {
        if nal.len() <= max {
            out.push(nal.to_vec());
            continue;
        }
        let indicator = (nal[0] & 0xE0) | 28;
        let kind = nal[0] & 0x1F;
        let body = &nal[1..];
        let chunk = max - 2;
        let n = body.len().div_ceil(chunk);
        for (k, part) in body.chunks(chunk).enumerate() {
            let mut header = kind;
            if k == 0 {
                header |= 0x80;
            }
            if k + 1 == n {
                header |= 0x40;
            }
            let mut p = Vec::with_capacity(part.len() + 2);
            p.push(indicator);
            p.push(header);
            p.extend_from_slice(part);
            out.push(p);
        }
    }
    out
}

/// Puts RTP H.264 payloads back into access units.
#[derive(Default)]
pub struct Depacketizer {
    ts: Option<u32>,
    /// (sequence number, payload) for the frame being collected.
    parts: Vec<(u16, Vec<u8>)>,
    /// Waiting for a key frame after loss.
    pub need_key: bool,
    last_seq: Option<u16>,
}

impl Depacketizer {
    pub fn new() -> Self {
        Depacketizer { need_key: true, ..Default::default() }
    }

    /// Feed one packet; returns a complete access unit when the frame's last
    /// packet (RTP marker) arrives and nothing is missing.
    pub fn push(&mut self, seq: u16, ts: u32, marker: bool, payload: &[u8]) -> Option<Vec<u8>> {
        if self.ts != Some(ts) {
            // A new frame started before the old one finished: the old one lost its end.
            if !self.parts.is_empty() {
                self.need_key = true;
            }
            self.parts.clear();
            self.ts = Some(ts);
            // Whole packets missing between frames.
            if self.last_seq.is_some_and(|l| l.wrapping_add(1) != seq) {
                self.need_key = true;
            }
        }
        self.last_seq = Some(seq);
        self.parts.push((seq, payload.to_vec()));
        if !marker {
            return None;
        }
        let mut parts = std::mem::take(&mut self.parts);
        self.ts = None;
        parts.sort_by_key(|(s, _)| s.wrapping_sub(seq).wrapping_add(0x8000));
        parts.dedup_by_key(|(s, _)| *s);
        let contiguous = parts.windows(2).all(|w| w[1].0 == w[0].0.wrapping_add(1));
        let au = if contiguous { assemble(&parts) } else { None };
        match au {
            Some((au, key)) => {
                if key {
                    self.need_key = false;
                }
                if self.need_key { None } else { Some(au) }
            }
            None => {
                self.need_key = true;
                None
            }
        }
    }
}

/// Joins payloads into Annex B. Returns (access unit, has IDR).
fn assemble(parts: &[(u16, Vec<u8>)]) -> Option<(Vec<u8>, bool)> {
    const START: [u8; 4] = [0, 0, 0, 1];
    let mut au = Vec::new();
    let mut key = false;
    let mut in_fu = false;
    for (_, p) in parts {
        if p.is_empty() {
            continue;
        }
        let kind = p[0] & 0x1F;
        match kind {
            1..=23 => {
                if in_fu {
                    return None;
                }
                key |= kind == 5;
                au.extend_from_slice(&START);
                au.extend_from_slice(p);
            }
            24 => {
                // STAP-A: 16-bit sizes, each followed by a NAL unit.
                let mut i = 1;
                while i + 2 <= p.len() {
                    let n = u16::from_be_bytes([p[i], p[i + 1]]) as usize;
                    i += 2;
                    let nal = p.get(i..i + n)?;
                    key |= nal.first().is_some_and(|b| b & 0x1F == 5);
                    au.extend_from_slice(&START);
                    au.extend_from_slice(nal);
                    i += n;
                }
            }
            28 if p.len() >= 2 => {
                let (start, end) = (p[1] & 0x80 != 0, p[1] & 0x40 != 0);
                if start {
                    if in_fu {
                        return None;
                    }
                    let nal_kind = p[1] & 0x1F;
                    key |= nal_kind == 5;
                    au.extend_from_slice(&START);
                    au.push((p[0] & 0xE0) | nal_kind);
                    in_fu = true;
                } else if !in_fu {
                    return None;
                }
                au.extend_from_slice(&p[2..]);
                if end {
                    in_fu = false;
                }
            }
            _ => {}
        }
    }
    if in_fu || au.is_empty() {
        return None;
    }
    Some((au, key))
}

/// A moving test picture, used instead of the screen when
/// RUSDCORD_SCREEN_TEST is set: colour bars with a white square that moves
/// one step every frame, so a viewer can check both colour and motion.
pub fn test_pattern(w: usize, h: usize, n: u64) -> Frame {
    const BARS: [[u8; 3]; 6] = [[0, 0, 255], [0, 255, 0], [255, 0, 0], [0, 255, 255], [255, 0, 255], [255, 255, 0]];
    let mut bgra = vec![0u8; w * h * 4];
    let sq = h / 6;
    let sx = (n as usize * 8) % (w.saturating_sub(sq).max(1));
    let sy = h / 2 - sq / 2;
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let c = if (sx..sx + sq).contains(&x) && (sy..sy + sq).contains(&y) { [255, 255, 255] } else { BARS[x * 6 / w] };
            bgra[i..i + 3].copy_from_slice(&c);
            bgra[i + 3] = 255;
        }
    }
    Frame { w, h, bgra }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_packetize_decode() {
        let (w, h) = (320, 240);
        let mut enc = H264Encoder::new(w, h, 30.0).unwrap();
        let mut dec = H264Decoder::new().unwrap();
        let mut dep = Depacketizer::new();
        let mut seq = 0u16;
        let mut got = 0;
        for n in 0..10 {
            let f = test_pattern(w, h, n);
            let Some(au) = enc.encode(&f, n == 0, n * 33).map(|a| a.to_vec()) else {
                continue;
            };
            let pkts = packetize(&au, 300);
            assert!(pkts.iter().all(|p| p.len() <= 300));
            let last = pkts.len() - 1;
            let mut out = None;
            for (k, p) in pkts.iter().enumerate() {
                out = dep.push(seq, n as u32 * 3000, k == last, p);
                seq = seq.wrapping_add(1);
            }
            let au2 = out.expect("frame should reassemble");
            assert_eq!(nal_units(&au2), nal_units(&au));
            if let Some(Picture { w: dw, h: dh, rgba, .. }) = dec.decode(&au2, Some((0, 0))) {
                assert_eq!((dw, dh), (w as u32, h as u32));
                // Leftmost bar is red (BGRA 0,0,255 -> RGBA 255,0,0).
                let px = &rgba[(10 * w + 5) * 4..][..4];
                assert!(px[0] > 200 && px[1] < 60 && px[2] < 60, "{px:?}");
                got += 1;
            }
        }
        assert!(got >= 5);
    }

    #[test]
    fn shrinking_keeps_colours() {
        // A 4x2 picture: left half white, right half black; shrunk to 2x1.
        let (w, h) = (4, 2);
        let y = [235, 235, 16, 16, 235, 235, 16, 16];
        let (u, v) = ([128, 128], [128, 128]);
        let out = shrink_to_rgba(&y, &u, &v, (w, h), (4, 2), (2, 1));
        assert_eq!(out.len(), 2 * 4);
        assert!(out[..3].iter().all(|&c| c > 250), "{out:?}");
        assert!(out[4..7].iter().all(|&c| c < 5), "{out:?}");
    }

    #[test]
    fn lost_packet_waits_for_key_frame() {
        let (w, h) = (320, 240);
        let mut enc = H264Encoder::new(w, h, 30.0).unwrap();
        let mut dep = Depacketizer::new();
        let mut seq = 0u16;
        for n in 0..3u64 {
            let au = enc.encode(&test_pattern(w, h, n), n == 0, n * 33).unwrap().to_vec();
            let pkts = packetize(&au, 60);
            let last = pkts.len() - 1;
            let mut out = None;
            for (k, p) in pkts.iter().enumerate() {
                // Lose the first packet of frame 1.
                if !(n == 1 && k == 0) {
                    out = dep.push(seq, n as u32, k == last, p);
                }
                seq = seq.wrapping_add(1);
            }
            match n {
                0 => assert!(out.is_some()),
                _ => assert!(out.is_none(), "frame {n} must wait for a key frame"),
            }
        }
    }
}

#[cfg(test)]
mod bench {
    use super::*;

    /// `cargo test --release encode_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn encode_speed() {
        for (w, h) in [(1920, 1080), (2560, 1440)] {
            // Busy and scrolling, like a page of small text: harder than the bars.
            let busy = |n: usize| {
                let mut bgra = vec![255u8; w * h * 4];
                for y in 0..h {
                    for x in 0..w {
                        let (bx, by) = (x / 3, (y + n * 3) / 4);
                        let v = (bx.wrapping_mul(2654435761) ^ by.wrapping_mul(40503)) >> 7;
                        if v % 5 == 0 {
                            let i = (y * w + x) * 4;
                            bgra[i..i + 3].copy_from_slice(&[(v % 90) as u8, (v % 70) as u8, (v % 50) as u8]);
                        }
                    }
                }
                Frame { w, h, bgra }
            };
            let frames: Vec<Frame> = (0..30).map(busy).collect();
            let mut enc = H264Encoder::new(w, h, 144.0).unwrap();
            let t = std::time::Instant::now();
            let (mut bytes, mut late, mut sent) = (0, 0, 0);
            for n in 0..576 {
                let b = enc.encode(&frames[n % 30], n == 0, n as u64 * 1000 / 144).map_or(0, |b| b.len());
                bytes += b;
                if n >= 288 {
                    late += b;
                    sent += (b > 0) as usize;
                }
            }
            let per = t.elapsed().as_secs_f64() / 576.0;
            let mut enc2 = H264Encoder::new(w, h, 60.0).unwrap();
            let aus: Vec<Vec<u8>> =
                (0..120u64).filter_map(|n| enc2.encode(&test_pattern(w, h, n), n == 0, n * 16).map(|a| a.to_vec())).collect();
            let mut dec = H264Decoder::new().unwrap();
            let t3 = std::time::Instant::now();
            let mut pics = 0;
            for au in &aus {
                pics += dec.decode(au, Some((w as u32 / 3, h as u32 / 3))).is_some() as usize;
            }
            println!(
                "  decode + RGBA at a third of the size: {:.1} ms a frame ({pics} pictures)",
                t3.elapsed().as_secs_f64() / aus.len() as f64 * 1000.0
            );
            println!(
                "  steady: {:.1} Mbps (target {:.1}), {} of 288 frames sent",
                late as f64 * 8.0 / 2.0 / 1e6,
                bitrate_for(w, h, 144.0) as f64 / 1e6,
                sent
            );
            let t2 = std::time::Instant::now();
            let mut yuv = YUVBuffer::new(w, h);
            for n in 0..120 {
                yuv.read_bgra8(BgraSliceU8::new(&frames[n % 30].bgra, (w, h)));
            }
            println!("  colour conversion alone: {:.1} ms", t2.elapsed().as_secs_f64() / 120.0 * 1000.0);
            println!("{w}x{h}: {:.1} ms a frame ({:.0} fps), {} KB", per * 1000.0, 1.0 / per, bytes / 1024);
        }
    }
}
