//! HTTP to Discord's REST API and CDN, and the TLS setup shared with the gateway.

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
        let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
            provider,
        ))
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
    req.header("Authorization", token)
        .header("X-Super-Properties", super_properties())
        .header("X-Discord-Locale", "en-US")
}

fn err_text(status: reqwest::StatusCode, body: &str) -> String {
    let msg = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| body.chars().take(200).collect());
    format!("{} {}", status.as_u16(), msg)
}

pub async fn fetch_messages(
    token: String,
    channel: u64,
    before: Option<u64>,
) -> Result<Vec<Message>, String> {
    let mut url = format!("{}/channels/{channel}/messages?limit=50", api_base());
    if let Some(b) = before {
        url.push_str(&format!("&before={b}"));
    }
    let resp = authed(client().get(url), &token).send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let body = resp.bytes().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(err_text(status, &String::from_utf8_lossy(&body)));
    }
    let raw: Vec<MessageRaw> = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    // API returns newest first; keep oldest first.
    Ok(raw.into_iter().rev().map(Message::from_raw).collect())
}

pub async fn send_message(token: String, channel: u64, content: String, nonce: String) -> Result<(), String> {
    let url = format!("{}/channels/{channel}/messages", api_base());
    let body = json!({ "content": content, "nonce": nonce, "tts": false, "flags": 0 });
    let resp = authed(client().post(url), &token).json(&body).send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(err_text(status, &resp.text().await.unwrap_or_default()))
    }
}

/// Sends a long message as a `message.txt` attachment, the way Discord does.
pub async fn send_text_file(token: String, channel: u64, content: String, nonce: String) -> Result<(), String> {
    send_file(token, channel, String::new(), nonce, "message.txt", "text/plain; charset=utf-8", content.into_bytes()).await
}

/// Sends a message with one file attached.
pub async fn send_file(
    token: String,
    channel: u64,
    content: String,
    nonce: String,
    filename: &str,
    mime: &str,
    bytes: Vec<u8>,
) -> Result<(), String> {
    let file = Upload { name: filename.to_owned(), mime: mime.to_owned(), bytes: bytes.into() };
    send_files(token, channel, content, nonce, vec![file], None).await
}

/// A file going out with a message.
#[derive(Debug, Clone)]
pub struct Upload {
    pub name: String,
    pub mime: String,
    pub bytes: std::sync::Arc<[u8]>,
}

/// A voice message's length in seconds and its waveform (base64, one byte of
/// loudness per step), which Discord draws in the message.
#[derive(Debug, Clone)]
pub struct VoiceNote {
    pub seconds: f32,
    pub waveform: String,
}

/// Sends a message with files attached, the way Discord's client does for
/// small uploads (multipart with payload_json). With `voice`, the one file is
/// sent as a voice message.
pub async fn send_files(token: String, channel: u64, content: String, nonce: String, files: Vec<Upload>, voice: Option<VoiceNote>) -> Result<(), String> {
    let url = format!("{}/channels/{channel}/messages", api_base());
    let attachments: Vec<Value> = files
        .iter()
        .enumerate()
        .map(|(i, f)| match &voice {
            Some(v) => json!({ "id": i.to_string(), "filename": f.name, "duration_secs": v.seconds, "waveform": v.waveform }),
            None => json!({ "id": i.to_string(), "filename": f.name }),
        })
        .collect();
    let payload = json!({
        "content": content,
        "nonce": nonce,
        "tts": false,
        // 8192: IS_VOICE_MESSAGE.
        "flags": if voice.is_some() { 8192 } else { 0 },
        "attachments": attachments,
    });
    let mut form = reqwest::multipart::Form::new().text("payload_json", payload.to_string());
    for (i, f) in files.into_iter().enumerate() {
        let part = reqwest::multipart::Part::bytes(f.bytes.to_vec()).file_name(f.name).mime_str(&f.mime).map_err(|e| e.to_string())?;
        form = form.part(format!("files[{i}]"), part);
    }
    let resp = authed(client().post(url), &token).multipart(form).send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(err_text(status, &resp.text().await.unwrap_or_default()))
    }
}

