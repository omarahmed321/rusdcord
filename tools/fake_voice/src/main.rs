//! fake_voice WS_PORT UDP_PORT [dave=1|0] [CHANNEL_ID]
//!
//! Accepts any number of clients on one channel. Relays RTP between them
//! (decrypting with the sender's transport key, re-encrypting per receiver),
//! and plays Discord's role in DAVE: external sender, proposals, commit
//! announcements, welcomes and transitions. The voice token must be "voice-token".

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::Aes256Gcm;
use futures_util::{SinkExt, StreamExt};
use openmls::prelude::{tls_codec::Deserialize as _, tls_codec::Serialize as _, *};
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use rand::RngCore;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio_tungstenite::tungstenite::Message as WsMsg;

enum Out {
    Json(u8, Value),
    Bin(u8, Vec<u8>),
}

struct Client {
    user: u64,
    ssrc: u32,
    /// The last video announcement (op 12) this client sent, for late joiners.
    video: Option<Value>,
    key: Option<Aes256Gcm>,
    addr: Option<SocketAddr>,
    tx: UnboundedSender<Out>,
    key_package: Option<Vec<u8>>,
}

struct Dave {
    provider: OpenMlsRustCrypto,
    signer: SignatureKeyPair,
    sender: ExternalSender,
    epoch: u64,
    /// Users in the established group (the first member counts once alone).
    members: HashSet<u64>,
    committer: Option<u64>,
    /// transition id -> (the change, users still to say ready)
    pending: HashMap<u16, (Change, HashSet<u64>)>,
    next_tid: u16,
    /// Changes waiting while a transition is in flight.
    queue: Vec<Change>,
    /// Proposals are out for this change; the first commit back wins, like Discord's gateway.
    current: Option<Change>,
    /// Each member's leaf in the MLS tree (new members take the lowest free one).
    leaves: HashMap<u64, u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    Add(u64),
    Remove(u64),
}

struct State {
    clients: HashMap<u64, Client>,
    next_ssrc: u32,
    dave: Option<Dave>,
    channel: u64,
}

type S = Arc<Mutex<State>>;

fn log(s: impl AsRef<str>) {
    eprintln!("[fake_voice] {}", s.as_ref());
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let ws_port: u16 = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(8766);
    let udp_port: u16 = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(8767);
    let dave_on = args.get(3).map(|a| a != "dave=0").unwrap_or(true);
    // The voice channel's id: DAVE uses it as the MLS group id.
    let channel: u64 = args.get(4).and_then(|a| a.parse().ok()).unwrap_or(555);
    let dave = dave_on.then(|| {
        let cs = Ciphersuite::MLS_128_DHKEMP256_AES128GCM_SHA256_P256;
        let signer = SignatureKeyPair::new(cs.signature_algorithm()).unwrap();
        let sender = ExternalSender::new(signer.public().into(), BasicCredential::new(vec![0x00, 0x01, 0x01, 0x00]).into());
        Dave { provider: OpenMlsRustCrypto::default(), signer, sender, epoch: 0, members: HashSet::new(), committer: None, pending: HashMap::new(), next_tid: 1, queue: Vec::new(), current: None, leaves: HashMap::new() }
    });
    let state: S = Arc::new(Mutex::new(State { clients: HashMap::new(), next_ssrc: 1000, dave, channel }));
    let udp = Arc::new(UdpSocket::bind(("127.0.0.1", udp_port)).await.unwrap());
    tokio::spawn(udp_loop(udp, state.clone()));
    let listener = TcpListener::bind(("127.0.0.1", ws_port)).await.unwrap();
    log(format!("listening ws {ws_port} udp {udp_port} dave={dave_on}"));
    while let Ok((tcp, _)) = listener.accept().await {
        let st = state.clone();
        tokio::spawn(async move {
            if let Ok(ws) = tokio_tungstenite::accept_async(tcp).await {
                client(ws, st, udp_port, dave_on).await;
            }
        });
    }
}

