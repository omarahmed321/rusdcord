//! Microphone in, speakers out. Everything here runs at 48 kHz, Discord's rate:
//! the devices are asked for 48 kHz and anything else is resampled.
//!
//! The capture side fills a queue of mono samples that the sender thread takes
//! 20 ms (960 samples) at a time. The playback side mixes one small jitter
//! queue per speaker.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const RATE: u32 = 48_000;
/// One Opus frame: 20 ms.
pub const FRAME: usize = 960;
/// Start playing a speaker once this many samples (per channel) are queued: 40 ms.
const PREBUFFER: usize = FRAME * 2;
/// Drop the oldest audio past this much queued (per channel): 200 ms.
const MAX_QUEUE: usize = FRAME * 10;

/// Captured mono samples, waiting for the sender thread.
#[derive(Default)]
pub struct Capture {
    pub buf: Mutex<VecDeque<f32>>,
    pub ready: Condvar,
}

impl Capture {
    fn push(&self, samples: impl Iterator<Item = f32>) {
        let mut b = self.buf.lock().unwrap();
        b.extend(samples);
        // Never let more than half a second pile up if the sender stalls.
        let over = b.len().saturating_sub(RATE as usize / 2);
        b.drain(..over);
        if b.len() >= FRAME {
            self.ready.notify_one();
        }
    }

    /// Waits up to `timeout` for a full frame.
    pub fn take_frame(&self, out: &mut [f32; FRAME], timeout: Duration) -> bool {
        let mut b = self.buf.lock().unwrap();
        if b.len() < FRAME {
            b = self.ready.wait_timeout(b, timeout).unwrap().0;
        }
        if b.len() < FRAME {
            return false;
        }
        for (o, s) in out.iter_mut().zip(b.drain(..FRAME)) {
            *o = s;
        }
        true
    }
}

struct Source {
    /// Interleaved stereo.
    q: VecDeque<f32>,
    playing: bool,
}

/// One jitter queue per speaker (keyed by SSRC), mixed on the way out.
#[derive(Default)]
pub struct Mixer {
    sources: Mutex<HashMap<u32, Source>>,
    pub volume: Mutex<f32>,
}

impl Mixer {
    /// Queues one decoded frame of interleaved stereo.
    pub fn push(&self, ssrc: u32, frame: &[f32]) {
        let mut s = self.sources.lock().unwrap();
        let src = s.entry(ssrc).or_insert_with(|| Source { q: VecDeque::with_capacity(MAX_QUEUE * 2), playing: false });
        src.q.extend(frame.iter().copied());
        let over = src.q.len().saturating_sub(MAX_QUEUE * 2);
        src.q.drain(..over);
        if src.q.len() >= PREBUFFER * 2 {
            src.playing = true;
        }
    }

    pub fn remove(&self, ssrc: u32) {
        self.sources.lock().unwrap().remove(&ssrc);
    }

    /// Fills `out` (interleaved stereo at 48 kHz) with the mix.
    pub fn mix(&self, out: &mut [f32]) {
        out.fill(0.0);
        let vol = *self.volume.lock().unwrap();
        let mut s = self.sources.lock().unwrap();
        for src in s.values_mut() {
            if !src.playing {
                continue;
            }
            let n = out.len().min(src.q.len());
            for (o, v) in out.iter_mut().zip(src.q.drain(..n)) {
                *o += v * vol;
            }
            if src.q.is_empty() {
                // Ran dry: wait for a fresh prebuffer instead of crackling.
                src.playing = false;
            }
        }
        for o in out.iter_mut() {
            *o = o.clamp(-1.0, 1.0);
        }
    }
}

/// Linear resampler, good enough for voice.
struct Resampler {
    step: f64,
    pos: f64,
    last: Vec<f32>,
    channels: usize,
}

impl Resampler {
    fn new(from: u32, to: u32, channels: usize) -> Self {
        Resampler { step: from as f64 / to as f64, pos: 0.0, last: vec![0.0; channels], channels }
    }

    /// Resamples interleaved `input` and appends to `out`.
    fn run(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let c = self.channels;
        let frames = input.len() / c;
        while self.pos < frames as f64 {
            let i = self.pos.floor() as usize;
            let t = (self.pos - i as f64) as f32;
            for ch in 0..c {
                let a = if i == 0 { self.last[ch] } else { input[(i - 1) * c + ch] };
                let b = input[i * c + ch];
                out.push(a + (b - a) * t);
            }
            self.pos += self.step;
        }
        self.pos -= frames as f64;
        if frames > 0 {
            self.last.copy_from_slice(&input[(frames - 1) * c..frames * c]);
        }
    }
}

