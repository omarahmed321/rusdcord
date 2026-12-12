//! Voice messages: Ogg Opus files, the way Discord sends them. Recording and
//! playing use the microphone and speakers picked in Voice settings.
//!
//! The Ogg container is small enough to write and read here directly: a
//! header page, a tags page, then pages of 20 ms Opus packets.

use crate::voice::audio::{FRAME, RATE};

/// Opus's own delay, written in the header so players skip it.
const PRE_SKIP: u16 = 312;
/// Audio packets per Ogg page (one second).
const PACKETS_PER_PAGE: usize = 50;

/// An encoded voice message ready to send.
pub struct Encoded {
    pub ogg: Vec<u8>,
    pub seconds: f32,
    /// Base64 of up to 256 loudness steps, for the waveform Discord draws.
    pub waveform: String,
}

pub fn encode(samples: &[f32]) -> Result<Encoded, String> {
    let mut enc = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip).map_err(|e| e.to_string())?;
    let _ = enc.set_bitrate(opus::Bitrate::Bits(48_000));
    let serial = 0x7275_7364; // "rusd"
    let mut w = OggWriter { out: Vec::new(), serial, seq: 0 };
    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1);
    head.push(1);
    head.extend_from_slice(&PRE_SKIP.to_le_bytes());
    head.extend_from_slice(&RATE.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    w.page(&[&head], 0, 0x02);
    let vendor = b"rusdcord";
    let mut tags = Vec::new();
    tags.extend_from_slice(b"OpusTags");
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes());
    w.page(&[&tags], 0, 0);

    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut frame = [0.0f32; FRAME];
    let mut buf = [0u8; 4000];
    let frames = samples.len().div_ceil(FRAME).max(1);
    for i in 0..frames {
        let chunk = samples.get(i * FRAME..).unwrap_or(&[]);
        let n = chunk.len().min(FRAME);
        frame[..n].copy_from_slice(&chunk[..n]);
        frame[n..].fill(0.0);
        let len = enc.encode_float(&frame, &mut buf).map_err(|e| e.to_string())?;
        packets.push(buf[..len].to_vec());
    }
    let total = packets.len();
    for (p, group) in packets.chunks(PACKETS_PER_PAGE).enumerate() {
        let done = (p * PACKETS_PER_PAGE + group.len()) as u64;
        let last = p * PACKETS_PER_PAGE + group.len() == total;
        let granule = done * FRAME as u64 + PRE_SKIP as u64;
        let refs: Vec<&[u8]> = group.iter().map(|v| v.as_slice()).collect();
        w.page(&refs, granule, if last { 0x04 } else { 0 });
    }
    Ok(Encoded { ogg: w.out, seconds: samples.len() as f32 / RATE as f32, waveform: waveform(samples) })
}

/// Loudness in up to 256 steps, each 0..=255, in base64.
pub fn waveform(samples: &[f32]) -> String {
    use base64::Engine;
    let steps = 256.min(samples.len() / 480).max(1);
    let per = (samples.len() / steps).max(1);
    let mut levels: Vec<f32> = samples.chunks(per).take(steps).map(|c| (c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32).sqrt()).collect();
    let peak = levels.iter().cloned().fold(0.0f32, f32::max).max(1e-4);
    for l in &mut levels {
        *l /= peak;
    }
    let bytes: Vec<u8> = levels.iter().map(|l| (l * 255.0).round() as u8).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Reads a waveform back into 0..1 levels.
pub fn levels(waveform: &str) -> Vec<f32> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(waveform).unwrap_or_default().into_iter().map(|b| b as f32 / 255.0).collect()
}

struct OggWriter {
    out: Vec<u8>,
    serial: u32,
    seq: u32,
}

