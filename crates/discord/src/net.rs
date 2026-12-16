//! HTTP to Discord's REST API and CDN, and the TLS setup shared with the gateway.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::model::{Message, MessageRaw};

/// A fixed web-client build number. Discord accepts older ones for a long time.
const CLIENT_BUILD_NUMBER: u64 = 637268;

pub fn api_base() -> String {
    std::env::var("RUSDCORD_API").unwrap_or_else(|_| "https://discord.com/api/v9".into())
}

pub fn gateway_base() -> String {
    std::env::var("RUSDCORD_GATEWAY").unwrap_or_else(|_| "wss://gateway.discord.gg".into())
}

pub fn os_name() -> &'static str {
    if cfg!(windows) { "Windows" } else { "Linux" }
}

pub fn user_agent() -> &'static str {
    if cfg!(windows) {
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:146.0) Gecko/20100101 Firefox/146.0"
    } else {
        "Mozilla/5.0 (X11; Linux x86_64; rv:146.0) Gecko/20100101 Firefox/146.0"
    }
}

/// The `properties` object sent on IDENTIFY, also sent base64'd as `X-Super-Properties`.
pub fn properties() -> Value {
    json!({
        "os": os_name(),
        "browser": "Firefox",
        "device": "",
        "system_locale": "en-US",
        "has_client_mods": false,
        "browser_user_agent": user_agent(),
        "browser_version": "146.0",
        "os_version": "",
        "referrer": "",
        "referring_domain": "",
        "referrer_current": "",
        "referring_domain_current": "",
        "release_channel": "stable",
        "client_build_number": CLIENT_BUILD_NUMBER,
        "client_event_source": null,
    })
}

fn super_properties() -> &'static str {
    static SP: OnceLock<String> = OnceLock::new();
    SP.get_or_init(|| base64::engine::general_purpose::STANDARD.encode(properties().to_string()))
}

/// One rustls config (ring + webpki roots) for everything.
pub fn tls_config() -> Arc<rustls::ClientConfig> {
    static CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        // ring is used on purpose: it builds for Windows without cmake/NASM.
        // Newer rustls marks it deprecated only because it lacks post-quantum key exchange.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Arc::new(cfg)
    })
    .clone()
}

/// The same TLS setup offering only HTTP/1.1, for the websocket upgrade.
pub fn tls_config_http1() -> Arc<rustls::ClientConfig> {
    static CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let mut c = (*tls_config()).clone();
        c.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(c)
    })
    .clone()
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .tls_backend_preconfigured((*tls_config()).clone())
            .user_agent(user_agent())
            .pool_max_idle_per_host(2)
            .pool_idle_timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .build()
            .expect("http client")
    })
}

fn authed(req: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
    req.header("Authorization", token).header("X-Super-Properties", super_properties()).header("X-Discord-Locale", "en-US")
}

fn err_text(status: reqwest::StatusCode, body: &str) -> String {
    let msg = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| body.chars().take(200).collect());
    format!("{} {}", status.as_u16(), msg)
}

/// A request to Discord's API as this account.
fn api(method: reqwest::Method, path: &str, token: &str) -> reqwest::RequestBuilder {
    authed(client().request(method, format!("{}{path}", api_base())), token)
}

/// Sends a request and gives back the body, or Discord's own error message.
async fn call(req: reqwest::RequestBuilder) -> Result<bytes::Bytes, String> {
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let body = resp.bytes().await.map_err(|e| e.to_string())?;
    if status.is_success() { Ok(body) } else { Err(err_text(status, &String::from_utf8_lossy(&body))) }
}

/// For requests whose failure changes nothing we'd show, like read markers.
async fn fire(req: reqwest::RequestBuilder) {
    let _ = req.send().await;
}

pub async fn fetch_messages(token: String, channel: u64, before: Option<u64>) -> Result<Vec<Message>, String> {
    let mut path = format!("/channels/{channel}/messages?limit=50");
    if let Some(b) = before {
        path.push_str(&format!("&before={b}"));
    }
    let body = call(api(reqwest::Method::GET, &path, &token)).await?;
    let raw: Vec<MessageRaw> = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    if before.is_none() {
        crate::cache::save_messages(channel, body);
    }
    // The API gives newest first; the chat keeps oldest first.
    Ok(raw.into_iter().rev().map(Message::from_raw).collect())
}

