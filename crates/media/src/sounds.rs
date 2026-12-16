//! The app's sounds: the ringtone for an incoming call and short cues for
//! joining, leaving and new messages. They're synthesized from a few sine
//! notes instead of shipped as files, so they cost no disk and no decoder.

use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::voice::audio::{self, RATE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    /// Someone joined our call, or we did.
    Join,
    /// Someone left, or we hung up.
    Leave,
    /// A DM or mention arrived.
    Message,
}

/// One soft note: a sine with a quick attack and an exponential fade, plus a
/// quiet octave above so it sounds like a chime rather than a beep.
fn note(out: &mut Vec<f32>, freq: f32, secs: f32, gain: f32) {
    let n = (secs * RATE as f32) as usize;
    out.reserve(n);
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        let attack = (t / 0.008).min(1.0);
        let fade = (-t * 7.0).exp();
        let s = (TAU * freq * t).sin() + 0.25 * (TAU * freq * 2.0 * t).sin();
        out.push(s * attack * fade * gain);
    }
}

fn silence(out: &mut Vec<f32>, secs: f32) {
    out.extend(std::iter::repeat_n(0.0, (secs * RATE as f32) as usize));
}

/// The samples of a cue, mono 48 kHz.
pub fn samples(sound: Sound) -> Vec<f32> {
    let mut v = Vec::new();
    match sound {
        Sound::Join => {
            note(&mut v, 660.0, 0.09, 0.22);
            note(&mut v, 880.0, 0.22, 0.22);
        }
        Sound::Leave => {
            note(&mut v, 880.0, 0.09, 0.22);
            note(&mut v, 587.0, 0.22, 0.22);
        }
        Sound::Message => note(&mut v, 1046.5, 0.25, 0.18),
    }
    v
}

/// One cycle of the ringtone: a rising three-note phrase twice, then a pause.
/// Played in a loop while a call rings.
pub fn ringtone() -> Vec<f32> {
    let mut v = Vec::new();
    for _ in 0..2 {
        note(&mut v, 784.0, 0.16, 0.25);
        note(&mut v, 988.0, 0.16, 0.25);
        note(&mut v, 1175.0, 0.32, 0.25);
        silence(&mut v, 0.12);
    }
    silence(&mut v, 1.2);
    v
}

/// Plays a cue on its own thread and returns at once.
pub fn play(sound: Sound) {
    std::thread::spawn(move || {
        let _ = audio::play_mono(&samples(sound), &AtomicBool::new(false), &AtomicU64::new(0));
    });
}

/// Rings until the returned flag is set.
pub fn ring() -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::spawn(move || {
        let tone = ringtone();
        let pos = AtomicU64::new(0);
        while !flag.load(Ordering::Relaxed) {
            if audio::play_mono(&tone, &flag, &pos).is_err() {
                // No speakers: the screen still shows the call.
                return;
            }
        }
    });
    stop
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sounds_are_short_and_quiet() {
        for s in [Sound::Join, Sound::Leave, Sound::Message] {
            let v = samples(s);
            assert!(!v.is_empty() && v.len() < RATE as usize);
            assert!(v.iter().all(|x| x.abs() <= 0.5));
        }
        let r = ringtone();
        assert!(r.len() > RATE as usize && r.len() < 4 * RATE as usize);
    }
}