/// Saves our status in Discord's settings, so it shows the same on every
/// device. The live change goes over the gateway; this only makes it stick.
pub async fn save_status(token: String, status: String) {
    let url = format!("{}/users/@me/settings", api_base());
    let _ = authed(client().patch(url), &token).json(&json!({ "status": status })).send().await;
}

/// Downloads a file, for playing a voice message.
pub async fn fetch_bytes(url: String) -> Result<Vec<u8>, String> {
    let resp = client().get(&url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(resp.status().to_string());
    }
    Ok(resp.bytes().await.map_err(|e| e.to_string())?.to_vec())
}

/// The Quests offered to this account.
pub async fn fetch_quests(token: String) -> Result<Vec<crate::model::Quest>, String> {
    let url = format!("{}/quests/@me", api_base());
    let resp = authed(client().get(url), &token).send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let body = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(err_text(status, &body));
    }
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    Ok(crate::model::Quest::list(&v))
}

/// Accepts a Quest, as the Accept Quest button in Discord does.
pub async fn enroll_quest(token: String, id: String) -> Result<(), String> {
    let url = format!("{}/quests/{id}/enroll", api_base());
    let resp = authed(client().post(url), &token)
        .json(&json!({ "location": 11, "is_targeted": false, "metadata_raw": null }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    if status.is_success() { Ok(()) } else { Err(err_text(status, &resp.text().await.unwrap_or_default())) }
}

pub async fn ack(token: String, channel: u64, message: u64) {
    let url = format!("{}/channels/{channel}/messages/{message}/ack", api_base());
    let _ = authed(client().post(url), &token).json(&json!({ "token": null })).send().await;
}

/// Rings the other people in a DM or group DM once we've joined its call.
pub async fn ring(token: String, channel: u64) -> Result<(), String> {
    let url = format!("{}/channels/{channel}/call/ring", api_base());
    let resp = authed(client().post(url), &token).json(&json!({ "recipients": null })).send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    if status.is_success() { Ok(()) } else { Err(err_text(status, &resp.text().await.unwrap_or_default())) }
}

/// Stops our own phone ringing for an incoming DM call we're not taking.
pub async fn stop_ringing(token: String, channel: u64, me: u64) {
    let url = format!("{}/channels/{channel}/call/stop-ringing", api_base());
    let _ = authed(client().post(url), &token).json(&json!({ "recipients": [me.to_string()] })).send().await;
}

pub enum LoginResult {
    Token(String),
    Mfa(String),
}

pub async fn login(email: String, password: String) -> Result<LoginResult, String> {
    let url = format!("{}/auth/login", api_base());
    let body = json!({ "login": email, "password": password, "undelete": false });
    let resp = client()
        .post(url)
        .header("X-Super-Properties", super_properties())
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    if let Some(t) = v["token"].as_str() {
        return Ok(LoginResult::Token(t.to_owned()));
    }
    if v["mfa"].as_bool() == Some(true)
        && let Some(ticket) = v["ticket"].as_str() {
            return Ok(LoginResult::Mfa(ticket.to_owned()));
        }
    if v.get("captcha_key").is_some() || v.get("captcha_sitekey").is_some() {
        return Err("Discord asked for a captcha. Log in with your token instead.".into());
    }
    Err(err_text(status, &v.to_string()))
}

pub async fn login_mfa(ticket: String, code: String) -> Result<String, String> {
    let url = format!("{}/auth/mfa/totp", api_base());
    let resp = client()
        .post(url)
        .header("X-Super-Properties", super_properties())
        .json(&json!({ "code": code, "ticket": ticket }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    v["token"].as_str().map(str::to_owned).ok_or_else(|| err_text(status, &v.to_string()))
}

/// At most four pictures download and decode at once.
fn image_slots() -> &'static Semaphore {
    static S: Semaphore = Semaphore::const_new(4);
    &S
}

/// Downloads a picture (already shrunk by the media proxy) and decodes it to
/// RGBA at no more than `max_w` x `max_h`.
pub async fn fetch_image(url: String, max_w: u32, max_h: u32) -> Result<iced::widget::image::Handle, String> {
    let _slot = image_slots().acquire().await.map_err(|e| e.to_string())?;
    let resp = client().get(&url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(resp.status().to_string());
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    // Decoding is CPU work; keep it off the async reactor.
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
        drop(bytes);
        let img = if img.width() > max_w || img.height() > max_h {
            img.resize(max_w, max_h, image::imageops::FilterType::Triangle)
        } else {
            img
        };
        let rgba = img.into_rgba8();
        let (w, h) = rgba.dimensions();
        Ok(iced::widget::image::Handle::from_rgba(w, h, rgba.into_raw()))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// An animated profile picture or decoration, decoded into frames.
pub async fn fetch_anim(url: String, shape: crate::anim::Shape) -> Result<std::sync::Arc<crate::anim::Anim>, String> {
    let _slot = image_slots().acquire().await.map_err(|e| e.to_string())?;
    let resp = client().get(&url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(resp.status().to_string());
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || crate::anim::decode(&bytes, shape).map(std::sync::Arc::new))
        .await
        .map_err(|e| e.to_string())?
}

/// A profile picture: cropped to a centered square, scaled to `side`, and cut
/// to a circle in the pixels themselves so no renderer clipping is needed.
pub async fn fetch_face(url: String, side: u32) -> Result<iced::widget::image::Handle, String> {
    let _slot = image_slots().acquire().await.map_err(|e| e.to_string())?;
    let resp = client().get(&url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(resp.status().to_string());
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
        drop(bytes);
        let (w, h) = (img.width(), img.height());
        let s = w.min(h);
        let img = img.crop_imm((w - s) / 2, (h - s) / 2, s, s).resize_exact(side, side, image::imageops::FilterType::Triangle);
        let mut rgba = img.into_rgba8();
        round_mask(&mut rgba);
        Ok(iced::widget::image::Handle::from_rgba(side, side, rgba.into_raw()))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A server picture, cut two ways: a circle, and the rounded square it turns
/// into when hovered or selected (the renderer can't round images itself).
pub async fn fetch_guild_icon(url: String, side: u32) -> Result<(iced::widget::image::Handle, iced::widget::image::Handle), String> {
    let _slot = image_slots().acquire().await.map_err(|e| e.to_string())?;
    let resp = client().get(&url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(resp.status().to_string());
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
        drop(bytes);
        let (w, h) = (img.width(), img.height());
        let s = w.min(h);
        let img = img.crop_imm((w - s) / 2, (h - s) / 2, s, s).resize_exact(side, side, image::imageops::FilterType::Triangle).into_rgba8();
        let mut round = img.clone();
        round_mask(&mut round);
        let mut square = img;
        rounded_square_mask(&mut square, side as f32 / 3.0);
        Ok((iced::widget::image::Handle::from_rgba(side, side, round.into_raw()), iced::widget::image::Handle::from_rgba(side, side, square.into_raw())))
    })
    .await
    .map_err(|e| e.to_string())?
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

/// Trades the ticket from a scanned QR code for the token, still encrypted to our key.
pub async fn remote_auth_login(ticket: String) -> Result<String, String> {
    let url = format!("{}/users/@me/remote-auth/login", api_base());
    let resp = client()
        .post(url)
        .header("X-Super-Properties", super_properties())
        .json(&json!({ "ticket": ticket }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    if v.get("captcha_key").is_some() || v.get("captcha_sitekey").is_some() {
        return Err("Discord asked for a captcha. Log in with your token instead.".into());
    }
    v["encrypted_token"].as_str().map(str::to_owned).ok_or_else(|| err_text(status, &v.to_string()))
}