/// A post in a forum channel, as its list shows it.
#[derive(Debug, Clone)]
pub struct ForumPost {
    pub id: u64,
    pub name: String,
    pub author: u64,
    pub replies: u32,
    /// The post's opening message as plain words, when Discord sent it.
    pub first: Option<String>,
}

/// The posts of a forum channel, most recently active first. Discord's
/// client asks thread search for these; it returns the posts and, beside
/// them, their opening messages.
pub async fn forum_posts(token: String, forum: u64) -> Result<Vec<ForumPost>, String> {
    #[derive(serde::Deserialize)]
    struct Found {
        #[serde(default)]
        threads: Vec<crate::model::ChannelRaw>,
        #[serde(default)]
        first_messages: Vec<MessageRaw>,
    }
    let path = format!("/channels/{forum}/threads/search?archived=true&sort_by=last_message_time&sort_order=desc&limit=25&offset=0");
    let found: Found = serde_json::from_slice(&call(api(reqwest::Method::GET, &path, &token)).await?).map_err(|e| e.to_string())?;
    let mut firsts: std::collections::HashMap<u64, String> = found
        .first_messages
        .into_iter()
        .map(|m| (m.channel_id, crate::markdown::plain(m.content.as_deref().unwrap_or_default())))
        .collect();
    Ok(found
        .threads
        .into_iter()
        .map(|t| ForumPost {
            id: t.id,
            first: firsts.remove(&t.id).filter(|f| !f.is_empty()),
            name: t.name,
            author: t.owner_id.unwrap_or(0),
            replies: t.message_count.unwrap_or(0),
        })
        .collect())
}

/// Starts a forum post: a thread with its opening message. Gives back the
/// new post's id.
pub async fn create_post(token: String, forum: u64, title: String, body: String) -> Result<u64, String> {
    // Three days of quiet before Discord archives it, the official default.
    let payload = json!({ "name": title, "auto_archive_duration": 4320, "message": { "content": body } });
    let made = call(api(reqwest::Method::POST, &format!("/channels/{forum}/threads"), &token).json(&payload)).await?;
    let t: crate::model::ChannelRaw = serde_json::from_slice(&made).map_err(|e| e.to_string())?;
    Ok(t.id)
}

/// A file going out with a message.
#[derive(Debug, Clone)]
pub struct Upload {
    pub name: String,
    pub mime: String,
    pub bytes: Arc<[u8]>,
}

/// A voice message's length in seconds and its waveform (base64, one byte of
/// loudness per step), which Discord draws in the message.
#[derive(Debug, Clone)]
pub struct VoiceNote {
    pub seconds: f32,
    pub waveform: String,
}

/// Everything that goes into one sent message.
#[derive(Debug, Clone, Default)]
pub struct Outgoing {
    pub channel: u64,
    pub content: String,
    pub nonce: String,
    pub files: Vec<Upload>,
    /// With this the one file goes out as a voice message.
    pub voice: Option<VoiceNote>,
    pub reply: Option<u64>,
    /// With a reply: whether its author gets pinged (Discord's "@ ON").
    pub ping: bool,
    /// Counts the file bytes handed to the connection, for the upload bar.
    pub sent: Option<Arc<AtomicU64>>,
}

