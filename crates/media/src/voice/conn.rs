//! The voice gateway connection, UDP setup, DAVE handshake, and the threads
//! that send and receive audio.

use super::audio::{self, FRAME, Mixer};
use super::crypto::{self, Cipher};
use super::{Controls, JoinInfo, Media, StreamEvent, VoiceEvent, emit};
use crate::video::{self, Depacketizer, H264Decoder, H264Encoder, capture::Capture};
use davey::{DaveSession, MediaType, ProposalsOperationType};
use futures_util::{SinkExt, StreamExt};
use rand_core::RngCore;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::net::UdpSocket;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::time::{sleep_until, timeout};
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const OPUS_SILENCE: [u8; 3] = [0xF8, 0xFF, 0xFE];
/// RTP payload types we offer for screen share video.
const H264_PT: u8 = 101;
const H264_RTX_PT: u8 = 102;
/// Largest RTP payload for video, leaving room for headers under a 1200-byte MTU.
const VIDEO_PAYLOAD: usize = 1100;
const DAVE_MARKER: [u8; 2] = [0xFA, 0xFA];

/// State shared by the gateway task and the audio threads.
struct Shared {
    ssrc: u32,
    me: u64,
    cipher: Cipher,
    dave: Mutex<Option<DaveSession>>,
    /// SSRC -> user id, learned from Speaking (op 5).
    users: Mutex<HashMap<u32, u64>>,
    controls: Arc<Controls>,
    stop: AtomicBool,
    capture: Arc<audio::Capture>,
    mixer: Arc<Mixer>,
    /// A screen share connection rather than the call itself: Some(true)
    /// for our own share, Some(false) for one we watch.
    stream: Option<bool>,
    /// Someone new can see our share (a viewer joined, or the end-to-end keys
    /// changed): send a key frame so they get a picture right away.
    want_key: AtomicBool,
}

impl Shared {
    fn connected(&self, e2ee: bool) {
        emit(match self.stream {
            Some(share) => VoiceEvent::Stream { share, ev: StreamEvent::Connected { e2ee } },
            None => VoiceEvent::Connected { e2ee },
        });
    }

    fn problem(&self, p: String) {
        emit(match self.stream {
            Some(share) => VoiceEvent::Stream { share, ev: StreamEvent::Problem(p) },
            None => VoiceEvent::Problem(p),
        });
    }
}

fn rand_u32() -> u32 {
    rand_core::OsRng.next_u32()
}

fn url(endpoint: &str) -> String {
    let base = if endpoint.contains("://") {
        endpoint.trim_end_matches('/').to_owned()
    } else {
        format!("wss://{}", endpoint.trim_end_matches('/'))
    };
    format!("{base}/?v=8")
}

async fn connect(endpoint: &str) -> Result<Ws, String> {
    let connector = tokio_tungstenite::Connector::Rustls(rusdcord_discord::net::tls_config_http1());
    match timeout(Duration::from_secs(15), tokio_tungstenite::connect_async_tls_with_config(url(endpoint), None, false, Some(connector)))
        .await
    {
        Ok(Ok((ws, _))) => Ok(ws),
        Ok(Err(e)) => Err(format!("Couldn't reach the voice server ({e})")),
        Err(_) => Err("The voice server didn't answer".into()),
    }
}

/// One received gateway message: JSON (op, d) or DAVE binary (op, payload).
enum In {
    Json(u8, Value),
    Bin(u8, Vec<u8>),
    Closed(Option<u16>),
}

async fn recv(ws: &mut Ws, seq: &mut i64) -> In {
    loop {
        match ws.next().await {
            Some(Ok(WsMsg::Text(t))) => {
                let Ok(v) = serde_json::from_str::<Value>(&t) else {
                    continue;
                };
                if let Some(s) = v.get("seq").and_then(Value::as_i64) {
                    *seq = s;
                }
                let op = v.get("op").and_then(Value::as_u64).unwrap_or(255) as u8;
                return In::Json(op, v.get("d").cloned().unwrap_or(Value::Null));
            }
            Some(Ok(WsMsg::Binary(b))) => {
                // v8 server binary frames: [seq u16][op u8][payload]
                if b.len() < 3 {
                    continue;
                }
                *seq = u16::from_be_bytes([b[0], b[1]]) as i64;
                return In::Bin(b[2], b[3..].to_vec());
            }
            Some(Ok(WsMsg::Close(f))) => return In::Closed(f.map(|f| u16::from(f.code))),
            Some(Ok(_)) => continue,
            Some(Err(_)) | None => return In::Closed(None),
        }
    }
}

async fn send(ws: &mut Ws, op: u8, d: Value) -> bool {
    ws.send(WsMsg::text(json!({"op": op, "d": d}).to_string())).await.is_ok()
}

