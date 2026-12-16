//! The voice gate: how loud the microphone has to be before we send
//! anything, Discord's "input sensitivity". Sending nothing while quiet is
//! what makes the green ring go away and saves the bandwidth of silence.
//!
//! In push-to-talk mode the gate ignores the level and opens only while
//! the app says the key is held.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Discord's automatic sensitivity sits near here: quiet speech passes,
/// a room's hiss (after noise suppression) doesn't.
pub const AUTO_DB: f32 = -46.0;

/// The threshold as RMS (0 to 1), stored as f32 bits so the audio thread
/// reads it without a lock.
static THRESHOLD: AtomicU32 = AtomicU32::new(0);
/// The last frame's level in dB, for the meter in settings.
static LEVEL: AtomicU32 = AtomicU32::new(0);

static PUSH_TO_TALK: AtomicBool = AtomicBool::new(false);
static HELD: AtomicBool = AtomicBool::new(false);

/// Switches between voice activity (false) and push-to-talk (true).
pub fn set_push_to_talk(on: bool) {
    PUSH_TO_TALK.store(on, Ordering::Relaxed);
}

/// Whether the push-to-talk key is down right now.
pub fn set_held(held: bool) {
    HELD.store(held, Ordering::Relaxed);
}

/// Sets the threshold in dBFS, or `None` for automatic.
pub fn set_sensitivity(db: Option<f32>) {
    THRESHOLD.store(from_db(db.unwrap_or(AUTO_DB)).to_bits(), Ordering::Relaxed);
}

/// Whether a frame at this RMS level counts as talking.
pub fn open(rms: f32) -> bool {
    LEVEL.store(to_db(rms).to_bits(), Ordering::Relaxed);
    if PUSH_TO_TALK.load(Ordering::Relaxed) {
        return HELD.load(Ordering::Relaxed);
    }
    let t = f32::from_bits(THRESHOLD.load(Ordering::Relaxed));
    // Zero bits means never set: use the automatic level.
    rms > if t == 0.0 { from_db(AUTO_DB) } else { t }
}

/// How loud the microphone was a moment ago, in dBFS (-100 when silent).
pub fn level_db() -> f32 {
    let v = f32::from_bits(LEVEL.load(Ordering::Relaxed));
    if v == 0.0 { -100.0 } else { v }
}

fn from_db(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn to_db(rms: f32) -> f32 {
    (20.0 * rms.max(1e-5).log10()).min(-0.01)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_follows_the_setting() {
        set_sensitivity(Some(-20.0));
        assert!(!open(0.05), "-26 dB is under -20 dB");
        assert!(open(0.2));
        assert!((level_db() + 13.98).abs() < 0.1);
        set_sensitivity(None);
        assert!(open(0.01), "-40 dB passes the automatic gate");
        assert!(!open(0.002));

        // Push-to-talk: loudness doesn't matter, only the key.
        set_push_to_talk(true);
        assert!(!open(0.5));
        set_held(true);
        assert!(open(0.0));
        set_held(false);
        set_push_to_talk(false);
        assert!(open(0.5));
    }
}