/// Sends a message. With files it's multipart with payload_json, the way
/// Discord's own client uploads small files.
pub async fn send(token: String, out: Outgoing) -> Result<(), String> {
    let attachments: Vec<Value> = out
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| match &out.voice {
            Some(v) => json!({ "id": i.to_string(), "filename": f.name, "duration_secs": v.seconds, "waveform": v.waveform }),
            None => json!({ "id": i.to_string(), "filename": f.name }),
        })
        .collect();
    let mut payload = json!({
        "content": out.content,
        "nonce": out.nonce,
        "tts": false,
        // 8192: IS_VOICE_MESSAGE.
        "flags": if out.voice.is_some() { 8192 } else { 0 },
    });
    if let Some(id) = out.reply {
        // Like Discord, a reply mentions its author; the author's client decides whether to ping.
        payload["message_reference"] = json!({ "message_id": id.to_string(), "channel_id": out.channel.to_string() });
        if !out.ping {
            // Everything else in the text still mentions as usual.
            payload["allowed_mentions"] = json!({ "parse": ["users", "roles", "everyone"], "replied_user": false });
        }
    }
    let req = api(reqwest::Method::POST, &format!("/channels/{}/messages", out.channel), &token);
    let req = if out.files.is_empty() {
        req.json(&payload)
    } else {
        payload["attachments"] = Value::Array(attachments);
        let mut form = reqwest::multipart::Form::new().text("payload_json", payload.to_string());
        for (i, f) in out.files.into_iter().enumerate() {
            let part = match &out.sent {
                Some(sent) => {
                    let len = f.bytes.len() as u64;
                    reqwest::multipart::Part::stream_with_length(reqwest::Body::wrap_stream(counted(f.bytes, sent.clone())), len)
                }
                None => reqwest::multipart::Part::bytes(f.bytes.to_vec()),
            };
            let part = part.file_name(f.name).mime_str(&f.mime).map_err(|e| e.to_string())?;
            form = form.part(format!("files[{i}]"), part);
        }
        req.multipart(form)
    };
    call(req).await.map(drop)
}

/// How much of a file goes to the connection at a time. Small enough that
/// the bar moves smoothly on a slow line, big enough that the copies cost
/// nothing next to the network.
const CHUNK: usize = 64 * 1024;

/// A file as a stream of chunks that adds each chunk to `sent` as the
/// connection takes it. Chunks are cut on demand, so a big file is never
/// copied whole a second time.
fn counted(bytes: Arc<[u8]>, sent: Arc<AtomicU64>) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static {
    futures_util::stream::unfold(0usize, move |at| {
        let (bytes, sent) = (bytes.clone(), sent.clone());
        async move {
            let end = (at + CHUNK).min(bytes.len());
            (at < end).then(|| {
                sent.fetch_add((end - at) as u64, Ordering::Relaxed);
                (Ok(bytes[at..end].to_vec()), end)
            })
        }
    })
}

/// Forwards a message into another channel, as Discord's Forward does: the
/// new message carries a copy, and Discord fills it in from the reference.
pub async fn forward(token: String, to: u64, from: u64, message: u64, nonce: String) -> Result<(), String> {
    let payload = json!({
        "content": "",
        "nonce": nonce,
        "tts": false,
        "flags": 0,
        // Type 1 is FORWARD; type 0 would be a reply.
        "message_reference": { "type": 1, "message_id": message.to_string(), "channel_id": from.to_string() },
    });
    call(api(reqwest::Method::POST, &format!("/channels/{to}/messages"), &token).json(&payload)).await.map(drop)
}

pub async fn edit_message(token: String, channel: u64, id: u64, content: String) -> Result<(), String> {
    call(api(reqwest::Method::PATCH, &format!("/channels/{channel}/messages/{id}"), &token).json(&json!({ "content": content })))
        .await
        .map(drop)
}

pub async fn delete_message(token: String, channel: u64, id: u64) -> Result<(), String> {
    call(api(reqwest::Method::DELETE, &format!("/channels/{channel}/messages/{id}"), &token)).await.map(drop)
}

/// Adds or takes back our reaction. `emoji` is the unicode emoji or `name:id`.
pub async fn react(token: String, channel: u64, id: u64, emoji: String, add: bool) -> Result<(), String> {
    let path = format!("/channels/{channel}/messages/{id}/reactions/{}/@me", percent_encode(&emoji));
    let method = if add { reqwest::Method::PUT } else { reqwest::Method::DELETE };
    call(api(method, &path, &token)).await.map(drop)
}

/// The first few people who reacted with `emoji`, by display name, for the
/// "who reacted" tip. Three is all the tip names, as in Discord.
pub async fn reactors(token: String, channel: u64, id: u64, emoji: String) -> Result<Vec<String>, String> {
    let path = format!("/channels/{channel}/messages/{id}/reactions/{}?limit=3", percent_encode(&emoji));
    let body = call(api(reqwest::Method::GET, &path, &token)).await?;
    let users: Vec<crate::model::UserRaw> = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    Ok(users.iter().map(|u| u.display().to_owned()).collect())
}