async fn send_bin(ws: &mut Ws, op: u8, payload: &[&[u8]]) -> bool {
    let mut b = vec![op];
    for p in payload {
        b.extend_from_slice(p);
    }
    ws.send(WsMsg::binary(b)).await.is_ok()
}

/// IP discovery: ask the voice server what our public address and port are.
fn discover(udp: &UdpSocket, ssrc: u32) -> Result<(String, u16), String> {
    let mut p = [0u8; 74];
    p[0..2].copy_from_slice(&1u16.to_be_bytes());
    p[2..4].copy_from_slice(&70u16.to_be_bytes());
    p[4..8].copy_from_slice(&ssrc.to_be_bytes());
    udp.set_read_timeout(Some(Duration::from_secs(2))).map_err(|e| e.to_string())?;
    for _ in 0..3 {
        udp.send(&p).map_err(|e| format!("UDP send failed: {e}"))?;
        let mut r = [0u8; 74];
        if let Ok(n) = udp.recv(&mut r)
            && n == 74
            && u16::from_be_bytes([r[0], r[1]]) == 2
        {
            let ip = r[8..72].split(|&b| b == 0).next().unwrap_or_default();
            let ip = String::from_utf8_lossy(ip).into_owned();
            let port = u16::from_be_bytes([r[72], r[73]]);
            return Ok((ip, port));
        }
    }
    Err("The voice server didn't answer over UDP (a firewall may be blocking it)".into())
}

