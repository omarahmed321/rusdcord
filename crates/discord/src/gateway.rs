//! The gateway connection: one websocket, zlib-stream compressed, with
//! heartbeats, resume after drops, and backoff. Raw JSON is parsed here, off
//! the UI thread, into the few events the client uses.

use std::time::Duration;

use flate2::{Decompress, FlushDecompress};
use futures::channel::mpsc::Sender;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

use crate::model::{ChannelRaw, GuildRaw, Message, MessageRaw, ReadyRaw, Store, VoiceStateRaw, opt_snowflake, snowflake};
use crate::net;

/// Capability flags: lazy user notes, versioned read states and guild
/// settings, deduplicated user objects. Kept small so READY stays simple.
const CAPABILITIES: u64 = 1 | 4 | 8 | 16;

/// Outgoing requests from the UI to the live connection, if there is one.
static COMMANDS: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<String>>> = std::sync::Mutex::new(None);

fn command(v: Value) {
    if let Some(tx) = COMMANDS.lock().ok().and_then(|c| c.clone()) {
        let _ = tx.send(v.to_string());
    }
}

/// Asks for these members' roles and profiles (answered with GUILD_MEMBERS_CHUNK),
/// the same request Discord's client makes for message authors.
pub fn request_members(guild: u64, users: &[u64]) {
    for chunk in users.chunks(100) {
        let ids: Vec<String> = chunk.iter().map(|u| u.to_string()).collect();
        command(json!({"op": 8, "d": {"guild_id": [guild.to_string()], "user_ids": ids, "presences": false}}));
    }
}

/// Subscribes to a server channel's member list (op 37), the way Discord's
/// client does when the channel is opened: the first 100 rows, headings
/// included, then GUILD_MEMBER_LIST_UPDATE as people come and go. Bots and
/// the old op 8 can't list a whole server; this is the only way a user
/// account sees who is in it.
pub fn subscribe_member_list(guild: u64, channel: u64) {
    let sub = json!({"typing": true, "activities": true, "threads": true, "channels": {channel.to_string(): [[0, 99]]}});
    command(json!({"op": 37, "d": {"subscriptions": {guild.to_string(): sub}}}));
}

/// Our status: "online", "idle", "dnd" or "invisible". Sent in identify too,
/// so it holds across reconnects.
static STATUS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
/// Our custom status line; it rides along in every presence we send.
static CUSTOM: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

fn presence() -> Value {
    let s = STATUS.lock().map(|s| s.clone()).unwrap_or_default();
    let s = if s.is_empty() { "online".to_owned() } else { s };
    let since = if s == "idle" {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
    } else {
        0
    };
    let custom = CUSTOM.lock().map(|c| c.clone()).unwrap_or_default();
    // Discord shows a custom status as an activity of type 4.
    let activities = if custom.is_empty() { json!([]) } else { json!([{"type": 4, "name": "Custom Status", "state": custom}]) };
    json!({"status": s, "since": since, "activities": activities, "afk": false})
}

/// Changes our status now (op 3) and for the next connection.
pub fn set_status(status: &str) {
    if let Ok(mut s) = STATUS.lock() {
        *s = status.to_owned();
    }
    command(json!({"op": 3, "d": presence()}));
}

/// Changes our custom status line now (empty clears it) and for the next
/// connection.
pub fn set_custom_status(line: &str) {
    if let Ok(mut c) = CUSTOM.lock() {
        *c = line.to_owned();
    }
    command(json!({"op": 3, "d": presence()}));
}

/// Joins, moves to or (with no channel) leaves a voice channel or DM call (op 4).
pub fn voice_state(guild: Option<u64>, channel: Option<u64>, mute: bool, deaf: bool) {
    command(json!({"op": 4, "d": {
        "guild_id": guild.map(|g| g.to_string()),
        "channel_id": channel.map(|c| c.to_string()),
        "self_mute": mute,
        "self_deaf": deaf,
        "self_video": false,
    }}));
}

/// Go Live (op 18): start sharing our screen into the voice channel we're in.
pub fn stream_create(guild: Option<u64>, channel: u64) {
    command(json!({"op": 18, "d": {
        "type": if guild.is_some() { "guild" } else { "call" },
        "guild_id": guild.map(|g| g.to_string()),
        "channel_id": channel.to_string(),
        "preferred_region": null,
    }}));
}