/// Shows "is typing…" to others for about 10 seconds.
pub async fn typing(token: String, channel: u64) {
    fire(api(reqwest::Method::POST, &format!("/channels/{channel}/typing"), &token)).await
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Saves our status in Discord's settings, so it shows the same on every
/// device. The live change goes over the gateway; this only makes it stick.
pub async fn save_status(token: String, status: String) {
    fire(api(reqwest::Method::PATCH, "/users/@me/settings", &token).json(&json!({ "status": status }))).await
}

/// Saves our custom status line in Discord's settings, or clears it.
pub async fn save_custom_status(token: String, line: Option<String>) -> Result<(), String> {
    let custom = line.map(|t| json!({ "text": t }));
    call(api(reqwest::Method::PATCH, "/users/@me/settings", &token).json(&json!({ "custom_status": custom }))).await.map(|_| ())
}

/// A GIF from Discord's picker (Tenor). `url` is what gets sent, and
/// Discord turns it into the playing GIF; `preview` is a still for the grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Gif {
    pub url: String,
    pub preview: String,
    pub width: u32,
    pub height: u32,
}

/// Trending GIFs, or the ones matching `query`, as Discord's picker shows.
pub async fn gifs(token: String, query: Option<String>) -> Result<Vec<Gif>, String> {
    let path = match &query {
        Some(q) => format!("/gifs/search?q={}&media_format=mp4&provider=tenor&locale=en-US&limit=30", percent_encode(q)),
        None => "/gifs/trending-gifs?media_format=mp4&provider=tenor&locale=en-US&limit=30".to_owned(),
    };
    let body = call(api(reqwest::Method::GET, &path, &token)).await?;
    let list: Vec<serde_json::Value> = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let dim = |v: &serde_json::Value| v.as_u64().map_or(0, |n| n.min(4096) as u32);
    Ok(list
        .iter()
        .filter_map(|g| {
            let url = g["url"].as_str()?.to_owned();
            let preview = g["preview"].as_str().or_else(|| g["gif_src"].as_str())?.to_owned();
            Some(Gif { url, preview, width: dim(&g["width"]), height: dim(&g["height"]) })
        })
        .collect())
}

/// Downloads a file, for playing a voice message.
pub async fn fetch_bytes(url: String) -> Result<Vec<u8>, String> {
    call(client().get(&url)).await.map(|b| b.to_vec())
}

/// The Quests offered to this account.
pub async fn fetch_quests(token: String) -> Result<Vec<crate::model::Quest>, String> {
    let body = call(api(reqwest::Method::GET, "/quests/@me", &token)).await?;
    let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    Ok(crate::model::Quest::list(&v))
}

/// Accepts a Quest, with the same body the Accept Quest button in Discord sends.
pub async fn enroll_quest(token: String, id: String) -> Result<(), String> {
    let body = json!({ "location": 11, "is_targeted": false, "metadata_raw": null });
    call(api(reqwest::Method::POST, &format!("/quests/{id}/enroll"), &token).json(&body)).await.map(drop)
}

pub async fn ack(token: String, channel: u64, message: u64) {
    fire(api(reqwest::Method::POST, &format!("/channels/{channel}/messages/{message}/ack"), &token).json(&json!({ "token": null }))).await
}

/// Moves a channel's read line back by hand ("Mark Unread"): `manual`
/// tells Discord not to treat it as having read up to there, and the
/// mention count is ours to give.
pub async fn ack_manual(token: String, channel: u64, message: u64, mentions: u32) {
    let body = json!({ "manual": true, "mention_count": mentions });
    fire(api(reqwest::Method::POST, &format!("/channels/{channel}/messages/{message}/ack"), &token).json(&body)).await
}

/// Marks many channels read in one request, as Discord does for "Mark As
/// Read" on a server.
pub async fn ack_bulk(token: String, read: Vec<(u64, u64)>) {
    let states: Vec<_> =
        read.iter().map(|(c, m)| json!({ "channel_id": c.to_string(), "message_id": m.to_string(), "read_state_type": 0 })).collect();
    fire(api(reqwest::Method::POST, "/read-states/ack-bulk", &token).json(&json!({ "read_states": states }))).await
}

/// What a mute applies to: a whole server, or one channel (or DM, whose
/// settings live under `@me`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuteTarget {
    Guild(u64),
    Channel { guild: Option<u64>, channel: u64 },
}