async fn udp_loop(udp: Arc<UdpSocket>, state: S) {
    let mut buf = [0u8; 2048];
    let mut relayed: u64 = 0;
    loop {
        let Ok((n, from)) = udp.recv_from(&mut buf).await else { continue };
        if n == 74 && buf[0..2] == [0, 1] {
            let ssrc = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
            let mut r = [0u8; 74];
            r[0..2].copy_from_slice(&2u16.to_be_bytes());
            r[2..4].copy_from_slice(&70u16.to_be_bytes());
            r[4..8].copy_from_slice(&ssrc.to_be_bytes());
            let ip = from.ip().to_string();
            r[8..8 + ip.len()].copy_from_slice(ip.as_bytes());
            r[72..74].copy_from_slice(&from.port().to_be_bytes());
            let _ = udp.send_to(&r, from).await;
            if let Some(c) = state.lock().unwrap().clients.values_mut().find(|c| owns(c, ssrc)) {
                c.addr = Some(from);
            }
            continue;
        }
        // RTCP (e.g. a viewer asking for a key frame) keeps 8 bytes in the clear, RTP 12.
        let rtcp = (200..=206).contains(&buf[1]);
        let clear = if rtcp { 8 } else { 12 };
        if n < clear + 20 {
            continue;
        }
        let at = if rtcp { 4 } else { 8 };
        let ssrc = u32::from_be_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]);
        let sends: Vec<(Vec<u8>, SocketAddr)> = {
            let st = state.lock().unwrap();
            let Some(src) = st.clients.values().find(|c| owns(c, ssrc)) else { continue };
            let Some(key) = &src.key else { continue };
            // Decrypt: header(12) | ct | tag(16) | nonce(4)
            let mut pkt = buf[..n].to_vec();
            let nonce4: [u8; 4] = pkt[n - 4..].try_into().unwrap();
            let tag: [u8; 16] = pkt[n - 20..n - 4].try_into().unwrap();
            let mut iv = aes_gcm::Nonce::default();
            iv[..4].copy_from_slice(&nonce4);
            let (aad, rest) = pkt.split_at_mut(clear);
            let body = &mut rest[..n - clear - 20];
            if key.decrypt_in_place_detached(&iv, aad, body, aes_gcm::Tag::from_slice(&tag)).is_err() {
                log("bad packet from client");
                continue;
            }
            if rtcp {
                log(format!("rtcp type {} from {ssrc}", buf[1]));
            }
            let header = pkt[..clear].to_vec();
            let plain = pkt[clear..n - 20].to_vec();
            st.clients
                .values()
                .filter(|c| !owns(c, ssrc))
                .filter_map(|c| {
                    let (k, a) = (c.key.as_ref()?, c.addr?);
                    let mut nonce = [0u8; 4];
                    rand::thread_rng().fill_bytes(&mut nonce);
                    let mut iv = aes_gcm::Nonce::default();
                    iv[..4].copy_from_slice(&nonce);
                    let mut body = plain.clone();
                    let t = k.encrypt_in_place_detached(&iv, &header, &mut body).ok()?;
                    let mut out = header.clone();
                    out.extend_from_slice(&body);
                    out.extend_from_slice(&t);
                    out.extend_from_slice(&nonce);
                    Some((out, a))
                })
                .collect()
        };
        for (p, a) in sends {
            let _ = udp.send_to(&p, a).await;
            relayed += 1;
            if relayed % 250 == 1 {
                log(format!("relayed {relayed} packets"));
            }
        }
    }
}

/// Each client gets three SSRCs: audio, video (+1) and video retransmission (+2).
fn owns(c: &Client, ssrc: u32) -> bool {
    (c.ssrc..c.ssrc + 3).contains(&ssrc)
}

fn to_all_but(st: &State, except: u64, out: impl Fn() -> Out) {
    for c in st.clients.values().filter(|c| c.user != except) {
        let _ = c.tx.send(out());
    }
}

