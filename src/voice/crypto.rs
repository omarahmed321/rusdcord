//! Discord's voice transport encryption ("rtpsize" AEAD modes) and RTP framing.
//!
//! A sent packet is: RTP header (12 bytes, authenticated) | encrypted payload |
//! 16-byte tag | 4-byte big-endian nonce counter. On receive, Discord also
//! keeps the 4-byte RTP extension *header* in the clear but encrypts the
//! extension body together with the payload.

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::Aes256Gcm;
use chacha20poly1305::XChaCha20Poly1305;

pub const AES: &str = "aead_aes256_gcm_rtpsize";
pub const XCHACHA: &str = "aead_xchacha20_poly1305_rtpsize";
const TAG: usize = 16;
const NONCE: usize = 4;
pub const RTP_HEADER: usize = 12;
/// The payload type Discord uses for Opus.
pub const OPUS_PT: u8 = 0x78;

pub enum Cipher {
    Aes(Box<Aes256Gcm>),
    XCha(Box<XChaCha20Poly1305>),
}

/// Picks the mode we prefer from the ones the voice server offers.
pub fn choose(modes: &[String]) -> Option<&'static str> {
    [AES, XCHACHA].into_iter().find(|m| modes.iter().any(|x| x == m))
}

impl Cipher {
    pub fn new(mode: &str, key: &[u8]) -> Option<Cipher> {
        match mode {
            AES => Aes256Gcm::new_from_slice(key).ok().map(|c| Cipher::Aes(Box::new(c))),
            XCHACHA => XChaCha20Poly1305::new_from_slice(key).ok().map(|c| Cipher::XCha(Box::new(c))),
            _ => None,
        }
    }

    /// Appends `header | encrypt(payload) | tag | nonce` to `out` (which is cleared first).
    pub fn seal(&self, header: &[u8], payload: &[u8], nonce: u32, out: &mut Vec<u8>) -> bool {
        out.clear();
        out.extend_from_slice(header);
        out.extend_from_slice(payload);
        let (aad, body) = out.split_at_mut(header.len());
        let n = nonce.to_be_bytes();
        let tag = match self {
            Cipher::Aes(c) => {
                let mut iv = aes_gcm::Nonce::default();
                iv[..NONCE].copy_from_slice(&n);
                c.encrypt_in_place_detached(&iv, aad, body).map(|t| t.to_vec())
            }
            Cipher::XCha(c) => {
                let mut iv = chacha20poly1305::XNonce::default();
                iv[..NONCE].copy_from_slice(&n);
                c.encrypt_in_place_detached(&iv, aad, body).map(|t| t.to_vec())
            }
        };
        let Ok(tag) = tag else { return false };
        out.extend_from_slice(&tag);
        out.extend_from_slice(&n);
        true
    }

    /// Decrypts an RTP packet in place. Returns the range of the media payload
    /// (after any header extension), or None if it isn't a valid packet.
    pub fn open(&self, pkt: &mut [u8]) -> Option<std::ops::Range<usize>> {
        if pkt.len() < RTP_HEADER + TAG + NONCE {
            return None;
        }
        if is_rtcp(pkt) {
            return self.open_after(pkt, RTCP_HEADER, 0);
        }
        let csrc = (pkt[0] & 0x0f) as usize * 4;
        let has_ext = pkt[0] & 0x10 != 0;
        let mut clear = RTP_HEADER + csrc;
        let mut ext_words = 0usize;
        if has_ext {
            if pkt.len() < clear + 4 {
                return None;
            }
            ext_words = u16::from_be_bytes([pkt[clear + 2], pkt[clear + 3]]) as usize;
            clear += 4;
        }
        self.open_after(pkt, clear, ext_words)
    }

    /// Decrypts what follows the first `clear` bytes (which are authenticated).
    fn open_after(&self, pkt: &mut [u8], clear: usize, ext_words: usize) -> Option<std::ops::Range<usize>> {
        let end = pkt.len().checked_sub(TAG + NONCE)?;
        if end < clear {
            return None;
        }
        let mut n = [0u8; NONCE];
        n.copy_from_slice(&pkt[pkt.len() - NONCE..]);
        let mut tag = [0u8; TAG];
        tag.copy_from_slice(&pkt[end..end + TAG]);
        let (aad, rest) = pkt.split_at_mut(clear);
        let body = &mut rest[..end - clear];
        let ok = match self {
            Cipher::Aes(c) => {
                let mut iv = aes_gcm::Nonce::default();
                iv[..NONCE].copy_from_slice(&n);
                c.decrypt_in_place_detached(&iv, aad, body, aes_gcm::Tag::from_slice(&tag)).is_ok()
            }
            Cipher::XCha(c) => {
                let mut iv = chacha20poly1305::XNonce::default();
                iv[..NONCE].copy_from_slice(&n);
                c.decrypt_in_place_detached(&iv, aad, body, chacha20poly1305::Tag::from_slice(&tag)).is_ok()
            }
        };
        if !ok {
            return None;
        }
        let start = clear + ext_words * 4;
        (start <= end).then_some(start..end)
    }
}

/// RTCP keeps its first 8 bytes (header and sender) in the clear.
pub const RTCP_HEADER: usize = 8;

/// RTCP packet types are 200 to 206 in the byte where RTP has its payload type.
pub fn is_rtcp(pkt: &[u8]) -> bool {
    pkt.len() >= RTCP_HEADER && (200..=206).contains(&pkt[1])
}

