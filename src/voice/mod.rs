//! Voice calls: Discord's voice gateway (v8), UDP media with transport
//! encryption, DAVE end-to-end encryption, Opus, and the audio devices.
//!
//! The main gateway asks to join (op 4) and hands us the session id, token and
//! endpoint; everything after that happens here.

pub mod audio;
mod conn;
mod crypto;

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
    Connected { e2ee: bool },
    /// Something the user should know about that doesn't end the call (e.g. no microphone).
    Problem(String),
    /// The call ended, with the reason.
    Ended(String),
    Speaking(u64, bool),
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
pub async fn events(mut out: iced::futures::channel::mpsc::Sender<VoiceEvent>) {
    use iced::futures::SinkExt;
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
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let hung_up = Arc::new(AtomicBool::new(false));
    let (c, h) = (controls, hung_up.clone());
    let spawned = std::thread::Builder::new().name("voice".into()).spawn(move || {
        let reason = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt.block_on(conn::run(info, c, stopped)),
            Err(_) => "Couldn't start the call".to_owned(),
        };
        if !h.load(Ordering::Relaxed) {
            emit(VoiceEvent::Ended(reason));
        }
    });
    if spawned.is_err() {
        emit(VoiceEvent::Ended("Couldn't start the call".into()));
    }
    Call { stop: Some(stop), hung_up }
}

/// `rusdcord --voice-test ENDPOINT SERVER_ID CHANNEL_ID USER_ID SECONDS [mute-after-secs]`:
/// joins a call without the UI and prints voice events. Used to test against
/// tools/fake_voice; the voice token is "voice-token".
pub fn test_cli(args: &[String]) -> bool {
    if args.get(1).map(String::as_str) != Some("--voice-test") {
        return false;
    }
    let get = |i: usize| args.get(i).cloned().unwrap_or_default();
    let num = |i: usize| get(i).parse::<u64>().unwrap_or(0);
    let info = JoinInfo { server_id: num(3), channel_id: num(4), user_id: num(5), session_id: "test-session".into(), token: "voice-token".into(), endpoint: get(2) };
    let secs = num(6).max(1);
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