/// Stop a screen share (op 19): ours, or one we watch.
pub fn stream_delete(key: &str) {
    command(json!({"op": 19, "d": {"stream_key": key}}));
}

/// Start watching someone's screen share (op 20).
pub fn stream_watch(key: &str) {
    command(json!({"op": 20, "d": {"stream_key": key}}));
}

/// Unpause our screen share (op 22) once it's set up.
pub fn stream_set_paused(key: &str, paused: bool) {
    command(json!({"op": 22, "d": {"stream_key": key, "paused": paused}}));
}

/// The key Discord uses for a screen share.
pub fn stream_key(guild: Option<u64>, channel: u64, user: u64) -> String {
    match guild {
        Some(g) => format!("guild:{g}:{channel}:{user}"),
        None => format!("call:{channel}:{user}"),
    }
}

#[derive(Debug, Clone)]
pub enum Status {
    Connecting,
    Connected,
    Reconnecting(u64),
    AuthFailed,
}

/// A value handed once from the gateway task to the UI.
pub type Shared<T> = std::sync::Arc<std::sync::Mutex<Option<T>>>;

#[derive(Clone)]
pub enum Event {
    Status(Status),
    Ready(std::sync::Arc<std::sync::Mutex<Option<Store>>>),
    Resumed,
    MessageCreate(Box<Message>),
    MessageUpdate {
        id: u64,
        channel: u64,
        content: Option<String>,
        msg: Option<Box<Message>>,
    },
    MessageDelete {
        id: u64,
        channel: u64,
    },
    MessageAck {
        channel: u64,
        message: u64,
        mentions: u32,
        /// Marked unread by hand, so the read line may move back.
        manual: bool,
    },
    Reaction {
        channel: u64,
        message: u64,
        user: u64,
        emoji: crate::model::Emoji,
        add: bool,
    },
    /// All reactions, or all of one emoji, taken off a message.
    ReactionsCleared {
        channel: u64,
        message: u64,
        emoji: Option<crate::model::Emoji>,
    },
    /// Someone's vote on a poll answer, added or taken back.
    PollVote {
        channel: u64,
        message: u64,
        user: u64,
        answer: u32,
        add: bool,
    },
    Typing {
        channel: u64,
        user: u64,
        name: Option<String>,
    },
    ChannelUpsert(std::sync::Arc<std::sync::Mutex<Option<ChannelRaw>>>),
    ChannelDelete(u64),
    GuildUpsert(std::sync::Arc<std::sync::Mutex<Option<GuildRaw>>>),
    GuildDelete(u64),
    /// The server list was reordered or its folders changed.
    Folders(Vec<crate::model::Folder>),
    /// A server's own emoji were added, renamed or removed.
    Emojis(u64, Vec<crate::model::GuildEmoji>),
    /// Mute or notification settings changed, maybe on another device.
    GuildSettings(crate::model::GuildSettingsRaw),
    Members(Shared<(u64, Vec<crate::model::MemberRaw>)>),
    /// Statuses in bulk (READY_SUPPLEMENTAL) or one at a time (PRESENCE_UPDATE).
    Presences(Vec<(u64, crate::model::Presence)>),
    /// Rows of the subscribed member list changed.
    MemberList(Shared<crate::model::MemberListRaw>),
    /// A friend added or removed, or a request sent or received.
    Relationship(Shared<crate::model::RelationshipRaw>),
    VoiceState(Box<VoiceStateRaw>),
    /// Where to connect for voice: the guild (or DM channel), token and endpoint.
    VoiceServer {
        server: u64,
        token: String,
        endpoint: Option<String>,
    },
    /// A screen share's voice server id (STREAM_CREATE).
    StreamCreate {
        key: String,
        rtc_server: u64,
    },
    StreamServer {
        key: String,
        token: String,
        endpoint: Option<String>,
    },
    StreamDelete {
        key: String,
        reason: Option<String>,
    },
    /// A DM call started or changed: who is being rung, and who's in it.
    Call {
        channel: u64,
        ringing: Vec<u64>,
        states: Vec<VoiceStateRaw>,
    },
    CallDelete(u64),
}

