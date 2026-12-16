//! Screen capture. Each backend runs on its own thread and keeps only the
//! newest frame, so a slow encoder skips frames instead of falling behind.

use super::Frame;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The newest frame, shared between a capture thread and the encoder.
#[derive(Default)]
pub struct Slot {
    frame: Mutex<Option<Frame>>,
    ready: Condvar,
    pub stop: AtomicBool,
    /// Set by a backend when capture can't go on (e.g. the user closed the portal).
    pub ended: Mutex<Option<String>>,
}

impl Slot {
    pub fn put(&self, f: Frame) {
        *self.frame.lock().unwrap() = Some(f);
        self.ready.notify_one();
    }

    pub fn end(&self, why: String) {
        *self.ended.lock().unwrap() = Some(why);
        self.ready.notify_one();
    }

    /// Waits up to `wait` for a new frame.
    pub fn take(&self, wait: Duration) -> Option<Frame> {
        let g = self.frame.lock().unwrap();
        let (mut g, _) = self
            .ready
            .wait_timeout_while(g, wait, |f| f.is_none() && !self.stop.load(Ordering::Relaxed) && self.ended.lock().unwrap().is_none())
            .unwrap();
        g.take()
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// A running capture.
pub struct Capture {
    pub slot: Arc<Slot>,
    /// The screen's refresh rate, used as the stream's frame rate.
    pub fps: f32,
    pub size: (usize, usize),
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.slot.stop.store(true, Ordering::Relaxed);
        self.slot.ready.notify_all();
    }
}

/// Starts capturing the screen. Blocks while the system asks the user what to
/// share (on Wayland), so call it off the UI thread.
pub fn start() -> Result<Capture, String> {
    if let Ok(v) = std::env::var("RUSDCORD_SCREEN_TEST") {
        return Ok(test(&v));
    }
    platform()
}

#[cfg(not(any(target_os = "linux", windows)))]
fn platform() -> Result<Capture, String> {
    Err("Screen share isn't supported on this system yet".into())
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
fn platform() -> Result<Capture, String> {
    linux::start()
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
fn platform() -> Result<Capture, String> {
    windows::start()
}

/// RUSDCORD_SCREEN_TEST=WxH@FPS (default 1280x720@30): a moving test picture.
fn test(spec: &str) -> Capture {
    let (size, fps) = spec.split_once('@').unwrap_or((spec, "30"));
    let (w, h) = size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or((1280, 720));
    let fps: f32 = fps.parse().unwrap_or(30.0);
    let slot = Arc::new(Slot::default());
    let s = slot.clone();
    let _ = std::thread::Builder::new().name("capture-test".into()).spawn(move || {
        let start = Instant::now();
        let mut n = 0u64;
        while !s.stopped() {
            s.put(super::test_pattern(w, h, n));
            n += 1;
            let next = start + Duration::from_secs_f64(n as f64 / fps as f64);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    });
    Capture { slot, fps, size: (w, h) }
}