/// Mutes or unmutes notifications for a server or a channel. Discord keeps
/// these in the per-server notification settings.
pub async fn set_muted(token: String, target: MuteTarget, on: bool) -> Result<(), String> {
    let (guild, body) = match target {
        MuteTarget::Guild(g) => (g.to_string(), json!({ "muted": on })),
        MuteTarget::Channel { guild, channel } => (
            guild.map_or_else(|| "@me".to_owned(), |g| g.to_string()),
            json!({ "channel_overrides": { channel.to_string(): { "muted": on } } }),
        ),
    };
    call(api(reqwest::Method::PATCH, &format!("/users/@me/guilds/{guild}/settings"), &token).json(&body)).await.map(|_| ())
}

/// Sets when a server's messages notify: 0 all, 1 only @mentions, 2 nothing.
pub async fn set_notify(token: String, guild: u64, level: u8) -> Result<(), String> {
    let body = json!({ "message_notifications": level });
    call(api(reqwest::Method::PATCH, &format!("/users/@me/guilds/{guild}/settings"), &token).json(&body)).await.map(|_| ())
}

/// Closes a one-to-one DM. It only leaves our list; the messages stay and
/// it comes back when either side writes again.
pub async fn close_dm(token: String, channel: u64) -> Result<(), String> {
    call(api(reqwest::Method::DELETE, &format!("/channels/{channel}"), &token)).await.map(|_| ())
}

/// Rings the other people in a DM or group DM once we've joined its call.
pub async fn ring(token: String, channel: u64) -> Result<(), String> {
    call(api(reqwest::Method::POST, &format!("/channels/{channel}/call/ring"), &token).json(&json!({ "recipients": null }))).await.map(drop)
}

/// Stops our own phone ringing for an incoming DM call we're not taking.
pub async fn stop_ringing(token: String, channel: u64, me: u64) {
    fire(
        api(reqwest::Method::POST, &format!("/channels/{channel}/call/stop-ringing"), &token)
            .json(&json!({ "recipients": [me.to_string()] })),
    )
    .await
}

/// Opens (or finds) the DM with someone. Discord answers with the channel,
/// which also arrives as CHANNEL_CREATE; we only need its id to switch to it.
pub async fn open_dm(token: String, user: u64) -> Result<u64, String> {
    let body = call(api(reqwest::Method::POST, "/users/@me/channels", &token).json(&json!({ "recipients": [user.to_string()] }))).await?;
    let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    v["id"].as_str().and_then(|s| s.parse().ok()).ok_or_else(|| "no channel id in the answer".into())
}

/// Accepts a friend request (or sends one back).
pub async fn accept_friend(token: String, user: u64) -> Result<(), String> {
    call(api(reqwest::Method::PUT, &format!("/users/@me/relationships/{user}"), &token).json(&json!({}))).await.map(drop)
}

/// Sends a friend request by username, as the Add Friend box does.
pub async fn add_friend(token: String, username: String) -> Result<(), String> {
    let body = json!({ "username": username, "discriminator": null });
    call(api(reqwest::Method::POST, "/users/@me/relationships", &token).json(&body)).await.map(drop)
}

/// Removes a friend, or ignores or cancels a request.
pub async fn remove_relation(token: String, user: u64) -> Result<(), String> {
    call(api(reqwest::Method::DELETE, &format!("/users/@me/relationships/{user}"), &token)).await.map(drop)
}

/// A channel's pinned messages, newest first.
/// Pins or unpins a message. Needs Manage Messages in a server; anyone can
/// in a DM.
pub async fn pin(token: String, channel: u64, id: u64, on: bool) -> Result<(), String> {
    let method = if on { reqwest::Method::PUT } else { reqwest::Method::DELETE };
    call(api(method, &format!("/channels/{channel}/pins/{id}"), &token)).await.map(drop)
}

pub async fn fetch_pins(token: String, channel: u64) -> Result<Vec<Message>, String> {
    let body = call(api(reqwest::Method::GET, &format!("/channels/{channel}/pins"), &token)).await?;
    let raw: Vec<MessageRaw> = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    Ok(raw.into_iter().map(Message::from_raw).collect())
}

