//! QR code login through Discord's remote-auth gateway: the phone app scans
//! the code and approves, and the token comes back encrypted to our key.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures::channel::mpsc::Sender;
use futures_util::{SinkExt, StreamExt};
use iced_core::image;
use rsa::pkcs8::EncodePublicKey;
use rsa::{Oaep, RsaPrivateKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::net;

#[derive(Debug, Clone)]
pub enum Event {
    /// A fresh code to show.
    Code(image::Handle),
    /// Someone scanned it; waiting for them to approve on the phone.
    Scanned(String),
    Token(String),
    /// The phone said no, or the code ran out. A new code is one click away.
    Ended(String),
}

pub fn gateway_url() -> String {
    std::env::var("RUSDCORD_REMOTE_AUTH").unwrap_or_else(|_| "wss://remote-auth-gateway.discord.gg/?v=2".into())
}

/// Runs one QR session and reports what happens. Never returns early without
/// sending `Token` or `Ended`.
pub async fn run(mut out: Sender<Event>) {
    // The docs and older clients disagree on the shape of the nonce proof, so
    // if the handshake is refused once, try the other shape.
    let mut last = String::new();
    for variant in [Proof::Nonce, Proof::Sha256] {
        match session(variant, &mut out).await {
            Ok(()) => return,
            Err(Fail::Handshake(e)) => last = e,
            Err(Fail::Other(e)) => {
                let _ = out.send(Event::Ended(e)).await;
                return;
            }
        }
    }
    let _ = out.send(Event::Ended(format!("Discord refused the QR login ({last}). Use a token or your password."))).await;
}

#[derive(Clone, Copy)]
enum Proof {
    Nonce,
    Sha256,
}

enum Fail {
    Handshake(String),
    Other(String),
}

async fn session(variant: Proof, out: &mut Sender<Event>) -> Result<(), Fail> {
    let key = tokio::task::spawn_blocking(|| RsaPrivateKey::new(&mut rand_core::OsRng, 2048))
        .await
        .map_err(|e| Fail::Other(e.to_string()))?
        .map_err(|e| Fail::Other(e.to_string()))?;
    let spki = key.to_public_key().to_public_key_der().map_err(|e| Fail::Other(e.to_string()))?;
    let decrypt = |b64: &str| -> Result<Vec<u8>, String> {
        let data = STANDARD.decode(b64).map_err(|e| e.to_string())?;
        key.decrypt(Oaep::new::<Sha256>(), &data).map_err(|e| e.to_string())
    };

    let mut req = gateway_url().into_client_request().map_err(|e| Fail::Other(e.to_string()))?;
    req.headers_mut().insert("Origin", "https://discord.com".parse().unwrap());
    req.headers_mut().insert("User-Agent", net::user_agent().parse().unwrap());
    let connector = tokio_tungstenite::Connector::Rustls(net::tls_config_http1());
    let mut ws =
        match timeout(Duration::from_secs(20), tokio_tungstenite::connect_async_tls_with_config(req, None, false, Some(connector))).await {
            Ok(Ok((ws, _))) => ws,
            _ => return Err(Fail::Other("Can't reach Discord for a QR code.".into())),
        };

    let mut beat = Duration::from_secs(41);
    let mut next_beat = Instant::now() + beat;
    let mut deadline = Instant::now() + Duration::from_secs(150);
    let mut shown = false;
    loop {
        let wait = next_beat.min(deadline);
        let msg = match tokio::time::timeout_at(wait, ws.next()).await {
            Err(_) if Instant::now() >= deadline => {
                let _ = ws.close(None).await;
                return Err(Fail::Other("The QR code expired.".into()));
            }
            Err(_) => {
                let _ = ws.send(WsMsg::text(json!({"op": "heartbeat"}).to_string())).await;
                next_beat = Instant::now() + beat;
                continue;
            }
            Ok(None) => return Err(closed(shown, None)),
            Ok(Some(Err(e))) => return Err(closed(shown, Some(e.to_string()))),
            Ok(Some(Ok(m))) => m,
        };
        let text = match msg {
            WsMsg::Text(t) => t,
            WsMsg::Close(f) => {
                let code = f.as_ref().map(|f| u16::from(f.code)).unwrap_or(1000);
                if code == 4003 {
                    return Err(Fail::Other("The QR code expired.".into()));
                }
                return Err(closed(shown, Some(format!("closed {code}"))));
            }
            _ => continue,
        };
        let v: Value = serde_json::from_str(&text).unwrap_or_default();
        match v["op"].as_str().unwrap_or("") {
            "hello" => {
                if let Some(ms) = v["heartbeat_interval"].as_u64() {
                    beat = Duration::from_millis(ms.max(1000));
                    next_beat = Instant::now() + beat;
                }
                if let Some(ms) = v["timeout_ms"].as_u64() {
                    deadline = Instant::now() + Duration::from_millis(ms);
                }
                let init = json!({"op": "init", "encoded_public_key": STANDARD.encode(spki.as_bytes())});
                ws.send(WsMsg::text(init.to_string())).await.map_err(|e| Fail::Other(e.to_string()))?;
            }
            "nonce_proof" => {
                let nonce = decrypt(v["encrypted_nonce"].as_str().unwrap_or("")).map_err(Fail::Handshake)?;
                let reply = match variant {
                    Proof::Nonce => {
                        json!({"op": "nonce_proof", "nonce": URL_SAFE_NO_PAD.encode(&nonce)})
                    }
                    Proof::Sha256 => {
                        json!({"op": "nonce_proof", "proof": URL_SAFE_NO_PAD.encode(Sha256::digest(&nonce))})
                    }
                };
                ws.send(WsMsg::text(reply.to_string())).await.map_err(|e| Fail::Other(e.to_string()))?;
            }
            "pending_remote_init" => {
                let fp = v["fingerprint"].as_str().unwrap_or("");
                if fp != URL_SAFE_NO_PAD.encode(Sha256::digest(spki.as_bytes())) {
                    return Err(Fail::Other("Discord sent a QR code for a different key. Try again.".into()));
                }
                shown = true;
                let _ = out.send(Event::Code(render(&format!("https://discord.com/ra/{fp}")))).await;
            }
            "pending_ticket" => {
                let user = decrypt(v["encrypted_user_payload"].as_str().unwrap_or("")).unwrap_or_default();
                let user = String::from_utf8_lossy(&user);
                // id:discriminator:avatar:username
                let name = user.splitn(4, ':').nth(3).unwrap_or("").to_owned();
                let _ = out.send(Event::Scanned(name)).await;
            }
            "pending_login" => {
                let ticket = v["ticket"].as_str().unwrap_or("").to_owned();
                let _ = ws.close(None).await;
                let enc = net::remote_auth_login(ticket).await.map_err(Fail::Other)?;
                let token = decrypt(&enc).map_err(|_| Fail::Other("Couldn't read the token Discord sent back.".into()))?;
                let token = String::from_utf8(token).map_err(|_| Fail::Other("Couldn't read the token Discord sent back.".into()))?;
                let _ = out.send(Event::Token(token)).await;
                return Ok(());
            }
            "cancel" => {
                let _ = ws.close(None).await;
                return Err(Fail::Other("The login was cancelled on the phone.".into()));
            }
            _ => {}
        }
    }
}

/// A close before the code appeared means the handshake was refused.
fn closed(shown: bool, why: Option<String>) -> Fail {
    let why = why.unwrap_or_else(|| "connection closed".into());
    if shown { Fail::Other(format!("The QR login stopped ({why}).")) } else { Fail::Handshake(why) }
}

/// Draws the code as dark modules on white, with the usual quiet border.
pub fn render(data: &str) -> image::Handle {
    let Ok(code) = qrcode::QrCode::with_error_correction_level(data, qrcode::EcLevel::L) else {
        return image::Handle::from_rgba(1, 1, vec![255; 4]);
    };
    let n = code.width();
    let colors = code.to_colors();
    let (scale, quiet) = (4usize, 2usize);
    let side = (n + 2 * quiet) * scale;
    let mut px = vec![255u8; side * side * 4];
    for (i, c) in colors.iter().enumerate() {
        if *c != qrcode::Color::Dark {
            continue;
        }
        let (mx, my) = (i % n + quiet, i / n + quiet);
        for y in my * scale..(my + 1) * scale {
            for x in mx * scale..(mx + 1) * scale {
                let o = (y * side + x) * 4;
                px[o..o + 3].copy_from_slice(&[0x1e, 0x1f, 0x22]);
            }
        }
    }
    image::Handle::from_rgba(side as u32, side as u32, px)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oaep_round_trip_and_fingerprint() {
        let key = RsaPrivateKey::new(&mut rand_core::OsRng, 1024).unwrap();
        let enc = key.to_public_key().encrypt(&mut rand_core::OsRng, Oaep::new::<Sha256>(), b"hello").unwrap();
        assert_eq!(key.decrypt(Oaep::new::<Sha256>(), &enc).unwrap(), b"hello");
        let spki = key.to_public_key().to_public_key_der().unwrap();
        assert_eq!(URL_SAFE_NO_PAD.encode(Sha256::digest(spki.as_bytes())).len(), 43);
    }
}