/// Runs a call until it ends or `stopped` fires. Returns why it ended.
pub async fn run(info: JoinInfo, controls: Arc<Controls>, media: Media, mut stopped: tokio::sync::oneshot::Receiver<()>) -> String {
    let stream = !matches!(media, Media::Voice);
    let share = matches!(media, Media::Share(_));
    let mut ws = match connect(&info.endpoint).await {
        Ok(ws) => ws,
        Err(e) => return e,
    };
    let mut seq: i64 = -1;
    if !send(
        &mut ws,
        0,
        json!({
            "server_id": info.server_id.to_string(),
            "user_id": info.user_id.to_string(),
            "session_id": info.session_id,
            "token": info.token,
            "max_dave_protocol_version": davey::DAVE_PROTOCOL_VERSION,
            "video": stream,
            "streams": if stream { json!([{"type": "screen", "rid": "100", "quality": 100}]) } else { json!([]) },
        }),
    )
    .await
    {
        return "Couldn't talk to the voice server".into();
    }

    // Hello (op 8) and Ready (op 2), in either order. Anything else is kept for later.
    let mut hello: Option<f64> = None;
    let mut ready: Option<Value> = None;
    let mut early = Vec::new();
    while hello.is_none() || ready.is_none() {
        match timeout(Duration::from_secs(15), recv(&mut ws, &mut seq)).await {
            Ok(In::Json(8, d)) => hello = d.get("heartbeat_interval").and_then(Value::as_f64),
            Ok(In::Json(2, d)) => ready = Some(d),
            Ok(In::Closed(code)) => return closed_reason(code),
            Ok(other) => early.push(other),
            Err(_) => return "The voice server didn't finish connecting".into(),
        }
    }
    let ready = ready.unwrap_or_default();
    let interval = Duration::from_millis(hello.unwrap_or(13_750.0) as u64);
    let ssrc = ready.get("ssrc").and_then(Value::as_u64).unwrap_or(0) as u32;
    let ip = ready.get("ip").and_then(Value::as_str).unwrap_or_default().to_owned();
    let port = ready.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
    let stream0 = ready.get("streams").and_then(|s| s.get(0));
    let video_ssrc = stream0.and_then(|s| s.get("ssrc")).and_then(Value::as_u64).map(|v| v as u32).unwrap_or(ssrc.wrapping_add(1));
    let rtx_ssrc = stream0.and_then(|s| s.get("rtx_ssrc")).and_then(Value::as_u64).map(|v| v as u32).unwrap_or(ssrc.wrapping_add(2));
    let modes: Vec<String> = ready.get("modes").and_then(|m| serde_json::from_value(m.clone()).ok()).unwrap_or_default();
    let Some(mode) = crypto::choose(&modes) else {
        return "The voice server offered no encryption mode rusdcord supports".into();
    };

    let udp = match UdpSocket::bind("0.0.0.0:0").and_then(|u| u.connect((ip.as_str(), port)).map(|_| u)) {
        Ok(u) => u,
        Err(e) => return format!("Couldn't open a UDP socket ({e})"),
    };
    if matches!(media, Media::Watch) {
        // A key frame arrives as a burst of packets; room for a few of them
        // means a busy moment doesn't lose one and freeze the picture.
        let _ = socket2::SockRef::from(&udp).set_recv_buffer_size(4 << 20);
    }
    let (my_ip, my_port) = match tokio::task::spawn_blocking({
        let u = udp.try_clone();
        move || discover(&u.map_err(|e| e.to_string())?, ssrc)
    })
    .await
    {
        Ok(Ok(x)) => x,
        Ok(Err(e)) => return e,
        Err(_) => return "UDP discovery failed".into(),
    };
    let mut select = json!({"protocol": "udp", "data": {"address": my_ip, "port": my_port, "mode": mode}});
    if stream {
        select["codecs"] = json!([
            {"name": "opus", "type": "audio", "priority": 1000, "payload_type": crypto::OPUS_PT},
            {"name": "H264", "type": "video", "priority": 1000, "payload_type": H264_PT, "rtx_payload_type": H264_RTX_PT, "encode": true, "decode": true},
        ]);
    }
    if !send(&mut ws, 1, select).await {
        return "Couldn't talk to the voice server".into();
    }

    // Session Description (op 4): the transport key and the DAVE version.
    let desc = loop {
        match timeout(Duration::from_secs(15), recv(&mut ws, &mut seq)).await {
            Ok(In::Json(4, d)) => break d,
            Ok(In::Closed(code)) => return closed_reason(code),
            Ok(other) => early.push(other),
            Err(_) => return "The voice server didn't send the session key".into(),
        }
    };
    let key: Vec<u8> = desc.get("secret_key").and_then(|k| serde_json::from_value(k.clone()).ok()).unwrap_or_default();
    let Some(cipher) = Cipher::new(mode, &key) else {
        return "The voice server sent a bad session key".into();
    };
    let dave_version = desc.get("dave_protocol_version").and_then(Value::as_u64).unwrap_or(0) as u16;

    let shared = Arc::new(Shared {
        ssrc,
        me: info.user_id,
        cipher,
        dave: Mutex::new(None),
        users: Mutex::new(HashMap::new()),
        controls,
        stop: AtomicBool::new(false),
        capture: Arc::new(audio::Capture::default()),
        mixer: Arc::new(Mixer::default()),
        stream: stream.then_some(share),
        want_key: AtomicBool::new(false),
    });
    *shared.mixer.volume.lock().unwrap() = 1.0;

    let mut gw = Gateway { shared: shared.clone(), info: info.clone(), recognized: HashSet::new(), dave_version };
    if dave_version > 0 && !gw.new_dave_session(&mut ws).await {
        return "Couldn't set up end-to-end encryption".into();
    }

    // The media threads: audio for a call, video for a screen share.
    let (speak_tx, mut speak_rx) = unbounded_channel::<bool>();
    let (end_tx, mut end_rx) = unbounded_channel::<String>();
    let mut threads = Vec::new();
    let mut devices = None;
    let spawn = |name: &str, f: Box<dyn FnOnce(UdpSocket) + Send>| {
        let u = udp.try_clone();
        std::thread::Builder::new().name(name.into()).spawn(move || {
            if let Ok(u) = u {
                f(u)
            }
        })
    };
    match media {
        Media::Voice => {
            let (d, problems) = audio::open(shared.capture.clone(), shared.mixer.clone());
            devices = Some(d);
            for p in problems {
                shared.problem(p);
            }
            let s = shared.clone();
            threads.push(spawn("voice-tx", Box::new(move |u| send_loop(s, u, speak_tx))));
            let s = shared.clone();
            threads.push(spawn("voice-rx", Box::new(move |u| recv_loop(s, u))));
        }
        Media::Share(cap) => {
            let (w, h) = cap.size;
            let fps = cap.fps.round().max(1.0) as u32;
            let _ = send(
                &mut ws,
                12,
                json!({
                    "audio_ssrc": ssrc, "video_ssrc": video_ssrc, "rtx_ssrc": rtx_ssrc,
                    "streams": [{
                        "type": "video", "rid": "100", "ssrc": video_ssrc, "rtx_ssrc": rtx_ssrc, "active": true, "quality": 100,
                        "max_bitrate": video::bitrate_for(w, h, cap.fps), "max_framerate": fps,
                        "max_resolution": {"type": "fixed", "width": w, "height": h},
                    }],
                }),
            )
            .await;
            let _ = send(&mut ws, 5, json!({"speaking": 2, "delay": 0, "ssrc": ssrc})).await;
            let s = shared.clone();
            threads.push(spawn("video-tx", Box::new(move |u| video_send_loop(s, u, cap, video_ssrc, end_tx))));
            let s = shared.clone();
            threads.push(spawn("video-fb", Box::new(move |u| key_request_loop(s, u, video_ssrc))));
        }
        Media::Watch => {
            let s = shared.clone();
            threads.push(spawn("video-rx", Box::new(move |u| video_recv_loop(s, u))));
        }
    }

    for m in early {
        gw.handle(&mut ws, m).await;
    }
    shared.connected(gw.e2ee());

    let reason = loop {
        let mut next_beat = tokio::time::Instant::now() + interval;
        let ended = loop {
            tokio::select! {
                _ = &mut stopped => {
                    let _ = ws.close(None).await;
                    break Some("Disconnected".to_owned());
                }
                _ = sleep_until(next_beat) => {
                    next_beat += interval;
                    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
                    if !send(&mut ws, 3, json!({"t": t, "seq_ack": seq})).await {
                        break None;
                    }
                }
                Some(r) = end_rx.recv() => {
                    let _ = ws.close(None).await;
                    break Some(r);
                }
                Some(on) = speak_rx.recv() => {
                    let _ = send(&mut ws, 5, json!({"speaking": if on { 1 } else { 0 }, "delay": 0, "ssrc": ssrc})).await;
                }
                m = recv(&mut ws, &mut seq) => {
                    match m {
                        In::Closed(code) => {
                            if let Some(c) = code && !resumable(c) {
                                break Some(closed_reason(Some(c)));
                            }
                            break None;
                        }
                        m => {
                            let was = gw.e2ee();
                            gw.handle(&mut ws, m).await;
                            if gw.e2ee() != was {
                                gw.shared.connected(gw.e2ee());
                            }
                        }
                    }
                }
            }
        };
        if let Some(r) = ended {
            break r;
        }
        // The socket dropped: try to resume a few times; media keeps flowing meanwhile.
        match resume(&info, seq, &mut stopped).await {
            Ok(new) => ws = new,
            Err(r) => break r,
        }
    };

    shared.stop.store(true, Ordering::Relaxed);
    shared.capture.ready.notify_all();
    for t in threads.into_iter().flatten() {
        let _ = t.join();
    }
    drop(devices);
    reason
}