/// Sets our votes on a poll to exactly these answers; none takes them back.
pub async fn poll_vote(token: String, channel: u64, message: u64, answers: Vec<u32>) -> Result<(), String> {
    let ids: Vec<String> = answers.iter().map(u32::to_string).collect();
    let path = format!("/channels/{channel}/polls/{message}/answers/@me");
    call(api(reqwest::Method::PUT, &path, &token).json(&serde_json::json!({ "answer_ids": ids }))).await.map(drop)
}

/// Discord's inbox: the latest messages that mention you, across every
/// server and DM, newest first.
pub async fn mentions(token: String) -> Result<Vec<Message>, String> {
    let body = call(api(reqwest::Method::GET, "/users/@me/mentions?limit=25&roles=true&everyone=true", &token)).await?;
    let raw: Vec<MessageRaw> = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    Ok(raw.into_iter().map(Message::from_raw).collect())
}

/// Where a search looks: a whole server, or one DM or group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchIn {
    Guild(u64),
    Channel(u64),
}

/// Discord's message search: how many messages match in all, and the newest
/// page of them.
pub async fn search(token: String, scope: SearchIn, query: String) -> Result<(u32, Vec<Message>), String> {
    #[derive(serde::Deserialize)]
    struct Page {
        total_results: u32,
        // Each hit comes wrapped in its own list (Discord once sent context
        // messages alongside it); the hit itself is the first.
        messages: Vec<Vec<MessageRaw>>,
    }
    let path = match scope {
        SearchIn::Guild(g) => format!("/guilds/{g}/messages/search"),
        SearchIn::Channel(c) => format!("/channels/{c}/messages/search"),
    };
    let body = call(api(reqwest::Method::GET, &format!("{path}?content={}", percent_encode(&query)), &token)).await?;
    // A fresh index answers 202 with a note instead of results.
    let page: Page = serde_json::from_slice(&body).map_err(|_| "Discord is still indexing this, try again in a moment".to_string())?;
    let hits = page.messages.into_iter().filter_map(|group| group.into_iter().next()).map(Message::from_raw).collect();
    Ok((page.total_results, hits))
}

pub enum LoginResult {
    Token(String),
    Mfa(String),
}

/// The sign-in endpoints answer with JSON both on success and on failure, so
/// the status code alone doesn't tell what happened.
async fn sign_in(path: &str, body: Value) -> Result<(reqwest::StatusCode, Value), String> {
    let resp = client()
        .post(format!("{}{path}", api_base()))
        .header("X-Super-Properties", super_properties())
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    if v.get("captcha_key").is_some() || v.get("captcha_sitekey").is_some() {
        return Err("Discord asked for a captcha. Log in with your token instead.".into());
    }
    Ok((status, v))
}

pub async fn login(email: String, password: String) -> Result<LoginResult, String> {
    let (status, v) = sign_in("/auth/login", json!({ "login": email, "password": password, "undelete": false })).await?;
    if let Some(t) = v["token"].as_str() {
        return Ok(LoginResult::Token(t.to_owned()));
    }
    match v["ticket"].as_str() {
        Some(ticket) if v["mfa"].as_bool() == Some(true) => Ok(LoginResult::Mfa(ticket.to_owned())),
        _ => Err(err_text(status, &v.to_string())),
    }
}

pub async fn login_mfa(ticket: String, code: String) -> Result<String, String> {
    let (status, v) = sign_in("/auth/mfa/totp", json!({ "code": code, "ticket": ticket })).await?;
    v["token"].as_str().map(str::to_owned).ok_or_else(|| err_text(status, &v.to_string()))
}

/// Trades the ticket from a scanned QR code for the token, still encrypted to our key.
pub async fn remote_auth_login(ticket: String) -> Result<String, String> {
    let (status, v) = sign_in("/users/@me/remote-auth/login", json!({ "ticket": ticket })).await?;
    v["encrypted_token"].as_str().map(str::to_owned).ok_or_else(|| err_text(status, &v.to_string()))
}

/// Downloads a picture and decodes it on a blocking thread, so decoding never
/// stalls the socket. At most four run at once: opening a busy channel would
/// otherwise hold every picture's encoded and decoded bytes at the same moment.
async fn fetch_decoded<T: Send + 'static>(
    url: String,
    decode: impl FnOnce(&[u8]) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    static SLOTS: Semaphore = Semaphore::const_new(4);
    let _slot = SLOTS.acquire().await.map_err(|e| e.to_string())?;
    let bytes = call(client().get(&url)).await?;
    tokio::task::spawn_blocking(move || decode(&bytes)).await.map_err(|e| e.to_string())?
}