/// Keeps the audio devices open; dropping it closes them.
pub struct Devices {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Devices {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Opens the microphone and speakers on a thread of their own. Returns a
/// description of anything that couldn't be opened (the call still works
/// without it, just one way).
pub fn open(capture: Arc<Capture>, mixer: Arc<Mixer>) -> (Devices, Vec<String>) {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let st = stop.clone();
    let thread = std::thread::Builder::new()
        .name("audio".into())
        .spawn(move || {
            let mut problems = Vec::new();
            let mut streams: Vec<cpal::Stream> = Vec::new();
            let mut fakes: Vec<std::thread::JoinHandle<()>> = Vec::new();

            // Test hooks for running without sound hardware.
            let tone = std::env::var_os("RUSDCORD_VOICE_TONE").is_some();
            let dump = std::env::var_os("RUSDCORD_VOICE_DUMP");

            if tone {
                fakes.push(fake_mic(capture.clone(), st.clone()));
            } else {
                match input_stream(capture.clone()) {
                    Ok(s) => streams.push(s),
                    Err(e) => problems.push(format!("Microphone: {e}")),
                }
            }
            if let Some(path) = dump {
                fakes.push(fake_speaker(mixer.clone(), st.clone(), path.into()));
            } else {
                match output_stream(mixer.clone()) {
                    Ok(s) => streams.push(s),
                    Err(e) => problems.push(format!("Speakers: {e}")),
                }
            }
            for s in &streams {
                let _ = s.play();
            }
            let _ = tx.send(problems);
            while !st.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
            }
            drop(streams);
            for f in fakes {
                let _ = f.join();
            }
        })
        .ok();
    let problems = rx.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|_| vec!["Audio devices didn't open in time".into()]);
    (Devices { stop, thread }, problems)
}

/// The device's 48 kHz config if it has one, else its default.
fn pick_config(configs: Vec<cpal::SupportedStreamConfigRange>, default: cpal::SupportedStreamConfig) -> cpal::SupportedStreamConfig {
    let good = |f: SampleFormat| matches!(f, SampleFormat::F32 | SampleFormat::I16 | SampleFormat::U16 | SampleFormat::I32);
    configs
        .iter()
        .filter(|c| good(c.sample_format()) && c.channels() <= 2)
        .find_map(|c| c.try_with_sample_rate(RATE))
        .or_else(|| configs.iter().filter(|c| good(c.sample_format())).find_map(|c| c.try_with_sample_rate(RATE)))
        .unwrap_or(default)
}

fn input_stream(capture: Arc<Capture>) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    let dev = host.default_input_device().ok_or("no microphone found")?;
    let default = dev.default_input_config().map_err(|e| e.to_string())?;
    let configs = dev.supported_input_configs().map(|c| c.collect()).unwrap_or_default();
    let cfg = pick_config(configs, default);
    let format = cfg.sample_format();
    let config: cpal::StreamConfig = cfg.into();
    match format {
        SampleFormat::F32 => build_in::<f32>(&dev, config, capture),
        SampleFormat::I16 => build_in::<i16>(&dev, config, capture),
        SampleFormat::U16 => build_in::<u16>(&dev, config, capture),
        SampleFormat::I32 => build_in::<i32>(&dev, config, capture),
        f => Err(format!("unsupported sample format {f}")),
    }
}

fn build_in<T>(dev: &cpal::Device, config: cpal::StreamConfig, capture: Arc<Capture>) -> Result<cpal::Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let ch = config.channels as usize;
    let mut rs = (config.sample_rate != RATE).then(|| Resampler::new(config.sample_rate, RATE, 1));
    let mut mono = Vec::new();
    let mut out = Vec::new();
    dev.build_input_stream::<T, _, _>(
        config,
        move |data, _| {
            // Mono: the first channel (a mic is mono even on a stereo device).
            mono.clear();
            mono.extend(data.chunks(ch).map(|f| f[0].to_sample::<f32>()));
            match &mut rs {
                Some(r) => {
                    out.clear();
                    r.run(&mono, &mut out);
                    capture.push(out.iter().copied());
                }
                None => capture.push(mono.iter().copied()),
            }
        },
        |e| eprintln!("microphone error: {e}"),
        None,
    )
    .map_err(|e| e.to_string())
}

fn output_stream(mixer: Arc<Mixer>) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    let dev = host.default_output_device().ok_or("no speakers found")?;
    let default = dev.default_output_config().map_err(|e| e.to_string())?;
    let configs = dev.supported_output_configs().map(|c| c.collect()).unwrap_or_default();
    let cfg = pick_config(configs, default);
    let format = cfg.sample_format();
    let config: cpal::StreamConfig = cfg.into();
    match format {
        SampleFormat::F32 => build_out::<f32>(&dev, config, mixer),
        SampleFormat::I16 => build_out::<i16>(&dev, config, mixer),
        SampleFormat::U16 => build_out::<u16>(&dev, config, mixer),
        SampleFormat::I32 => build_out::<i32>(&dev, config, mixer),
        f => Err(format!("unsupported sample format {f}")),
    }
}

