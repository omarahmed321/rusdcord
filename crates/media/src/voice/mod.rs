//! Voice calls: Discord's voice gateway (v8), UDP media with transport
//! encryption, DAVE end-to-end encryption, Opus, and the audio devices.
//!
//! The main gateway asks to join (op 4) and hands us the session id, token and
//! endpoint; everything after that happens here.

pub mod audio;
mod conn;
mod crypto;
pub mod denoise;
pub mod gate;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Debug)]
pub struct JoinInfo {
    /// The guild id, or the DM channel id for a DM call.
    pub server_id: u64,
    pub channel_id: u64,
    pub user_id: u64,
    pub session_id: String,
    pub token: String,
    pub endpoint: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum VoiceEvent {
    /// Media is flowing. `e2ee` is true once DAVE end-to-end encryption is on.
    Connected {
        e2ee: bool,
    },
    /// Something the user should know about that doesn't end the call (e.g. no microphone).
    Problem(String),
    /// The call ended, with the reason.
    Ended(String),
    Speaking(u64, bool),
    /// From a screen share connection, not the call: `share` is true for our
    /// own share, false for one we watch.
    Stream {
        share: bool,
        ev: StreamEvent,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    Connected {
        e2ee: bool,
    },
    Problem(String),
    Ended(String),
    /// A new picture is waiting in [`take_frame`].
    Frame,
}

/// What a voice connection carries.
pub enum Media {
    /// A normal call: microphone and speakers.
    Voice,
    /// Our screen share (Go Live), sending this capture.
    Share(crate::video::capture::Capture),
    /// Someone else's screen share.
    Watch,
}

/// One decoded picture of a stream we watch.
pub use crate::video::Picture as VideoFrame;

static LATEST: Mutex<Option<VideoFrame>> = Mutex::new(None);

/// Keeps only the newest picture; the UI is told once and takes whatever is newest.
fn publish(f: VideoFrame) {
    let was_empty = LATEST.lock().unwrap().replace(f).is_none();
    if was_empty {
        emit(VoiceEvent::Stream { share: false, ev: StreamEvent::Frame });
    }
}

/// The size, in screen pixels, of the area a watched stream is shown in
/// (0 = unknown). Pictures are shrunk to it when converted, which is far
/// cheaper than drawing a big picture small.
static VIEW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The window's scale factor, as f32 bits.
static SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3f80_0000);

/// The stream view's size in logical pixels; called by the UI as it lays out.
pub fn set_view_size(w: f32, h: f32) {
    let s = f32::from_bits(SCALE.load(Ordering::Relaxed));
    VIEW.store(((w * s) as u64) << 32 | (h * s) as u64, Ordering::Relaxed);
}

pub fn set_scale_factor(s: f32) {
    SCALE.store(s.to_bits(), Ordering::Relaxed);
}

fn view_size() -> (u32, u32) {
    let v = VIEW.load(Ordering::Relaxed);
    ((v >> 32) as u32, v as u32)
}

/// True when the last picture was taken, so a new one is worth converting.
fn wants_frame() -> bool {
    LATEST.lock().unwrap().is_none()
}

pub fn take_frame() -> Option<VideoFrame> {
    LATEST.lock().unwrap().take()
}

#[derive(Default)]
pub struct Controls {
    pub muted: AtomicBool,
    pub deafened: AtomicBool,
}

impl Controls {
    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }
    pub fn deafened(&self) -> bool {
        self.deafened.load(Ordering::Relaxed)
    }
}

static EVENTS: Mutex<Option<UnboundedSender<VoiceEvent>>> = Mutex::new(None);

fn emit(ev: VoiceEvent) {
    if let Some(tx) = EVENTS.lock().unwrap().as_ref() {
        let _ = tx.send(ev);
    }
}

/// The stream of voice events for the UI.
pub async fn events(mut out: futures::channel::mpsc::Sender<VoiceEvent>) {
    use futures::SinkExt;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    *EVENTS.lock().unwrap() = Some(tx);
    while let Some(ev) = rx.recv().await {
        if out.send(ev).await.is_err() {
            break;
        }
    }
}

/// A running call. Dropping it hangs up.
pub struct Call {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    hung_up: Arc<AtomicBool>,
}

impl Drop for Call {
    fn drop(&mut self) {
        // Hanging up ourselves isn't news: no Ended event for it, so a late one
        // can't end the next call.
        self.hung_up.store(true, Ordering::Relaxed);
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
    }
}

/// Starts a call on its own thread with a small runtime, so it doesn't depend
/// on the UI's executor and keeps running smoothly whatever the UI does.
pub fn start(info: JoinInfo, controls: Arc<Controls>) -> Call {
    start_media(info, controls, Media::Voice)
}

