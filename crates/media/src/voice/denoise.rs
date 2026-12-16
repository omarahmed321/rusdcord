//! Noise suppression for the microphone, using RNNoise (through the pure-Rust
//! `nnnoiseless` port). It removes steady noise such as fans, keyboards and
//! hum before the voice is encoded, so others hear less of the room.
//!
//! RNNoise works on 10 ms frames of 48 kHz mono, which is exactly half of the
//! 20 ms Opus frame we send, so each Opus frame is two RNNoise frames and no
//! resampling or buffering is needed.

use std::sync::atomic::{AtomicBool, Ordering};

use nnnoiseless::DenoiseState;

use super::audio::FRAME;

/// RNNoise was trained on 16-bit samples, so it wants floats in that range.
const SCALE: f32 = i16::MAX as f32;

/// On by default, as in Discord; Voice settings can switch it off.
static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// One call's noise filter. RNNoise keeps state between frames (it learns the
/// noise as it goes), so each call keeps one and feeds it every frame.
pub struct Denoiser {
    state: Box<DenoiseState<'static>>,
    scratch: [f32; DenoiseState::FRAME_SIZE],
    out: [f32; DenoiseState::FRAME_SIZE],
}

const _: () = assert!(FRAME == 2 * DenoiseState::FRAME_SIZE, "an Opus frame must be two RNNoise frames");

impl Default for Denoiser {
    fn default() -> Self {
        Denoiser { state: DenoiseState::new(), scratch: [0.0; DenoiseState::FRAME_SIZE], out: [0.0; DenoiseState::FRAME_SIZE] }
    }
}

impl Denoiser {
    /// Cleans one 20 ms frame in place when noise suppression is on, and
    /// returns RNNoise's guess (0..1) that someone is speaking in it; with it
    /// off, the frame is untouched and the guess is 1.
    pub fn process(&mut self, frame: &mut [f32; FRAME]) -> f32 {
        if !enabled() {
            return 1.0;
        }
        let mut voice = 0.0f32;
        for half in frame.as_chunks_mut::<{ DenoiseState::FRAME_SIZE }>().0 {
            for (s, x) in self.scratch.iter_mut().zip(half.iter()) {
                *s = x * SCALE;
            }
            voice = voice.max(self.state.process_frame(&mut self.out, &self.scratch));
            for (x, o) in half.iter_mut().zip(self.out.iter()) {
                *x = o / SCALE;
            }
        }
        voice
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rumble of a fan (low-passed noise) should be nearly gone once
    /// RNNoise has heard it for a moment.
    #[test]
    fn fan_noise_is_removed() {
        let mut d = Denoiser::default();
        let (mut seed, mut low) = (7u32, 0.0f32);
        let rms = |f: &[f32]| (f.iter().map(|s| s * s).sum::<f32>() / f.len() as f32).sqrt();
        let (mut before, mut after) = (0.0, 0.0);
        for i in 0..150 {
            let mut f = [0.0f32; FRAME];
            for s in &mut f {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let white = (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0;
                low = low * 0.97 + white * 0.03;
                *s = low * 0.4;
            }
            let r = rms(&f);
            d.process(&mut f);
            // Skip the first second while it learns the noise.
            if i >= 50 {
                before += r;
                after += rms(&f);
            }
        }
        assert!(after < before * 0.1, "noise only went from {before} to {after}");
    }
}