/// Proposes adding `joiner` to the group, sending the proposal to the committer.
fn propose(st: &mut State, change: Change) {
    let channel = st.channel;
    let kp = match change {
        Change::Add(joiner) => match st.clients.get(&joiner).and_then(|c| c.key_package.clone()) {
            Some(kp) => Some(kp),
            None => return,
        },
        Change::Remove(_) => None,
    };
    let Some(d) = st.dave.as_mut() else { return };
    if !d.pending.is_empty() || d.current.is_some() {
        d.queue.push(change);
        return;
    }
    let msg = match change {
        Change::Add(joiner) => {
            if d.members.is_empty() || d.committer.is_none() {
                // First one here: their pending group is the group.
                d.committer = Some(joiner);
                d.members.clear();
                d.members.insert(joiner);
                d.leaves.clear();
                d.leaves.insert(joiner, 0);
                d.epoch = 0;
                log(format!("{joiner} starts the group"));
                return;
            }
            let kp = KeyPackageIn::tls_deserialize_exact_bytes(&kp.unwrap()).unwrap().validate(d.provider.crypto(), ProtocolVersion::Mls10).unwrap();
            log(format!("proposing add of {joiner} at epoch {}", d.epoch));
            ExternalProposal::new_add::<OpenMlsRustCrypto>(kp, GroupId::from_slice(&channel.to_be_bytes()), GroupEpoch::from(d.epoch), &d.signer, SenderExtensionIndex::new(0)).unwrap()
        }
        Change::Remove(gone) => {
            let Some(&leaf) = d.leaves.get(&gone) else { return };
            if d.members.is_empty() {
                return;
            }
            log(format!("proposing removal of {gone} (leaf {leaf}) at epoch {}", d.epoch));
            ExternalProposal::new_remove::<OpenMlsRustCrypto>(LeafNodeIndex::new(leaf), GroupId::from_slice(&channel.to_be_bytes()), GroupEpoch::from(d.epoch), &d.signer, SenderExtensionIndex::new(0)).unwrap()
        }
    };
    let bytes = VLBytes::new(msg.tls_serialize_detached().unwrap()).tls_serialize_detached().unwrap();
    let mut payload = vec![0u8]; // append
    payload.extend_from_slice(&bytes);
    // Every member gets the proposals, since every member must know them to apply the commit.
    d.current = Some(change);
    let members = d.members.clone();
    for c in st.clients.values().filter(|c| members.contains(&c.user)) {
        let _ = c.tx.send(Out::Bin(27, payload.clone()));
    }
}

/// A transition finished: apply the change and start the next one.
fn finish(st: &mut State, tid: u16) {
    let Some(dv) = st.dave.as_mut() else { return };
    let Some((change, _)) = dv.pending.remove(&tid) else { return };
    match change {
        Change::Add(joiner) => {
            let leaf = (0..).find(|l| !dv.leaves.values().any(|x| x == l)).unwrap();
            dv.leaves.insert(joiner, leaf);
            dv.members.insert(joiner);
        }
        Change::Remove(gone) => {
            dv.leaves.remove(&gone);
        }
    }
    dv.epoch += 1;
    let queue = std::mem::take(&mut dv.queue);
    log(format!("executing transition {tid}"));
    to_all_but(st, 0, || Out::Json(22, json!({"transition_id": tid})));
    for q in queue {
        propose(st, q);
    }
}

