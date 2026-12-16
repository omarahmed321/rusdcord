//! A copy of the last READY and of each channel's newest messages on disk,
//! so the app shows your servers and chats the moment it opens, then
//! catches up while you read, instead of a blank window until the gateway
//! answers (a second or more on a big account).
//!
//! It keeps what Discord's own app keeps: the server list and recent
//! messages. Each account gets its own folder, named by a hash of its token,
//! so a second login never sees the first one's chats; logging out deletes
//! the folder. Writes happen on a short-lived thread, never in the way of
//! the UI or the gateway.

use std::path::PathBuf;
use std::sync::Mutex;

use sha2::{Digest, Sha256};

use crate::model::{Message, MessageRaw, ReadyRaw, Store};

/// Channels whose messages we keep; the least recently opened go first.
const MAX_CHANNELS: usize = 200;

static ACCOUNT_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Picks the folder for this token's account (None after logout).
pub fn set_account(token: Option<&str>) {
    let dir = token.and_then(|t| {
        let hash = Sha256::digest(t.as_bytes());
        let name: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
        Some(dirs::cache_dir()?.join("rusdcord").join(name))
    });
    if let Ok(mut d) = ACCOUNT_DIR.lock() {
        *d = dir;
    }
}

fn account_dir() -> Option<PathBuf> {
    ACCOUNT_DIR.lock().ok()?.clone()
}

/// The store as the last READY left it, if one was saved.
pub fn load_ready() -> Option<Store> {
    let text = std::fs::read(account_dir()?.join("ready.json")).ok()?;
    let raw: ReadyRaw = serde_json::from_slice(&text).ok()?;
    Some(Store::from_ready(raw))
}

/// Saves READY's payload as it came.
pub fn save_ready(json: String) {
    if let Some(dir) = account_dir() {
        write_later(dir.join("ready.json"), json.into_bytes());
    }
}

/// The newest messages last fetched for a channel, oldest first.
pub fn load_messages(channel: u64) -> Option<Vec<Message>> {
    let text = std::fs::read(account_dir()?.join("messages").join(format!("{channel}.json"))).ok()?;
    let raw: Vec<MessageRaw> = serde_json::from_slice(&text).ok()?;
    Some(raw.into_iter().rev().map(Message::from_raw).collect())
}

/// Saves a channel's newest page of messages, as the API sent it.
pub fn save_messages(channel: u64, body: bytes::Bytes) {
    if let Some(dir) = account_dir() {
        write_later(dir.join("messages").join(format!("{channel}.json")), body.to_vec());
    }
}

/// Deletes this account's cache (on logout).
pub fn clear() {
    if let Some(dir) = account_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Writes through a temporary file and a rename, so a crash mid-write
/// leaves the old copy rather than half a file.
fn write_later(path: PathBuf, bytes: Vec<u8>) {
    std::thread::spawn(move || {
        let Some(parent) = path.parent() else { return };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let tmp = path.with_extension("tmp");
        if write_private(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
        if parent.ends_with("messages") {
            prune(parent);
        }
    });
}

/// Only this user may read the cache: it holds their messages.
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(path)?.write_all(bytes)
}

/// Keeps the newest `MAX_CHANNELS` channel files.
fn prune(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> =
        entries.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
    if files.len() <= MAX_CHANNELS {
        return;
    }
    files.sort_unstable_by_key(|f| std::cmp::Reverse(f.0));
    for (_, p) in files.drain(MAX_CHANNELS..) {
        let _ = std::fs::remove_file(p);
    }
}
