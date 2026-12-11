//! The voice gateway connection, UDP setup, DAVE handshake, and the threads
//! that send and receive audio.

use super::audio::{self, Capture, Mixer, FRAME};
use super::crypto::{self, Cipher};
use super::{emit, Controls, JoinInfo, VoiceEvent};
use davey::{DaveSession, MediaType, ProposalsOperationType};
use futures_util::{SinkExt, StreamExt};
use rand_core::RngCore;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::net::UdpSocket;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::time::{sleep_until, timeout};
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const OPUS_SILENCE: [u8; 3] = [0xF8, 0xFF, 0xFE];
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
    capture: Arc<Capture>,
    mixer: Arc<Mixer>,
}

fn rand_u32() -> u32 {
    rand_core::OsRng.next_u32()
}

fn url(endpoint: &str) -> String {
    let base = if endpoint.contains("://") { endpoint.trim_end_matches('/').to_owned() } else { format!("wss://{}", endpoint.trim_end_matches('/')) };
    format!("{base}/?v=8")
}

async fn connect(endpoint: &str) -> Result<Ws, String> {
    let connector = tokio_tungstenite::Connector::Rustls(crate::net::tls_config_http1());
    match timeout(Duration::from_secs(15), tokio_tungstenite::connect_async_tls_with_config(url(endpoint), None, false, Some(connector))).await {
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
                let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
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
pub async fn run(info: JoinInfo, controls: Arc<Controls>, mut stopped: tokio::sync::oneshot::Receiver<()>) -> String {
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
    let modes: Vec<String> = ready.get("modes").and_then(|m| serde_json::from_value(m.clone()).ok()).unwrap_or_default();
    let Some(mode) = crypto::choose(&modes) else {
        return "The voice server offered no encryption mode rusdcord supports".into();
    };

    let udp = match UdpSocket::bind("0.0.0.0:0").and_then(|u| u.connect((ip.as_str(), port)).map(|_| u)) {
        Ok(u) => u,
        Err(e) => return format!("Couldn't open a UDP socket ({e})"),
    };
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
    if !send(&mut ws, 1, json!({"protocol": "udp", "data": {"address": my_ip, "port": my_port, "mode": mode}})).await {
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
        capture: Arc::new(Capture::default()),
        mixer: Arc::new(Mixer::default()),
    });
    *shared.mixer.volume.lock().unwrap() = 1.0;

    let mut gw = Gateway { shared: shared.clone(), info: info.clone(), recognized: HashSet::new(), dave_version };
    if dave_version > 0 && !gw.new_dave_session(&mut ws).await {
        return "Couldn't set up end-to-end encryption".into();
    }

    // Audio devices and the media threads.
    let (devices, problems) = audio::open(shared.capture.clone(), shared.mixer.clone());
    for p in problems {
        emit(VoiceEvent::Problem(p));
    }
    let (speak_tx, mut speak_rx) = unbounded_channel::<bool>();
    let tx_thread = {
        let s = shared.clone();
        let u = udp.try_clone();
        std::thread::Builder::new().name("voice-tx".into()).spawn(move || {
            if let Ok(u) = u {
                send_loop(s, u, speak_tx)
            }
        })
    };
    let rx_thread = {
        let s = shared.clone();
        let u = udp.try_clone();
        std::thread::Builder::new().name("voice-rx".into()).spawn(move || {
            if let Ok(u) = u {
                recv_loop(s, u)
            }
        })
    };

    for m in early {
        gw.handle(&mut ws, m).await;
    }
    emit(VoiceEvent::Connected { e2ee: gw.e2ee() });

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
                                emit(VoiceEvent::Connected { e2ee: gw.e2ee() });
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
    if let Ok(t) = tx_thread {
        let _ = t.join();
    }
    if let Ok(t) = rx_thread {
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
        let Ok(mut ws) = connect(&info.endpoint).await else { continue };
        let mut s = seq;
        if !send(&mut ws, 7, json!({"server_id": info.server_id.to_string(), "session_id": info.session_id, "token": info.token, "seq_ack": seq})).await {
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
        let Some(v) = NonZeroU16::new(self.dave_version) else { return true };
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
            In::Json(11, d) => {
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
                let cw = self.shared.dave.lock().unwrap().as_mut().and_then(|s| s.process_proposals(op, &p[1..], Some(&expected)).ok().flatten());
                if let Some(cw) = cw {
                    let welcome = cw.welcome.unwrap_or_default();
                    send_bin(ws, 28, &[&cw.commit, &welcome]).await;
                }
            }
            In::Bin(29, p) if p.len() >= 2 => {
                let tid = u16::from_be_bytes([p[0], p[1]]);
                let r = self.shared.dave.lock().unwrap().as_mut().map(|s| s.process_commit(&p[2..]));
                match r {
                    Some(Ok(true)) => {
                        self.prepare(tid, self.dave_version);
                        self.transition_ready(ws, tid).await;
                    }
                    Some(Err(_)) => self.invalid(ws, tid).await,
                    _ => {}
                }
            }
            In::Bin(30, p) if p.len() >= 2 => {
                let tid = u16::from_be_bytes([p[0], p[1]]);
                let expected = self.expected();
                let r = self.shared.dave.lock().unwrap().as_mut().map(|s| s.process_welcome(&p[2..], Some(&expected)));
                match r {
                    Some(Ok(())) => {
                        self.prepare(tid, self.dave_version);
                        self.transition_ready(ws, tid).await;
                    }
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
    let Ok(mut enc) = opus::Encoder::new(audio::RATE, opus::Channels::Mono, opus::Application::Voip) else { return };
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
            let Ok(n) = enc.encode_float(&frame, &mut opus_buf) else { continue };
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
        let Some((seq, ssrc)) = crypto::rtp_ids(&buf[..n]) else { continue };
        if ssrc == s.ssrc {
            continue;
        }
        let Some(range) = s.cipher.open(&mut buf[..n]) else { continue };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_urls() {
        assert_eq!(url("c-fra01.discord.media:443"), "wss://c-fra01.discord.media:443/?v=8");
        assert_eq!(url("ws://127.0.0.1:8766"), "ws://127.0.0.1:8766/?v=8");
    }
}