pub fn start_media(info: JoinInfo, controls: Arc<Controls>, media: Media) -> Call {
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let hung_up = Arc::new(AtomicBool::new(false));
    let (c, h) = (controls, hung_up.clone());
    let stream = !matches!(media, Media::Voice);
    let share = matches!(media, Media::Share(_));
    let ended = move |reason: String| {
        emit(if stream { VoiceEvent::Stream { share, ev: StreamEvent::Ended(reason) } } else { VoiceEvent::Ended(reason) });
    };
    let spawned = std::thread::Builder::new().name(if stream { "stream" } else { "voice" }.into()).spawn(move || {
        let reason = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt.block_on(conn::run(info, c, media, stopped)),
            Err(_) => "Couldn't start the call".to_owned(),
        };
        if !h.load(Ordering::Relaxed) {
            ended(reason);
        }
        // Video buffers are big; hand the memory back once a stream is over.
        if stream {
            trim_memory();
        }
    });
    if spawned.is_err() {
        ended("Couldn't start the call".into());
    }
    Call { stop: Some(stop), hung_up }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_memory() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    // SAFETY: plain glibc call; it only returns free memory to the system.
    unsafe {
        malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_memory() {}

/// The arguments both test modes share: ENDPOINT SERVER_ID CHANNEL_ID USER_ID
/// SECONDS, made into a join with the session and token tools/fake_voice expects.
fn test_join(args: &[String]) -> (JoinInfo, u64) {
    let get = |i: usize| args.get(i).cloned().unwrap_or_default();
    let num = |i: usize| get(i).parse::<u64>().unwrap_or(0);
    let info = JoinInfo {
        server_id: num(3),
        channel_id: num(4),
        user_id: num(5),
        session_id: "test-session".into(),
        token: "voice-token".into(),
        endpoint: get(2),
    };
    (info, num(6).max(1))
}

/// `rusdcord --voice-test ENDPOINT SERVER_ID CHANNEL_ID USER_ID SECONDS [mute-after-secs]`:
/// joins a call without the UI and prints voice events. Used to test against
/// tools/fake_voice; the voice token is "voice-token".
pub fn test_cli(args: &[String]) -> bool {
    if args.get(1).map(String::as_str) != Some("--voice-test") {
        return false;
    }
    let (info, secs) = test_join(args);
    let mute_after = args.get(7).and_then(|a| a.parse::<u64>().ok());
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    rt.block_on(async move {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        *EVENTS.lock().unwrap() = Some(tx);
        let controls = Arc::new(Controls::default());
        let call = start(info, controls.clone());
        let end = tokio::time::Instant::now() + std::time::Duration::from_secs(secs);
        let mute_at = mute_after.map(|m| tokio::time::Instant::now() + std::time::Duration::from_secs(m));
        loop {
            tokio::select! {
                Some(ev) = rx.recv() => {
                    println!("event {ev:?}");
                    if matches!(ev, VoiceEvent::Ended(_)) { break; }
                }
                _ = tokio::time::sleep_until(mute_at.unwrap_or(end)), if mute_at.is_some() && !controls.muted() => {
                    println!("muting");
                    controls.muted.store(true, Ordering::Relaxed);
                }
                _ = tokio::time::sleep_until(end) => break,
            }
        }
        drop(call);
        // Let the call close its socket before the process exits.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        println!("hung up");
    });
    true
}

/// `rusdcord --stream-test ENDPOINT SERVER_ID CHANNEL_ID USER_ID SECONDS share|watch [last-frame.ppm]`:
/// a screen share connection without the UI. `share` sends the capture
/// (set RUSDCORD_SCREEN_TEST=WxH@FPS for a moving test picture); `watch`
/// counts the pictures it decodes and can save the last one.
pub fn stream_test_cli(args: &[String]) -> bool {
    if args.get(1).map(String::as_str) != Some("--stream-test") {
        return false;
    }
    let (info, secs) = test_join(args);
    let share = args.get(7).is_some_and(|a| a == "share");
    let save = args.get(8).cloned();
    let media = if share {
        match crate::video::capture::start() {
            Ok(c) => {
                println!("capture {:?} @ {} fps", c.size, c.fps);
                Media::Share(c)
            }
            Err(e) => {
                println!("capture failed: {e}");
                return true;
            }
        }
    } else {
        Media::Watch
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    rt.block_on(async move {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        *EVENTS.lock().unwrap() = Some(tx);
        let call = start_media(info, Arc::new(Controls::default()), media);
        let start = tokio::time::Instant::now();
        let end = start + std::time::Duration::from_secs(secs);
        let mut frames = 0u64;
        let mut first: Option<f64> = None;
        let mut last: Option<VideoFrame> = None;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        loop {
            tokio::select! {
                Some(ev) = rx.recv() => {
                    match ev {
                        VoiceEvent::Stream { ev: StreamEvent::Frame, .. } => {
                            if let Some(f) = take_frame() {
                                frames += 1;
                                first.get_or_insert(start.elapsed().as_secs_f64());
                                last = Some(f);
                            }
                        }
                        VoiceEvent::Stream { ev: StreamEvent::Ended(r), .. } => { println!("event ended: {r}"); break; }
                        ev => println!("event {ev:?}"),
                    }
                }
                _ = tick.tick() => {
                    if !share {
                        let size = last.as_ref().map(|f| (f.w, f.h));
                        println!("t={:.0}s frames={frames} size={size:?}", start.elapsed().as_secs_f64());
                    }
                }
                _ = tokio::time::sleep_until(end) => break,
            }
        }
        drop(call);
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if !share {
            let span = start.elapsed().as_secs_f64() - first.unwrap_or(0.0);
            println!("watched {frames} frames, {:.1} fps", frames as f64 / span.max(0.001));
            if let (Some(path), Some(f)) = (save, last) {
                let mut out = format!("P6\n{} {}\n255\n", f.w, f.h).into_bytes();
                for px in f.rgba.as_chunks::<4>().0 {
                    out.extend_from_slice(&px[..3]);
                }
                let _ = std::fs::write(&path, out);
                println!("saved {path}");
            }
        }
        println!("done");
    });
    true
}