impl std::fmt::Debug for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Event::Status(s) => write!(f, "Status({s:?})"),
            Event::Ready(_) => f.write_str("Ready"),
            Event::Resumed => f.write_str("Resumed"),
            Event::MessageCreate(m) => write!(f, "MessageCreate({})", m.id),
            Event::MessageUpdate { id, channel, .. } => write!(f, "MessageUpdate({channel}/{id})"),
            Event::MessageDelete { id, channel } => write!(f, "MessageDelete({channel}/{id})"),
            Event::MessageAck { channel, message, mentions, .. } => write!(f, "MessageAck({channel}/{message}, {mentions})"),
            Event::Reaction { message, emoji, add, .. } => write!(f, "Reaction({message}, {}, {add})", emoji.name),
            Event::ReactionsCleared { message, .. } => write!(f, "ReactionsCleared({message})"),
            Event::PollVote { message, answer, add, .. } => write!(f, "PollVote({message}, {answer}, {add})"),
            Event::Typing { channel, user, .. } => write!(f, "Typing({channel}, {user})"),
            Event::ChannelUpsert(_) => f.write_str("ChannelUpsert"),
            Event::ChannelDelete(id) => write!(f, "ChannelDelete({id})"),
            Event::GuildUpsert(_) => f.write_str("GuildUpsert"),
            Event::GuildDelete(id) => write!(f, "GuildDelete({id})"),
            Event::Folders(v) => write!(f, "Folders({})", v.len()),
            Event::Emojis(g, v) => write!(f, "Emojis({g}, {})", v.len()),
            Event::GuildSettings(s) => write!(f, "GuildSettings({:?})", s.guild_id),
            Event::Members(_) => f.write_str("Members"),
            Event::Presences(p) => write!(f, "Presences({})", p.len()),
            Event::Relationship(_) => f.write_str("Relationship"),
            Event::MemberList(_) => f.write_str("MemberList"),
            Event::VoiceState(v) => write!(f, "VoiceState({}: {:?})", v.user_id, v.channel_id),
            Event::VoiceServer { server, .. } => write!(f, "VoiceServer({server})"),
            Event::StreamCreate { key, .. } => write!(f, "StreamCreate({key})"),
            Event::StreamServer { key, .. } => write!(f, "StreamServer({key})"),
            Event::StreamDelete { key, .. } => write!(f, "StreamDelete({key})"),
            Event::Call { channel, .. } => write!(f, "Call({channel})"),
            Event::CallDelete(c) => write!(f, "CallDelete({c})"),
        }
    }
}

fn wrap<T>(v: T) -> std::sync::Arc<std::sync::Mutex<Option<T>>> {
    std::sync::Arc::new(std::sync::Mutex::new(Some(v)))
}

#[derive(Deserialize)]
struct Payload<'a> {
    op: u8,
    #[serde(borrow, default)]
    d: Option<&'a RawValue>,
    #[serde(default)]
    s: Option<u64>,
    #[serde(default)]
    t: Option<&'a str>,
}

#[derive(Deserialize)]
struct Hello {
    heartbeat_interval: u64,
}

#[derive(Deserialize)]
struct DeleteRaw {
    #[serde(deserialize_with = "snowflake")]
    id: u64,
    #[serde(deserialize_with = "snowflake")]
    channel_id: u64,
}

#[derive(Deserialize)]
struct AckRaw {
    #[serde(deserialize_with = "snowflake")]
    channel_id: u64,
    #[serde(default, deserialize_with = "opt_snowflake")]
    message_id: Option<u64>,
    #[serde(default)]
    mention_count: Option<u32>,
    #[serde(default)]
    manual: bool,
}

#[derive(Deserialize)]
struct IdOnly {
    #[serde(deserialize_with = "snowflake")]
    id: u64,
    #[serde(default)]
    unavailable: bool,
}

/// Inflates the single zlib stream that spans the whole connection.
struct Inflater {
    z: Decompress,
    buf: Vec<u8>,
    out: Vec<u8>,
}

impl Inflater {
    fn new() -> Self {
        Inflater { z: Decompress::new(true), buf: Vec::new(), out: Vec::with_capacity(64 * 1024) }
    }