async fn client(ws: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>, state: S, udp_port: u16, dave_on: bool) {
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = unbounded_channel::<Out>();
    // Writer: adds v8 sequence numbers.
    let writer = tokio::spawn(async move {
        let mut seq: u16 = 0;
        while let Some(m) = rx.recv().await {
            seq = seq.wrapping_add(1);
            let msg = match m {
                Out::Json(op, d) => WsMsg::text(json!({"op": op, "d": d, "seq": seq}).to_string()),
                Out::Bin(op, p) => {
                    let mut b = seq.to_be_bytes().to_vec();
                    b.push(op);
                    b.extend_from_slice(&p);
                    WsMsg::binary(b)
                }
            };
            if sink.send(msg).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    let mut me: Option<u64> = None;
    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            WsMsg::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap_or_default();
                let op = v["op"].as_u64().unwrap_or(255);
                let d = &v["d"];
                match op {
                    0 => {
                        if d["token"] != "voice-token" {
                            log("bad token");
                            break;
                        }
                        let user: u64 = d["user_id"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
                        let server: u64 = d["server_id"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
                        log(format!("identify user {user} server {server} max_dave {}", d["max_dave_protocol_version"]));
                        let mut st = state.lock().unwrap();
                        st.next_ssrc += 10;
                        let ssrc = st.next_ssrc;
                        st.clients.insert(user, Client { user, ssrc, video: None, key: None, addr: None, tx: tx.clone(), key_package: None });
                        let streams = if d["video"].as_bool() == Some(true) {
                            json!([{"type": "video", "rid": "100", "ssrc": ssrc + 1, "rtx_ssrc": ssrc + 2, "quality": 100, "active": false}])
                        } else {
                            json!([])
                        };
                        me = Some(user);
                        let _ = tx.send(Out::Json(8, json!({"heartbeat_interval": 13750.0, "v": 8})));
                        let _ = tx.send(Out::Json(
                            2,
                            json!({"ssrc": ssrc, "ip": "127.0.0.1", "port": udp_port, "modes": ["aead_aes256_gcm_rtpsize", "aead_xchacha20_poly1305_rtpsize"], "streams": streams}),
                        ));
                    }
                    1 => {
                        let Some(user) = me else { break };
                        let mut key = [0u8; 32];
                        rand::thread_rng().fill_bytes(&mut key);
                        let mut st = state.lock().unwrap();
                        log(format!("select protocol {} from {user}", d["data"]["mode"]));
                        if let Some(c) = st.clients.get_mut(&user) {
                            c.key = Some(Aes256Gcm::new_from_slice(&key).unwrap());
                        }
                        let _ = tx.send(Out::Json(4, json!({"mode": "aead_aes256_gcm_rtpsize", "secret_key": key.to_vec(), "dave_protocol_version": if dave_on { 1 } else { 0 }})));
                        let ssrc = st.clients[&user].ssrc;
                        let others: Vec<(u64, u32)> = st.clients.values().filter(|c| c.user != user).map(|c| (c.user, c.ssrc)).collect();
                        if let Some(dv) = &st.dave {
                            let _ = tx.send(Out::Bin(25, dv.sender.tls_serialize_detached().unwrap()));
                        }
                        let _ = tx.send(Out::Json(11, json!({"user_ids": others.iter().map(|o| o.0.to_string()).collect::<Vec<_>>()})));
                        for (u, s) in &others {
                            let _ = tx.send(Out::Json(5, json!({"user_id": u.to_string(), "ssrc": s, "speaking": 0})));
                        }
                        for c in st.clients.values().filter(|c| c.user != user) {
                            if let Some(v) = &c.video {
                                let _ = tx.send(Out::Json(12, v.clone()));
                            }
                        }
                        to_all_but(&st, user, || Out::Json(11, json!({"user_ids": [user.to_string()]})));
                        to_all_but(&st, user, || Out::Json(5, json!({"user_id": user.to_string(), "ssrc": ssrc, "speaking": 0})));
                    }
                    3 => {
                        let _ = tx.send(Out::Json(6, json!({"t": d["t"]})));
                    }
                    5 => {
                        let Some(user) = me else { continue };
                        let st = state.lock().unwrap();
                        let ssrc = st.clients[&user].ssrc;
                        let sp = d["speaking"].clone();
                        to_all_but(&st, user, || Out::Json(5, json!({"user_id": user.to_string(), "ssrc": ssrc, "speaking": sp})));
                    }
                    12 => {
                        let Some(user) = me else { continue };
                        let mut v = d.clone();
                        v["user_id"] = json!(user.to_string());
                        log(format!("video from {user}: {}x{} @ {}", d["streams"][0]["max_resolution"]["width"], d["streams"][0]["max_resolution"]["height"], d["streams"][0]["max_framerate"]));
                        let mut st = state.lock().unwrap();
                        if let Some(c) = st.clients.get_mut(&user) {
                            c.video = Some(v.clone());
                        }
                        to_all_but(&st, user, || Out::Json(12, v.clone()));
                    }
                    7 => {
                        log("resume");
                        let _ = tx.send(Out::Json(8, json!({"heartbeat_interval": 13750.0})));
                        let _ = tx.send(Out::Json(9, Value::Null));
                    }
                    23 => {
                        let Some(user) = me else { continue };
                        let tid = d["transition_id"].as_u64().unwrap_or(0) as u16;
                        log(format!("{user} ready for transition {tid}"));
                        let mut st = state.lock().unwrap();
                        let done = st.dave.as_mut().is_some_and(|dv| {
                            dv.pending.get_mut(&tid).is_some_and(|p| {
                                p.1.remove(&user);
                                p.1.is_empty()
                            })
                        });
                        if done {
                            finish(&mut st, tid);
                        }
                    }
                    31 => log(format!("invalid commit/welcome reported: {d}")),
                    _ => {}
                }
            }
            WsMsg::Binary(b) if !b.is_empty() => {
                let Some(user) = me else { continue };
                match b[0] {
                    26 => {
                        log(format!("key package from {user} ({} bytes)", b.len() - 1));
                        let mut st = state.lock().unwrap();
                        if let Some(c) = st.clients.get_mut(&user) {
                            c.key_package = Some(b[1..].to_vec());
                        }
                        let joining = st.dave.as_ref().is_some_and(|d| !d.members.contains(&user) || d.committer == Some(user) && d.members.len() == 1);
                        if joining {
                            propose(&mut st, Change::Add(user));
                        }
                    }
                    28 => {
                        let mut rest: &[u8] = &b[1..];
                        let Ok(_) = MlsMessageIn::tls_deserialize(&mut rest) else {
                            log("bad commit");
                            continue;
                        };
                        let commit_len = b.len() - 1 - rest.len();
                        let commit = b[1..1 + commit_len].to_vec();
                        let welcome = rest.to_vec();
                        let mut st = state.lock().unwrap();
                        let Some(dv) = st.dave.as_mut() else { continue };
                        let Some(change) = dv.current.take() else {
                            log(format!("extra commit from {user} ignored"));
                            continue;
                        };
                        let members = dv.members.clone();
                        let tid = dv.next_tid;
                        dv.next_tid += 1;
                        let mut waiting: HashSet<u64> = members.clone();
                        let joiner = match change {
                            Change::Add(j) => {
                                waiting.insert(j);
                                log(format!("commit from {user} adds {j}: transition {tid}, welcome {} bytes", welcome.len()));
                                Some(j)
                            }
                            Change::Remove(g) => {
                                log(format!("commit from {user} removes {g}: transition {tid}"));
                                None
                            }
                        };
                        dv.pending.insert(tid, (change, waiting));
                        for c in st.clients.values() {
                            let mut p = tid.to_be_bytes().to_vec();
                            if Some(c.user) == joiner {
                                p.extend_from_slice(&welcome);
                                let _ = c.tx.send(Out::Bin(30, p));
                            } else if members.contains(&c.user) {
                                p.extend_from_slice(&commit);
                                let _ = c.tx.send(Out::Bin(29, p));
                            }
                        }
                    }
                    _ => {}
                }
            }
            WsMsg::Close(_) => break,
            _ => {}
        }
    }
    if let Some(user) = me {
        log(format!("{user} left"));
        let mut st = state.lock().unwrap();
        st.clients.remove(&user);
        to_all_but(&st, user, || Out::Json(13, json!({"user_id": user.to_string()})));
        let mut finished = Vec::new();
        let mut was_member = false;
        if let Some(d) = st.dave.as_mut() {
            was_member = d.members.remove(&user);
            if d.committer == Some(user) {
                d.committer = d.members.iter().next().copied();
            }
            d.queue.retain(|c| *c != Change::Add(user));
            if d.current == Some(Change::Add(user)) {
                d.current = None;
            }
            // Nobody waits on someone who left.
            for (tid, (_, waiting)) in d.pending.iter_mut() {
                if waiting.remove(&user) && waiting.is_empty() {
                    finished.push(*tid);
                }
            }
            if d.members.is_empty() {
                log("group is empty; the next one starts a new group");
                d.leaves.clear();
                d.pending.clear();
                d.queue.clear();
                d.current = None;
                d.committer = None;
                d.epoch = 0;
                was_member = false;
            }
        }
        for tid in finished {
            finish(&mut st, tid);
        }
        if was_member {
            propose(&mut st, Change::Remove(user));
        }
    }
    writer.abort();
}