fn rgba_handle(img: image::RgbaImage) -> iced_core::image::Handle {
    let (w, h) = img.dimensions();
    iced_core::image::Handle::from_rgba(w, h, img.into_raw())
}

/// A centered square of the picture at `side` pixels, for round and rounded cut-outs.
fn square(bytes: &[u8], side: u32) -> Result<image::RgbaImage, String> {
    let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let (w, h) = (img.width(), img.height());
    let s = w.min(h);
    Ok(img.crop_imm((w - s) / 2, (h - s) / 2, s, s).resize_exact(side, side, image::imageops::FilterType::Triangle).into_rgba8())
}

/// A picture (already shrunk by the media proxy), at no more than `max_w` x `max_h`.
pub async fn fetch_image(url: String, max_w: u32, max_h: u32) -> Result<iced_core::image::Handle, String> {
    fetch_decoded(url, move |bytes| {
        let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
        let img =
            if img.width() > max_w || img.height() > max_h { img.resize(max_w, max_h, image::imageops::FilterType::Triangle) } else { img };
        Ok(rgba_handle(img.into_rgba8()))
    })
    .await
}

/// An animated profile picture or decoration, decoded into frames.
pub async fn fetch_anim(url: String, shape: crate::anim::Shape) -> Result<Arc<crate::anim::Anim>, String> {
    fetch_decoded(url, move |bytes| crate::anim::decode(bytes, shape).map(Arc::new)).await
}

/// A profile picture, cut to a circle in the pixels themselves: tiny-skia
/// can't clip images to a rounded shape.
pub async fn fetch_face(url: String, side: u32) -> Result<iced_core::image::Handle, String> {
    fetch_decoded(url, move |bytes| {
        let mut img = square(bytes, side)?;
        round_mask(&mut img);
        Ok(rgba_handle(img))
    })
    .await
}

/// A server picture cut two ways: a circle, and the rounded square it turns
/// into when hovered or selected.
pub async fn fetch_guild_icon(url: String, side: u32) -> Result<(iced_core::image::Handle, iced_core::image::Handle), String> {
    fetch_decoded(url, move |bytes| {
        let img = square(bytes, side)?;
        let mut round = img.clone();
        round_mask(&mut round);
        let mut rounded = img;
        rounded_square_mask(&mut rounded, side as f32 / 3.0);
        Ok((rgba_handle(round), rgba_handle(rounded)))
    })
    .await
}

/// Multiplies alpha by an anti-aliased square with corners of radius `r`.
pub fn rounded_square_mask(img: &mut image::RgbaImage, r: f32) {
    let side = img.width() as f32;
    for (x, y, p) in img.enumerate_pixels_mut() {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let dx = (r - px).max(px - (side - r)).max(0.0);
        let dy = (r - py).max(py - (side - r)).max(0.0);
        let cover = (r - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
        p.0[3] = (p.0[3] as f32 * cover) as u8;
    }
}

/// Multiplies alpha by an anti-aliased circle that fills the image.
pub fn round_mask(img: &mut image::RgbaImage) {
    let side = img.width() as f32;
    let r = side / 2.0;
    for (x, y, p) in img.enumerate_pixels_mut() {
        let dx = x as f32 + 0.5 - r;
        let dy = y as f32 + 0.5 - r;
        let cover = (r - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
        p.0[3] = (p.0[3] as f32 * cover) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    #[tokio::test]
    async fn uploads_count_as_they_go() {
        let file: Arc<[u8]> = vec![7u8; CHUNK * 2 + 10].into();
        let sent = Arc::new(AtomicU64::new(0));
        let mut chunks = std::pin::pin!(counted(file.clone(), sent.clone()));
        let first = chunks.next().await.unwrap().unwrap();
        // Only what the connection has taken so far is counted.
        assert_eq!((first.len(), sent.load(Ordering::Relaxed)), (CHUNK, CHUNK as u64));
        let rest: Vec<_> = chunks.map(|c| c.unwrap().len()).collect().await;
        assert_eq!(rest, [CHUNK, 10]);
        assert_eq!(sent.load(Ordering::Relaxed), file.len() as u64);
    }
}