    /// Feeds a frame; returns a full payload once the sync-flush suffix arrives.
    fn push(&mut self, data: &[u8]) -> Result<Option<&[u8]>, String> {
        self.buf.extend_from_slice(data);
        if !self.buf.ends_with(&[0, 0, 0xff, 0xff]) {
            return Ok(None);
        }
        self.out.clear();
        let mut input = &self.buf[..];
        loop {
            if self.out.capacity() - self.out.len() < 32 * 1024 {
                self.out.reserve(64 * 1024);
            }
            let before = self.z.total_in();
            let written = self.out.len();
            self.z.decompress_vec(input, &mut self.out, FlushDecompress::Sync).map_err(|e| e.to_string())?;
            let used = (self.z.total_in() - before) as usize;
            input = &input[used..];
            if input.is_empty() && self.out.len() < self.out.capacity() {
                break;
            }
            if used == 0 && self.out.len() == written {
                break;
            }
        }
        self.buf.clear();
        // Don't keep a huge READY-sized buffer around forever.
        if self.buf.capacity() > 1 << 20 {
            self.buf.shrink_to(64 * 1024);
        }
        Ok(Some(&self.out))
    }

    fn trim(&mut self) {
        if self.out.capacity() > 1 << 20 {
            self.out = Vec::with_capacity(64 * 1024);
        }
    }
}

enum Outcome {
    /// Try to resume with the session kept.
    Resume,
    /// Start a fresh session.
    Reidentify,
    /// Token rejected; give up.
    Fatal,
}

struct Session {
    id: String,
    resume_url: String,
    seq: Option<u64>,
}

/// Runs forever, emitting events. Spawned by the UI as a subscription.
pub async fn run(token: String, mut out: Sender<Event>) {
    let mut session: Option<Session> = None;
    let mut seq: Option<u64> = None;
    let mut failures: u32 = 0;
    loop {
        let _ = out.send(Event::Status(Status::Connecting)).await;
        let url = match &session {
            Some(s) => s.resume_url.clone(),
            None => net::gateway_base(),
        };
        let mut connected = false;
        let outcome = connect_once(&token, &url, &mut session, &mut seq, &mut out, &mut connected).await;
        if connected {
            // We got READY or RESUMED, so this was a working link: start the backoff over.
            failures = 0;
        }
        match outcome {
            Outcome::Fatal => {
                let _ = out.send(Event::Status(Status::AuthFailed)).await;
                return;
            }
            Outcome::Reidentify => {
                session = None;
                seq = None;
            }
            Outcome::Resume => {}
        }
        failures += 1;
        // Right after a working link (Discord asked us to reconnect, or the link dropped)
        // try again at once; after that back off 1, 2, 4 … 30 seconds.
        let wait = match failures {
            1 if connected => 0,
            1 => 1,
            n => (1u64 << (n - 1).min(5)).min(30),
        };
        if wait > 0 {
            let _ = out.send(Event::Status(Status::Reconnecting(wait))).await;
            sleep(Duration::from_secs(wait)).await;
        }
    }
}