async fn resume(info: &JoinInfo, seq: i64, stopped: &mut tokio::sync::oneshot::Receiver<()>) -> Result<Ws, String> {
    for attempt in 0..5u64 {
        if stopped.try_recv().is_ok() {
            return Err("Disconnected".into());
        }
        tokio::time::sleep(Duration::from_millis(500 * attempt)).await;
        let Ok(mut ws) = connect(&info.endpoint).await else {
            continue;
        };
        let mut s = seq;
        if !send(
            &mut ws,
            7,
            json!({"server_id": info.server_id.to_string(), "session_id": info.session_id, "token": info.token, "seq_ack": seq}),
        )
        .await
        {
            continue;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            match timeout(Duration::from_secs(10), recv(&mut ws, &mut s)).await {
                Ok(In::Json(9, _)) => return Ok(ws),
                Ok(In::Closed(Some(c))) if !resumable(c) => return Err(closed_reason(Some(c))),
                Ok(In::Closed(_)) | Err(_) => break,
                Ok(_) => {}
            }
        }
    }
    Err("Lost the connection to the voice server".into())
}

fn resumable(code: u16) -> bool {
    !matches!(code, 1000 | 4004 | 4006 | 4009 | 4011 | 4012 | 4014 | 4016)
}

fn closed_reason(code: Option<u16>) -> String {
    match code {
        Some(4014) => "You were disconnected from the call".into(),
        Some(4004) => "The voice server rejected the login".into(),
        Some(4006) => "The voice session expired".into(),
        Some(4011) => "The voice server wasn't found".into(),
        Some(4016) => "The voice server didn't accept the encryption mode".into(),
        Some(c) => format!("The voice server closed the connection ({c})"),
        None => "Lost the connection to the voice server".into(),
    }
}

/// Gateway-side state: who is in the call, and the DAVE handshake.
struct Gateway {
    shared: Arc<Shared>,
    info: JoinInfo,
    recognized: HashSet<u64>,
    dave_version: u16,
}

impl Gateway {
    fn e2ee(&self) -> bool {
        self.dave_version > 0 && self.shared.dave.lock().unwrap().as_ref().is_some_and(|s| s.is_ready())
    }

    fn expected(&self) -> Vec<u64> {
        self.recognized.iter().copied().chain([self.info.user_id]).collect()
    }

    /// Starts (or restarts) a DAVE session and sends our key package (op 26).
    async fn new_dave_session(&mut self, ws: &mut Ws) -> bool {
        let Some(v) = NonZeroU16::new(self.dave_version) else {
            return true;
        };
        let kp = {
            let mut g = self.shared.dave.lock().unwrap();
            let ok = match g.as_mut() {
                Some(s) => s.reinit(v, self.info.user_id, self.info.channel_id, None).is_ok(),
                None => match DaveSession::new(v, self.info.user_id, self.info.channel_id, None) {
                    Ok(s) => {
                        *g = Some(s);
                        true
                    }
                    Err(_) => false,
                },
            };
            if !ok {
                return false;
            }
            g.as_mut().and_then(|s| s.create_key_package().ok())
        };
        match kp {
            Some(kp) => send_bin(ws, 26, &[&kp]).await,
            None => false,
        }
    }

    async fn transition_ready(&self, ws: &mut Ws, transition_id: u16) {
        if transition_id != 0 {
            send(ws, 23, json!({"transition_id": transition_id})).await;
        }
    }