/// A picture loss indication (RFC 4585): asks the sender of `media` for a key frame.
pub fn pli(sender: u32, media: u32) -> ([u8; RTCP_HEADER], [u8; 4]) {
    let mut h = [0u8; RTCP_HEADER];
    h[0] = 0x81; // version 2, feedback type 1 (PLI)
    h[1] = 206; // payload-specific feedback
    h[2..4].copy_from_slice(&2u16.to_be_bytes()); // length in words, minus one
    h[4..8].copy_from_slice(&sender.to_be_bytes());
    (h, media.to_be_bytes())
}

/// The media SSRC a PLI or FIR asks a key frame of, from a decrypted packet.
pub fn key_frame_request(pkt: &[u8], body: std::ops::Range<usize>) -> Option<u32> {
    let fmt = pkt[0] & 0x1f;
    if pkt[1] != 206 || !(fmt == 1 || fmt == 4) || body.len() < 4 {
        return None;
    }
    // A PLI names the media in its header; a FIR in its first entry, after a zero.
    let at = if fmt == 4 { body.start + 4 } else { body.start };
    let b = pkt.get(at..at + 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

pub fn rtp_header(seq: u16, timestamp: u32, ssrc: u32) -> [u8; RTP_HEADER] {
    let mut h = [0u8; RTP_HEADER];
    h[0] = 0x80;
    h[1] = OPUS_PT;
    h[2..4].copy_from_slice(&seq.to_be_bytes());
    h[4..8].copy_from_slice(&timestamp.to_be_bytes());
    h[8..12].copy_from_slice(&ssrc.to_be_bytes());
    h
}

/// An RTP header with any payload type and the marker bit (video).
pub fn rtp_header_pt(pt: u8, marker: bool, seq: u16, timestamp: u32, ssrc: u32) -> [u8; RTP_HEADER] {
    let mut h = rtp_header(seq, timestamp, ssrc);
    h[1] = pt | if marker { 0x80 } else { 0 };
    h
}

/// The fixed RTP header fields of a media packet (not RTCP).
pub struct Rtp {
    pub pt: u8,
    pub marker: bool,
    pub seq: u16,
    pub ts: u32,
    pub ssrc: u32,
}

pub fn rtp_parse(pkt: &[u8]) -> Option<Rtp> {
    if pkt.len() < RTP_HEADER || pkt[0] >> 6 != 2 || (200..=204).contains(&pkt[1]) {
        return None;
    }
    Some(Rtp {
        pt: pkt[1] & 0x7f,
        marker: pkt[1] & 0x80 != 0,
        seq: u16::from_be_bytes([pkt[2], pkt[3]]),
        ts: u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]),
        ssrc: u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]),
    })
}

/// (sequence, ssrc) of an RTP packet, or None for RTCP and junk.
pub fn rtp_ids(pkt: &[u8]) -> Option<(u16, u32)> {
    if pkt.len() < RTP_HEADER || pkt[0] >> 6 != 2 || (200..=204).contains(&pkt[1]) || pkt[1] & 0x7f != OPUS_PT {
        return None;
    }
    Some((u16::from_be_bytes([pkt[2], pkt[3]]), u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_then_open_both_modes() {
        for mode in [AES, XCHACHA] {
            let c = Cipher::new(mode, &[7u8; 32]).unwrap();
            let h = rtp_header(5, 960, 42);
            let mut out = Vec::new();
            assert!(c.seal(&h, b"opus frame", 9, &mut out));
            assert_eq!(rtp_ids(&out), Some((5, 42)));
            let r = c.open(&mut out).unwrap();
            assert_eq!(&out[r], b"opus frame");
        }
    }

    #[test]
    fn key_frame_request_round_trip() {
        let c = Cipher::new(AES, &[3u8; 32]).unwrap();
        let (h, media) = pli(11, 2001);
        let mut out = Vec::new();
        assert!(c.seal(&h, &media, 4, &mut out));
        assert!(is_rtcp(&out));
        let body = c.open(&mut out).unwrap();
        assert_eq!(key_frame_request(&out, body), Some(2001));
        // An RTP packet with the marker bit isn't mistaken for RTCP.
        let mut v = rtp_header_pt(101, true, 1, 0, 5).to_vec();
        v.extend_from_slice(&[0; 20]);
        assert!(!is_rtcp(&v));
    }

    #[test]
    fn open_skips_the_encrypted_extension_body() {
        let c = Cipher::new(AES, &[1u8; 32]).unwrap();
        // Header with the X bit, then an extension header (profile 0xBEDE, 1 word).
        let mut h = rtp_header(1, 0, 9).to_vec();
        h[0] |= 0x10;
        h.extend_from_slice(&[0xBE, 0xDE, 0, 1]);
        let mut body = vec![0x10, 0xAA, 0, 0];
        body.extend_from_slice(b"audio");
        let mut out = Vec::new();
        assert!(c.seal(&h, &body, 1, &mut out));
        let r = c.open(&mut out).unwrap();
        assert_eq!(&out[r], b"audio");
    }

    #[test]
    fn tampered_packet_is_rejected() {
        let c = Cipher::new(AES, &[3u8; 32]).unwrap();
        let mut out = Vec::new();
        c.seal(&rtp_header(1, 0, 1), b"x", 1, &mut out);
        out[13] ^= 1;
        assert!(c.open(&mut out).is_none());
    }
}