async fn connect_once(
    token: &str,
    base: &str,
    session: &mut Option<Session>,
    seq: &mut Option<u64>,
    out: &mut Sender<Event>,
    connected: &mut bool,
) -> Outcome {
    let url = format!("{}/?encoding=json&v=9&compress=zlib-stream", base.trim_end_matches('/'));
    let connector = tokio_tungstenite::Connector::Rustls(net::tls_config_http1());
    let conn =
        timeout(Duration::from_secs(20), tokio_tungstenite::connect_async_tls_with_config(url.as_str(), None, false, Some(connector)))
            .await;
    let mut ws = match conn {
        Ok(Ok((ws, _))) => ws,
        _ => return Outcome::Resume,
    };
    let mut inflater = Inflater::new();
    let mut interval = Duration::from_secs(41);
    let mut next_beat = Instant::now() + interval;
    let mut acked = true;
    let mut identified = false;
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    loop {
        let frame = tokio::select! {
            f = ws.next() => f,
            Some(c) = cmd_rx.recv() => {
                let _ = ws.send(WsMsg::text(c)).await;
                continue;
            }
            _ = tokio::time::sleep_until(next_beat) => {
                if !acked {
                    // Zombie connection: no ack since the last beat.
                    let _ = ws.close(keep_session()).await;
                    return Outcome::Resume;
                }
                acked = false;
                let _ = ws.send(heartbeat(*seq)).await;
                next_beat = Instant::now() + interval;
                continue;
            }
        };
        let mut text_frame = None;
        let data = match frame {
            Some(Ok(WsMsg::Binary(b))) => b,
            Some(Ok(WsMsg::Text(t))) => {
                // Uncompressed (shouldn't happen with zlib-stream, but be safe).
                text_frame = Some(t);
                tokio_tungstenite::tungstenite::Bytes::new()
            }
            Some(Ok(WsMsg::Close(frame))) => {
                let code: u16 = frame.map(|f| f.code.into()).unwrap_or(1000);
                return match code {
                    4004 => Outcome::Fatal,
                    4007 | 4009 => Outcome::Reidentify,
                    4010..=4014 => Outcome::Fatal,
                    _ => Outcome::Resume,
                };
            }
            Some(Ok(_)) => continue,
            Some(Err(_)) | None => return Outcome::Resume,
        };
        let payload: &[u8] = if data.is_empty() {
            match text_frame.as_ref() {
                Some(t) => t.as_bytes(),
                None => continue,
            }
        } else {
            match inflater.push(&data) {
                Ok(Some(p)) => p,
                Ok(None) => continue,
                Err(_) => return Outcome::Reidentify,
            }
        };
        let Ok(p) = serde_json::from_slice::<Payload<'_>>(payload) else {
            continue;
        };
        if let Some(s) = p.s {
            *seq = Some(s);
            if let Some(sess) = session.as_mut() {
                sess.seq = Some(s);
            }
        }
        match p.op {
            10 => {
                let hb: Hello = match p.d.map(|d| serde_json::from_str(d.get())) {
                    Some(Ok(h)) => h,
                    _ => return Outcome::Resume,
                };
                interval = Duration::from_millis(hb.heartbeat_interval);
                // First beat after a random-ish fraction of the interval.
                let jitter =
                    (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_millis() as u64).unwrap_or(500))
                        % 1000;
                next_beat = Instant::now() + interval.mul_f64(jitter as f64 / 1000.0);
                let msg = match session.as_ref() {
                    Some(s) if !identified => json!({"op": 6, "d": {
                        "token": token, "session_id": s.id, "seq": s.seq.or(*seq),
                    }}),
                    _ => identify(token),
                };
                identified = true;
                if ws.send(WsMsg::text(msg.to_string())).await.is_err() {
                    return Outcome::Resume;
                }
            }
            11 => acked = true,
            1 => {
                let _ = ws.send(heartbeat(*seq)).await;
            }
            7 => {
                let _ = ws.close(keep_session()).await;
                return Outcome::Resume;
            }
            9 => {
                let resumable = p.d.map(|d| d.get() == "true").unwrap_or(false);
                sleep(Duration::from_millis(1500)).await;
                if resumable {
                    return Outcome::Resume;
                }
                *session = None;
                *seq = None;
                if ws.send(WsMsg::text(identify(token).to_string())).await.is_err() {
                    return Outcome::Reidentify;
                }
            }
            0 => {
                let (Some(t), Some(d)) = (p.t, p.d) else {
                    continue;
                };
                if (t == "READY" || t == "RESUMED")
                    && let Ok(mut c) = COMMANDS.lock()
                {
                    *c = Some(cmd_tx.clone());
                }
                if t == "READY" {
                    if let Ok(r) = serde_json::from_str::<ReadyRaw>(d.get()) {
                        crate::cache::save_ready(d.get().to_owned());
                        *session = Some(Session {
                            id: r.session_id.clone(),
                            resume_url: r.resume_gateway_url.clone().unwrap_or_else(net::gateway_base),
                            seq: *seq,
                        });
                        *connected = true;
                        let store = Store::from_ready(r);
                        let _ = out.send(Event::Ready(wrap(store))).await;
                        let _ = out.send(Event::Status(Status::Connected)).await;
                    }
                    inflater.trim();
                    // READY is the one big payload; give its parse buffers back.
                    crate::mem::trim_heap();
                    continue;
                }
                if t == "RESUMED" {
                    *connected = true;
                    let _ = out.send(Event::Resumed).await;
                    let _ = out.send(Event::Status(Status::Connected)).await;
                    continue;
                }
                if let Some(ev) = dispatch(t, d.get())
                    && out.send(ev).await.is_err()
                {
                    return Outcome::Fatal;
                }
                inflater.trim();
            }
            _ => {}
        }
    }
}