    fn prepare(&self, transition_id: u16, version: u16) {
        if let Some(s) = self.shared.dave.lock().unwrap().as_mut() {
            let _ = s.prepare_transition(transition_id, version);
        }
    }

    /// We're in the end-to-end group, by a commit or a welcome. The keys just
    /// changed, so a screen share sends a key frame that everyone can decode.
    async fn joined_group(&mut self, ws: &mut Ws, tid: u16) {
        self.shared.want_key.store(true, Ordering::Relaxed);
        self.prepare(tid, self.dave_version);
        self.transition_ready(ws, tid).await;
    }

    async fn invalid(&mut self, ws: &mut Ws, transition_id: u16) {
        send(ws, 31, json!({"transition_id": transition_id})).await;
        self.new_dave_session(ws).await;
    }

    async fn handle(&mut self, ws: &mut Ws, m: In) {
        let id = |d: &Value, k: &str| d.get(k).and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_u64()));
        match m {
            In::Json(5, d) => {
                // Speaking: maps another user's SSRC to their id.
                if let (Some(user), Some(ssrc)) = (id(&d, "user_id"), d.get("ssrc").and_then(Value::as_u64)) {
                    self.shared.users.lock().unwrap().insert(ssrc as u32, user);
                    self.recognized.insert(user);
                }
            }
            In::Json(12, d) => {
                // Video: someone's audio/video SSRCs (how we know whose stream a packet is).
                if let Some(user) = id(&d, "user_id") {
                    let mut users = self.shared.users.lock().unwrap();
                    for k in ["audio_ssrc", "video_ssrc", "rtx_ssrc"] {
                        if let Some(v) = d.get(k).and_then(Value::as_u64).filter(|v| *v != 0) {
                            users.insert(v as u32, user);
                        }
                    }
                    for st in d.get("streams").and_then(Value::as_array).into_iter().flatten() {
                        if let Some(v) = st.get("ssrc").and_then(Value::as_u64).filter(|v| *v != 0) {
                            users.insert(v as u32, user);
                        }
                    }
                    self.recognized.insert(user);
                }
            }
            In::Json(11, d) => {
                self.shared.want_key.store(true, Ordering::Relaxed);
                if let Some(ids) = d.get("user_ids").and_then(Value::as_array) {
                    self.recognized.extend(ids.iter().filter_map(|v| v.as_str().and_then(|s| s.parse::<u64>().ok())));
                }
            }
            In::Json(13, d) => {
                if let Some(user) = id(&d, "user_id") {
                    self.recognized.remove(&user);
                    let mut users = self.shared.users.lock().unwrap();
                    let gone: Vec<u32> = users.iter().filter(|(_, u)| **u == user).map(|(s, _)| *s).collect();
                    for s in gone {
                        users.remove(&s);
                        self.shared.mixer.remove(s);
                    }
                    emit(VoiceEvent::Speaking(user, false));
                }
            }
            // DAVE: prepare / execute a protocol transition.
            In::Json(21, d) => {
                let tid = d.get("transition_id").and_then(Value::as_u64).unwrap_or(0) as u16;
                let v = d.get("protocol_version").and_then(Value::as_u64).unwrap_or(0) as u16;
                self.prepare(tid, v);
                if tid == 0 {
                    self.dave_version = v;
                }
                self.transition_ready(ws, tid).await;
            }
            In::Json(22, d) => {
                let tid = d.get("transition_id").and_then(Value::as_u64).unwrap_or(0) as u16;
                if let Some(s) = self.shared.dave.lock().unwrap().as_mut() {
                    let _ = s.execute_transition(tid);
                    self.shared.want_key.store(true, Ordering::Relaxed);
                    self.dave_version = s.protocol_version().get();
                }
            }
            In::Json(24, d) => {
                // Prepare epoch: epoch 1 means a new group; start over with a fresh key package.
                let v = d.get("protocol_version").and_then(Value::as_u64).unwrap_or(0) as u16;
                if d.get("epoch").and_then(Value::as_u64) == Some(1) {
                    self.dave_version = v;
                    self.new_dave_session(ws).await;
                }
            }
            In::Bin(25, p) => {
                if let Some(s) = self.shared.dave.lock().unwrap().as_mut() {
                    let _ = s.set_external_sender(&p);
                }
            }
            In::Bin(27, p) if !p.is_empty() => {
                let op = if p[0] == 1 { ProposalsOperationType::REVOKE } else { ProposalsOperationType::APPEND };
                let expected = self.expected();
                let cw = self
                    .shared
                    .dave
                    .lock()
                    .unwrap()
                    .as_mut()
                    .and_then(|s| s.process_proposals(op, &p[1..], Some(&expected)).ok().flatten());
                if let Some(cw) = cw {
                    let welcome = cw.welcome.unwrap_or_default();
                    send_bin(ws, 28, &[&cw.commit, &welcome]).await;
                }
            }
            In::Bin(29, p) if p.len() >= 2 => {
                let tid = u16::from_be_bytes([p[0], p[1]]);
                let r = self.shared.dave.lock().unwrap().as_mut().map(|s| s.process_commit(&p[2..]));
                match r {
                    Some(Ok(true)) => self.joined_group(ws, tid).await,
                    Some(Err(_)) => self.invalid(ws, tid).await,
                    _ => {}
                }
            }
            In::Bin(30, p) if p.len() >= 2 => {
                let tid = u16::from_be_bytes([p[0], p[1]]);
                let expected = self.expected();
                let r = self.shared.dave.lock().unwrap().as_mut().map(|s| s.process_welcome(&p[2..], Some(&expected)));
                match r {
                    Some(Ok(())) => self.joined_group(ws, tid).await,
                    Some(Err(_)) => self.invalid(ws, tid).await,
                    None => {}
                }
            }
            _ => {}
        }
    }
}