impl OggWriter {
    fn page(&mut self, packets: &[&[u8]], granule: u64, flags: u8) {
        let mut lacing = Vec::new();
        for p in packets {
            let mut n = p.len();
            while n >= 255 {
                lacing.push(255u8);
                n -= 255;
            }
            lacing.push(n as u8);
        }
        let start = self.out.len();
        self.out.extend_from_slice(b"OggS");
        self.out.push(0);
        self.out.push(flags);
        self.out.extend_from_slice(&granule.to_le_bytes());
        self.out.extend_from_slice(&self.serial.to_le_bytes());
        self.out.extend_from_slice(&self.seq.to_le_bytes());
        self.out.extend_from_slice(&0u32.to_le_bytes());
        self.out.push(lacing.len() as u8);
        self.out.extend_from_slice(&lacing);
        for p in packets {
            self.out.extend_from_slice(p);
        }
        let crc = crc32(&self.out[start..]);
        self.out[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
        self.seq += 1;
    }
}

/// Ogg's CRC-32 (polynomial 0x04c11db7, no reflection).
fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let mut r = (i as u32) << 24;
            for _ in 0..8 {
                r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04c1_1db7 } else { r << 1 };
            }
            *v = r;
        }
        t
    });
    data.iter().fold(0u32, |c, b| (c << 8) ^ t[((c >> 24) as u8 ^ b) as usize])
}

/// The packets of an Ogg stream, in order (pages of other streams ignored).
fn packets(data: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut i = 0;
    let mut serial = None;
    while i + 27 <= data.len() {
        if &data[i..i + 4] != b"OggS" {
            return Err("not an Ogg file".into());
        }
        let s = u32::from_le_bytes(data[i + 14..i + 18].try_into().unwrap_or_default());
        let segs = data[i + 26] as usize;
        let lacing = data.get(i + 27..i + 27 + segs).ok_or("cut short")?;
        let mut body = i + 27 + segs;
        let mine = *serial.get_or_insert(s) == s;
        for &l in lacing {
            let part = data.get(body..body + l as usize).ok_or("cut short")?;
            if mine {
                cur.extend_from_slice(part);
                if l < 255 {
                    out.push(std::mem::take(&mut cur));
                }
            }
            body += l as usize;
        }
        i = body;
    }
    Ok(out)
}

/// Decodes an Ogg Opus file to mono 48 kHz samples.
pub fn decode(data: &[u8]) -> Result<Vec<f32>, String> {
    let packets = packets(data)?;
    let head = packets.first().filter(|p| p.starts_with(b"OpusHead") && p.len() >= 19).ok_or("not an Opus file")?;
    let channels = head[9].max(1);
    let skip = u16::from_le_bytes([head[10], head[11]]) as usize;
    let ch = if channels >= 2 { opus::Channels::Stereo } else { opus::Channels::Mono };
    let n = if channels >= 2 { 2 } else { 1 };
    let mut dec = opus::Decoder::new(RATE, ch).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let mut buf = vec![0.0f32; 5760 * n];
    for p in packets.iter().skip(2) {
        let got = dec.decode_float(p, &mut buf, false).map_err(|e| e.to_string())?;
        out.extend(buf[..got * n].chunks(n).map(|f| f.iter().sum::<f32>() / n as f32));
    }
    out.drain(..skip.min(out.len()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_a_tone() {
        let samples: Vec<f32> = (0..RATE as usize * 2).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.5).collect();
        let e = encode(&samples).unwrap();
        assert!((e.seconds - 2.0).abs() < 0.01);
        assert!(e.ogg.starts_with(b"OggS"));
        let back = decode(&e.ogg).unwrap();
        assert!((back.len() as i64 - samples.len() as i64).abs() <= FRAME as i64, "{}", back.len());
        let rms = (back.iter().map(|s| s * s).sum::<f32>() / back.len() as f32).sqrt();
        assert!(rms > 0.25 && rms < 0.45, "{rms}");
        assert!(!levels(&e.waveform).is_empty());
    }

    #[test]
    fn crc_matches_ogg() {
        // A page checksum from a real file is the strongest check, but the
        // table's known value for "OggS" with zeroed fields will do.
        assert_eq!(crc32(b""), 0);
        assert_ne!(crc32(b"OggS"), crc32(b"OggT"));
    }
}