fn identify(token: &str) -> Value {
    json!({"op": 2, "d": {
        "token": token,
        "capabilities": CAPABILITIES,
        "properties": net::properties(),
        "presence": presence(),
        "compress": false,
        "client_state": {"guild_versions": {}},
    }})
}

fn heartbeat(seq: Option<u64>) -> WsMsg {
    WsMsg::text(json!({"op": 1, "d": seq}).to_string())
}

/// A close that lets us RESUME: Discord ends the session on a 1000 close.
fn keep_session() -> Option<CloseFrame> {
    Some(CloseFrame { code: 4000u16.into(), reason: "".into() })
}

/// Turns one dispatch into an event, or nothing if it's one we ignore.
pub fn dispatch(t: &str, d: &str) -> Option<Event> {
    Some(match t {
        "MESSAGE_CREATE" => Event::MessageCreate(Box::new(Message::from_raw(serde_json::from_str::<MessageRaw>(d).ok()?))),
        "MESSAGE_UPDATE" => {
            let m: MessageRaw = serde_json::from_str(d).ok()?;
            let content = m.content.clone();
            let full = m.author.is_some() && m.timestamp.is_some();
            let (id, channel) = (m.id, m.channel_id);
            Event::MessageUpdate { id, channel, content, msg: full.then(|| Box::new(Message::from_raw(m))) }
        }
        "MESSAGE_DELETE" => {
            let m: DeleteRaw = serde_json::from_str(d).ok()?;
            Event::MessageDelete { id: m.id, channel: m.channel_id }
        }
        "MESSAGE_ACK" => {
            let a: AckRaw = serde_json::from_str(d).ok()?;
            Event::MessageAck { channel: a.channel_id, message: a.message_id?, mentions: a.mention_count.unwrap_or(0), manual: a.manual }
        }
        "MESSAGE_REACTION_ADD" | "MESSAGE_REACTION_REMOVE" | "MESSAGE_REACTION_REMOVE_ALL" | "MESSAGE_REACTION_REMOVE_EMOJI" => {
            #[derive(Deserialize)]
            struct R {
                #[serde(deserialize_with = "snowflake")]
                channel_id: u64,
                #[serde(deserialize_with = "snowflake")]
                message_id: u64,
                #[serde(default, deserialize_with = "opt_snowflake")]
                user_id: Option<u64>,
                #[serde(default)]
                emoji: Option<crate::model::EmojiRaw>,
            }
            let r: R = serde_json::from_str(d).ok()?;
            let emoji = r.emoji.map(crate::model::Emoji::from_raw);
            match (t, r.user_id, emoji) {
                ("MESSAGE_REACTION_ADD" | "MESSAGE_REACTION_REMOVE", Some(user), Some(emoji)) => {
                    Event::Reaction { channel: r.channel_id, message: r.message_id, user, emoji, add: t == "MESSAGE_REACTION_ADD" }
                }
                (_, _, emoji) => Event::ReactionsCleared { channel: r.channel_id, message: r.message_id, emoji },
            }
        }
        "MESSAGE_POLL_VOTE_ADD" | "MESSAGE_POLL_VOTE_REMOVE" => {
            #[derive(Deserialize)]
            struct V {
                #[serde(deserialize_with = "snowflake")]
                channel_id: u64,
                #[serde(deserialize_with = "snowflake")]
                message_id: u64,
                #[serde(deserialize_with = "snowflake")]
                user_id: u64,
                answer_id: u32,
            }
            let v: V = serde_json::from_str(d).ok()?;
            Event::PollVote {
                channel: v.channel_id,
                message: v.message_id,
                user: v.user_id,
                answer: v.answer_id,
                add: t == "MESSAGE_POLL_VOTE_ADD",
            }
        }
        "TYPING_START" => {
            #[derive(Deserialize)]
            struct T {
                #[serde(deserialize_with = "snowflake")]
                channel_id: u64,
                #[serde(deserialize_with = "snowflake")]
                user_id: u64,
                #[serde(default)]
                member: Option<crate::model::MemberRaw>,
            }
            let t: T = serde_json::from_str(d).ok()?;
            let name = t.member.and_then(|m| m.display_name());
            Event::Typing { channel: t.channel_id, user: t.user_id, name }
        }
        "READY_SUPPLEMENTAL" => {
            #[derive(Deserialize)]
            struct Merged {
                #[serde(default, deserialize_with = "crate::model::null_default")]
                friends: Vec<crate::model::PresenceRaw>,
                #[serde(default, deserialize_with = "crate::model::null_default")]
                guilds: Vec<Vec<crate::model::PresenceRaw>>,
            }
            #[derive(Deserialize)]
            struct Supplemental {
                #[serde(default)]
                merged_presences: Option<Merged>,
            }
            let m = serde_json::from_str::<Supplemental>(d).ok()?.merged_presences?;
            let all = m.friends.into_iter().chain(m.guilds.into_iter().flatten());
            Event::Presences(all.filter_map(|p| Some((p.user()?, p.into_presence()))).collect())
        }
        "PRESENCE_UPDATE" => {
            let p: crate::model::PresenceRaw = serde_json::from_str(d).ok()?;
            Event::Presences(vec![(p.user()?, p.into_presence())])
        }
        "GUILD_MEMBER_LIST_UPDATE" => Event::MemberList(wrap(serde_json::from_str(d).ok()?)),
        "RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE" => Event::Relationship(wrap(serde_json::from_str(d).ok()?)),
        "RELATIONSHIP_REMOVE" => {
            // Only the id matters: type 0 makes the store forget them.
            let mut r: crate::model::RelationshipRaw = serde_json::from_str(d).ok()?;
            r.kind = 0;
            r.user = None;
            Event::Relationship(wrap(r))
        }
        "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => {
            Event::ChannelUpsert(wrap(serde_json::from_str::<ChannelRaw>(d).ok()?))
        }
        "CHANNEL_DELETE" | "THREAD_DELETE" => Event::ChannelDelete(serde_json::from_str::<IdOnly>(d).ok()?.id),
        "GUILD_CREATE" => Event::GuildUpsert(wrap(serde_json::from_str::<GuildRaw>(d).ok()?)),
        "GUILD_MEMBERS_CHUNK" => {
            #[derive(Deserialize)]
            struct Chunk {
                #[serde(deserialize_with = "snowflake")]
                guild_id: u64,
                #[serde(default)]
                members: Vec<crate::model::MemberRaw>,
            }
            let c: Chunk = serde_json::from_str(d).ok()?;
            Event::Members(wrap((c.guild_id, c.members)))
        }
        "VOICE_STATE_UPDATE" => Event::VoiceState(Box::new(serde_json::from_str::<VoiceStateRaw>(d).ok()?)),
        "VOICE_SERVER_UPDATE" => {
            #[derive(Deserialize)]
            struct Server {
                #[serde(default, deserialize_with = "opt_snowflake")]
                guild_id: Option<u64>,
                #[serde(default, deserialize_with = "opt_snowflake")]
                channel_id: Option<u64>,
                token: String,
                #[serde(default)]
                endpoint: Option<String>,
            }
            let v: Server = serde_json::from_str(d).ok()?;
            Event::VoiceServer { server: v.guild_id.or(v.channel_id)?, token: v.token, endpoint: v.endpoint }
        }
        "CALL_CREATE" | "CALL_UPDATE" => {
            #[derive(Deserialize)]
            struct CallRaw {
                #[serde(deserialize_with = "snowflake")]
                channel_id: u64,
                #[serde(default, deserialize_with = "crate::model::snowflakes")]
                ringing: Vec<u64>,
                #[serde(default, deserialize_with = "crate::model::null_default")]
                voice_states: Vec<VoiceStateRaw>,
            }
            let c: CallRaw = serde_json::from_str(d).ok()?;
            Event::Call { channel: c.channel_id, ringing: c.ringing, states: c.voice_states }
        }
        "STREAM_CREATE" => {
            #[derive(Deserialize)]
            struct Created {
                stream_key: String,
                #[serde(deserialize_with = "snowflake")]
                rtc_server_id: u64,
            }
            let v: Created = serde_json::from_str(d).ok()?;
            Event::StreamCreate { key: v.stream_key, rtc_server: v.rtc_server_id }
        }
        "STREAM_SERVER_UPDATE" => {
            #[derive(Deserialize)]
            struct Server {
                stream_key: String,
                token: String,
                #[serde(default)]
                endpoint: Option<String>,
            }
            let v: Server = serde_json::from_str(d).ok()?;
            Event::StreamServer { key: v.stream_key, token: v.token, endpoint: v.endpoint }
        }
        "STREAM_DELETE" => {
            #[derive(Deserialize)]
            struct Deleted {
                stream_key: String,
                #[serde(default)]
                reason: Option<String>,
            }
            let v: Deleted = serde_json::from_str(d).ok()?;
            Event::StreamDelete { key: v.stream_key, reason: v.reason }
        }
        "CALL_DELETE" => {
            #[derive(Deserialize)]
            struct Gone {
                #[serde(deserialize_with = "snowflake")]
                channel_id: u64,
            }
            Event::CallDelete(serde_json::from_str::<Gone>(d).ok()?.channel_id)
        }
        "GUILD_DELETE" => {
            let g: IdOnly = serde_json::from_str(d).ok()?;
            if g.unavailable {
                return None;
            }
            Event::GuildDelete(g.id)
        }
        "USER_SETTINGS_UPDATE" => {
            // Only the changed settings come; most updates don't touch folders.
            #[derive(Deserialize)]
            struct Changed {
                guild_folders: Option<Vec<crate::model::GuildFolderRaw>>,
            }
            let folders = serde_json::from_str::<Changed>(d).ok()?.guild_folders?;
            Event::Folders(folders.into_iter().map(Into::into).collect())
        }
        "GUILD_EMOJIS_UPDATE" => {
            // The whole list comes each time, not only what changed.
            #[derive(Deserialize)]
            struct Update {
                #[serde(deserialize_with = "crate::model::snowflake")]
                guild_id: u64,
                emojis: Vec<crate::model::EmojiRaw>,
            }
            let u = serde_json::from_str::<Update>(d).ok()?;
            Event::Emojis(u.guild_id, crate::model::GuildEmoji::list(u.emojis))
        }
        "USER_GUILD_SETTINGS_UPDATE" => Event::GuildSettings(serde_json::from_str(d).ok()?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compress, Compression, FlushCompress};

    fn deflate(z: &mut Compress, s: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(s.len() + 64);
        z.compress_vec(s.as_bytes(), &mut out, FlushCompress::Sync).unwrap();
        out
    }

    #[test]
    fn inflates_a_stream_split_across_frames() {
        let mut z = Compress::new(Compression::default(), true);
        let mut inf = Inflater::new();
        let a = deflate(&mut z, r#"{"op":10,"d":{"heartbeat_interval":41250}}"#);
        let (x, y) = a.split_at(5);
        assert!(inf.push(x).unwrap().is_none());
        assert_eq!(inf.push(y).unwrap().unwrap(), br#"{"op":10,"d":{"heartbeat_interval":41250}}"#);
        let big = format!(r#"{{"op":0,"t":"X","d":"{}"}}"#, "ب".repeat(200_000));
        let b = deflate(&mut z, &big);
        assert_eq!(inf.push(&b).unwrap().unwrap(), big.as_bytes());
    }

    #[test]
    fn dispatches_message_create() {
        let d = r#"{"id":"5","channel_id":"7","author":{"id":"1","username":"a"},"content":"مرحبا <@2>","timestamp":"2026-12-11T08:00:00+00:00","mentions":[{"id":"2","username":"b"}],"nonce":"99"}"#;
        match dispatch("MESSAGE_CREATE", d) {
            Some(Event::MessageCreate(m)) => {
                assert_eq!(m.content, "مرحبا <@2>");
                assert_eq!(m.mention_ids, vec![2]);
                assert_eq!(m.nonce.as_deref(), Some("99"));
            }
            _ => panic!(),
        }
    }
}