/// Root-mean-square level of a frame.
fn level(frame: &[f32]) -> f32 {
    (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt()
}

/// Above this level (about -46 dBFS) counts as talking.
const VOICE_LEVEL: f32 = 0.005;
/// Keep sending for 300 ms after the voice drops, so words aren't clipped.
const HANGOVER: u32 = 15;

fn send_loop(s: Arc<Shared>, udp: UdpSocket, speak: UnboundedSender<bool>) {
    let Ok(mut enc) = opus::Encoder::new(audio::RATE, opus::Channels::Mono, opus::Application::Voip) else {
        return;
    };
    let _ = enc.set_bitrate(opus::Bitrate::Bits(64_000));
    let _ = enc.set_inband_fec(true);
    let _ = enc.set_packet_loss_perc(5);
    let mut seq = rand_u32() as u16;
    let mut ts = rand_u32();
    let mut nonce = rand_u32();
    let mut frame = [0f32; FRAME];
    let mut opus_buf = [0u8; 1275];
    let mut pkt = Vec::with_capacity(1500);
    let mut e2e = Vec::with_capacity(1500);
    let mut speaking = false;
    let mut hang = 0u32;
    let mut denoiser = super::denoise::Denoiser::default();

    let mut send_payload = |payload: &[u8], seq: &mut u16, ts: u32, pkt: &mut Vec<u8>| {
        let h = crypto::rtp_header(*seq, ts, s.ssrc);
        if s.cipher.seal(&h, payload, nonce, pkt) {
            let _ = udp.send(pkt);
        }
        nonce = nonce.wrapping_add(1);
        *seq = seq.wrapping_add(1);
    };

    while !s.stop.load(Ordering::Relaxed) {
        if !s.capture.take_frame(&mut frame, Duration::from_millis(100)) {
            continue;
        }
        // Before the level check, so fan noise alone doesn't count as talking.
        denoiser.process(&mut frame);
        ts = ts.wrapping_add(FRAME as u32);
        let quiet = s.controls.muted() || s.controls.deafened();
        if !quiet && level(&frame) > VOICE_LEVEL {
            hang = HANGOVER;
        } else {
            hang = hang.saturating_sub(1);
        }
        let talking = hang > 0 && !quiet;
        if talking && !speaking {
            speaking = true;
            let _ = speak.send(true);
            emit(VoiceEvent::Speaking(s.me, true));
        }
        if talking {
            let Ok(n) = enc.encode_float(&frame, &mut opus_buf) else {
                continue;
            };
            let opus = &opus_buf[..n];
            let mut dave = s.dave.lock().unwrap();
            let payload: &[u8] = match dave.as_mut() {
                Some(d) if d.is_ready() => match d.encrypt_into(MediaType::AUDIO, davey::Codec::OPUS, opus, &mut e2e) {
                    Ok(()) => &e2e,
                    Err(_) => continue,
                },
                _ => opus,
            };
            send_payload(payload, &mut seq, ts, &mut pkt);
        } else if speaking {
            // Five silence frames tell receivers the voice stopped (no fade-out glitch).
            for _ in 0..5 {
                send_payload(&OPUS_SILENCE, &mut seq, ts, &mut pkt);
                ts = ts.wrapping_add(FRAME as u32);
            }
            speaking = false;
            let _ = speak.send(false);
            emit(VoiceEvent::Speaking(s.me, false));
        }
    }
}

struct Peer {
    dec: opus::Decoder,
    last_seq: Option<u16>,
    last_voice: Instant,
    talking: bool,
}

fn recv_loop(s: Arc<Shared>, udp: UdpSocket) {
    let _ = udp.set_read_timeout(Some(Duration::from_millis(100)));
    let mut buf = [0u8; 2048];
    let mut pcm = vec![0f32; 5760 * 2];
    let mut peers: HashMap<u32, Peer> = HashMap::new();
    while !s.stop.load(Ordering::Relaxed) {
        let got = udp.recv(&mut buf);
        // Speaking indicators: a peer silent for 300 ms stopped talking.
        for (ssrc, p) in peers.iter_mut() {
            if p.talking && p.last_voice.elapsed() > Duration::from_millis(300) {
                p.talking = false;
                if let Some(u) = s.users.lock().unwrap().get(ssrc) {
                    emit(VoiceEvent::Speaking(*u, false));
                }
            }
        }
        let Ok(n) = got else { continue };
        let Some((seq, ssrc)) = crypto::rtp_ids(&buf[..n]) else {
            continue;
        };
        if ssrc == s.ssrc {
            continue;
        }
        let Some(range) = s.cipher.open(&mut buf[..n]) else {
            continue;
        };
        let media = &buf[range];
        if media == OPUS_SILENCE {
            continue;
        }
        let user = s.users.lock().unwrap().get(&ssrc).copied();
        let plain: Vec<u8>;
        let opus: &[u8] = {
            let mut dave = s.dave.lock().unwrap();
            let encrypted = media.ends_with(&DAVE_MARKER);
            match (dave.as_mut(), user) {
                (Some(d), Some(u)) if encrypted => match d.decrypt(u, MediaType::AUDIO, media) {
                    Ok(p) => {
                        plain = p;
                        &plain
                    }
                    Err(_) => continue,
                },
                // An E2EE frame from someone we can't place yet: can't decrypt it.
                (Some(_), None) if encrypted => continue,
                (Some(d), Some(u)) if !d.can_passthrough(u) && d.is_ready() => continue,
                _ => media,
            }
        };
        let peer = match peers.entry(ssrc) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => match opus::Decoder::new(audio::RATE, opus::Channels::Stereo) {
                Ok(dec) => e.insert(Peer { dec, last_seq: None, last_voice: Instant::now(), talking: false }),
                Err(_) => continue,
            },
        };
        // Late or duplicate packet: drop it.
        if let Some(last) = peer.last_seq {
            let d = seq.wrapping_sub(last);
            if d == 0 || d > 0x8000 {
                continue;
            }
            // Up to 3 lost frames: let Opus conceal them.
            if (2..=4).contains(&d) && !s.controls.deafened() {
                for _ in 1..d {
                    if let Ok(k) = peer.dec.decode_float(&[], &mut pcm, false) {
                        s.mixer.push(ssrc, &pcm[..k * 2]);
                    }
                }
            }
        }
        peer.last_seq = Some(seq);
        peer.last_voice = Instant::now();
        if !peer.talking {
            peer.talking = true;
            if let Some(u) = user {
                emit(VoiceEvent::Speaking(u, true));
            }
        }
        if s.controls.deafened() {
            continue;
        }
        if let Ok(k) = peer.dec.decode_float(opus, &mut pcm, false) {
            s.mixer.push(ssrc, &pcm[..k * 2]);
        }
    }
}