fn build_out<T>(dev: &cpal::Device, config: cpal::StreamConfig, mixer: Arc<Mixer>) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let ch = config.channels as usize;
    let rate = config.sample_rate;
    // The mix is made at 48 kHz stereo, then resampled to the device rate.
    let mut rs = (rate != RATE).then(|| Resampler::new(RATE, rate, 2));
    let mut mix = Vec::new();
    let mut ready: VecDeque<f32> = VecDeque::new();
    let mut tmp = Vec::new();
    dev.build_output_stream::<T, _, _>(
        config,
        move |data: &mut [T], _| {
            let frames = data.len() / ch;
            while ready.len() < frames * 2 {
                let want = match &rs {
                    // Enough 48 kHz frames to cover what's missing.
                    Some(r) => ((frames * 2 - ready.len()) / 2) as f64 * r.step.recip() + 2.0,
                    None => ((frames * 2 - ready.len()) / 2) as f64,
                } as usize;
                mix.resize(want.max(1) * 2, 0.0);
                mixer.mix(&mut mix);
                match &mut rs {
                    Some(r) => {
                        tmp.clear();
                        r.run(&mix, &mut tmp);
                        ready.extend(tmp.iter().copied());
                    }
                    None => ready.extend(mix.iter().copied()),
                }
            }
            for f in data.chunks_mut(ch) {
                let l = ready.pop_front().unwrap_or(0.0);
                let r = ready.pop_front().unwrap_or(0.0);
                match f.len() {
                    1 => f[0] = T::from_sample((l + r) * 0.5),
                    _ => {
                        f[0] = T::from_sample(l);
                        f[1] = T::from_sample(r);
                        for x in &mut f[2..] {
                            *x = T::from_sample(0.0);
                        }
                    }
                }
            }
        },
        |e| eprintln!("speaker error: {e}"),
        None,
    )
    .map_err(|e| e.to_string())
}

/// RUSDCORD_VOICE_TONE: a 440 Hz tone, half a second on, half off, instead of a microphone.
fn fake_mic(capture: Arc<Capture>, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut n: u64 = 0;
        let start = std::time::Instant::now();
        let mut sent = 0u64;
        while !stop.load(Ordering::Relaxed) {
            let due = start.elapsed().as_millis() as u64 / 20;
            while sent <= due {
                let frame = (0..FRAME).map(|_| {
                    n += 1;
                    let on = (n / (RATE as u64 / 2)).is_multiple_of(2);
                    if on { (n as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.3 } else { 0.0 }
                });
                capture.push(frame.collect::<Vec<_>>().into_iter());
                sent += 1;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    })
}

/// RUSDCORD_VOICE_DUMP=path: writes what would be played as raw f32 stereo, in real time.
fn fake_speaker(mixer: Arc<Mixer>, stop: Arc<AtomicBool>, path: std::path::PathBuf) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        use std::io::Write;
        let Ok(mut f) = std::fs::File::create(path) else { return };
        let mut buf = vec![0f32; FRAME * 2];
        let start = std::time::Instant::now();
        let mut done = 0u64;
        while !stop.load(Ordering::Relaxed) {
            let due = start.elapsed().as_millis() as u64 / 20;
            while done <= due {
                mixer.mix(&mut buf);
                let bytes: Vec<u8> = buf.iter().flat_map(|s| s.to_le_bytes()).collect();
                let _ = f.write_all(&bytes);
                done += 1;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_keeps_length_ratio() {
        let mut r = Resampler::new(44_100, 48_000, 1);
        let mut out = Vec::new();
        for _ in 0..100 {
            r.run(&[0.5; 441], &mut out);
        }
        assert!((out.len() as i64 - 48_000).abs() <= 2, "{}", out.len());
        assert!(out[10..].iter().all(|s| (s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn mixer_waits_for_prebuffer_then_plays() {
        let m = Mixer::default();
        *m.volume.lock().unwrap() = 1.0;
        let frame = vec![0.25f32; FRAME * 2];
        m.push(1, &frame);
        let mut out = vec![0f32; FRAME * 2];
        m.mix(&mut out);
        assert!(out.iter().all(|&s| s == 0.0), "should still be buffering");
        m.push(1, &frame);
        m.mix(&mut out);
        assert!(out.iter().all(|&s| (s - 0.25).abs() < 1e-6));
    }
}