/// Captures, encodes and sends our screen.
fn video_send_loop(s: Arc<Shared>, udp: UdpSocket, cap: Capture, ssrc: u32, ended: UnboundedSender<String>) {
    let mut enc: Option<H264Encoder> = None;
    let mut seq = rand_u32() as u16;
    let ts0 = rand_u32();
    let mut nonce = rand_u32();
    let start = Instant::now();
    let mut pkt = Vec::with_capacity(1500);
    let mut e2e = Vec::with_capacity(256 * 1024);
    let mut last_key = Instant::now();
    while !s.stop.load(Ordering::Relaxed) {
        if let Some(why) = cap.slot.ended.lock().unwrap().take() {
            let _ = ended.send(why);
            return;
        }
        let Some(frame) = cap.slot.take(Duration::from_millis(100)) else {
            continue;
        };
        let mut key = false;
        if enc.as_ref().is_none_or(|e| e.w != frame.w || e.h != frame.h) {
            match H264Encoder::new(frame.w, frame.h, cap.fps) {
                Ok(e) => enc = Some(e),
                Err(e) => {
                    let _ = ended.send(e);
                    return;
                }
            }
            key = true;
        }
        // A fresh key frame now and then, in case one was lost on the way,
        // and soon after a new viewer arrives (at most one a second).
        let asked = last_key.elapsed() > Duration::from_secs(1) && s.want_key.swap(false, Ordering::Relaxed);
        if asked || last_key.elapsed() > Duration::from_secs(10) {
            key = true;
        }
        if key {
            last_key = Instant::now();
        }
        let Some(e) = enc.as_mut() else { continue };
        let Some(au) = e.encode(&frame, key, start.elapsed().as_millis() as u64) else {
            continue;
        };
        let payload: &[u8] = {
            let mut dave = s.dave.lock().unwrap();
            match dave.as_mut() {
                Some(d) if d.is_ready() => match d.encrypt_into(MediaType::VIDEO, davey::Codec::H264, au, &mut e2e) {
                    Ok(()) => &e2e,
                    Err(_) => continue,
                },
                _ => au,
            }
        };
        let ts = ts0.wrapping_add((start.elapsed().as_secs_f64() * 90_000.0) as u32);
        let parts = video::packetize(payload, VIDEO_PAYLOAD);
        let last = parts.len().saturating_sub(1);
        for (k, part) in parts.iter().enumerate() {
            let h = crypto::rtp_header_pt(H264_PT, k == last, seq, ts, ssrc);
            if s.cipher.seal(&h, part, nonce, &mut pkt) {
                let _ = udp.send(&pkt);
            }
            nonce = nonce.wrapping_add(1);
            seq = seq.wrapping_add(1);
            // Spread a big key frame out a little so it isn't dropped in one burst.
            if k % 32 == 31 {
                std::thread::sleep(Duration::from_micros(500));
            }
        }
    }
}

/// Listens for viewers asking for a key frame (RTCP PLI or FIR), e.g. after
/// they lost a packet, so their picture comes back right away.
fn key_request_loop(s: Arc<Shared>, udp: UdpSocket, video_ssrc: u32) {
    let _ = udp.set_read_timeout(Some(Duration::from_millis(100)));
    let mut buf = [0u8; 1500];
    while !s.stop.load(Ordering::Relaxed) {
        let Ok(n) = udp.recv(&mut buf) else { continue };
        let pkt = &mut buf[..n];
        if !crypto::is_rtcp(pkt) {
            continue;
        }
        let Some(body) = s.cipher.open(pkt) else {
            continue;
        };
        if crypto::key_frame_request(pkt, body) == Some(video_ssrc) {
            s.want_key.store(true, Ordering::Relaxed);
        }
    }
}

struct Viewer {
    dep: Depacketizer,
    dec: H264Decoder,
    /// When we last asked this sender for a key frame.
    asked: Option<Instant>,
}

/// Receives, decrypts and decodes a stream we watch.
fn video_recv_loop(s: Arc<Shared>, udp: UdpSocket) {
    let _ = udp.set_read_timeout(Some(Duration::from_millis(100)));
    let mut buf = vec![0u8; 2048];
    let mut viewers: HashMap<u32, Viewer> = HashMap::new();
    let mut nonce = rand_u32();
    let mut out = Vec::with_capacity(64);
    let mut warned = false;
    while !s.stop.load(Ordering::Relaxed) {
        let Ok(n) = udp.recv(&mut buf) else { continue };
        let Some(rtp) = crypto::rtp_parse(&buf[..n]) else {
            continue;
        };
        if rtp.pt != H264_PT || rtp.ssrc == s.ssrc {
            continue;
        }
        let Some(range) = s.cipher.open(&mut buf[..n]) else {
            continue;
        };
        let v = match viewers.entry(rtp.ssrc) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => match H264Decoder::new() {
                Ok(dec) => e.insert(Viewer { dep: Depacketizer::new(), dec, asked: None }),
                Err(err) => {
                    if !warned {
                        warned = true;
                        s.problem(err);
                    }
                    continue;
                }
            },
        };
        let au = v.dep.push(rtp.seq, rtp.ts, rtp.marker, &buf[range]);
        // Lost our place: ask for a key frame (again every half second until one comes).
        if v.dep.need_key && v.asked.is_none_or(|t| t.elapsed() > Duration::from_millis(500)) {
            v.asked = Some(Instant::now());
            let (h, media) = crypto::pli(s.ssrc, rtp.ssrc);
            if s.cipher.seal(&h, &media, nonce, &mut out) {
                let _ = udp.send(&out);
            }
            nonce = nonce.wrapping_add(1);
        }
        let Some(au) = au else { continue };
        let user = s.users.lock().unwrap().get(&rtp.ssrc).copied();
        let plain: Vec<u8>;
        let au: &[u8] = {
            let mut dave = s.dave.lock().unwrap();
            let encrypted = au.ends_with(&DAVE_MARKER);
            match (dave.as_mut(), user) {
                (Some(d), Some(u)) if encrypted => match d.decrypt(u, MediaType::VIDEO, &au) {
                    Ok(p) => {
                        plain = p;
                        &plain
                    }
                    Err(_) => {
                        v.dep.need_key = true;
                        continue;
                    }
                },
                (Some(_), None) if encrypted => continue,
                (Some(d), Some(u)) if !d.can_passthrough(u) && d.is_ready() => continue,
                _ => &au,
            }
        };
        if let Some(picture) = v.dec.decode(au, super::wants_frame().then(super::view_size)) {
            super::publish(picture);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_urls() {
        assert_eq!(url("c-fra01.discord.media:443"), "wss://c-fra01.discord.media:443/?v=8");
        assert_eq!(url("ws://127.0.0.1:8766"), "ws://127.0.0.1:8766/?v=8");
    }
}
