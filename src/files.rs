//! Picking files to upload: the desktop's own file dialog (the XDG portal on
//! Linux, so it is the GTK or KDE dialog you already use; the system dialog on
//! Windows), and reading what was picked or dropped on the window.

use std::path::{Path, PathBuf};

use crate::net::Upload;

/// Discord's upload limit for accounts without Nitro.
pub const MAX_BYTES: u64 = 10 * 1024 * 1024;

#[cfg(target_os = "linux")]
pub async fn pick() -> Result<Vec<PathBuf>, String> {
    use ashpd::desktop::file_chooser::SelectedFiles;
    let req = SelectedFiles::open_file().title("Upload a file").modal(true).multiple(true).send().await.map_err(|e| e.to_string())?;
    match req.response() {
        Ok(files) => Ok(files.uris().iter().filter_map(|u| file_path(u.as_str())).collect()),
        // Cancelled.
        Err(ashpd::Error::Response(_)) => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(windows)]
pub async fn pick() -> Result<Vec<PathBuf>, String> {
    let files = rfd::AsyncFileDialog::new().set_title("Upload a file").pick_files().await.unwrap_or_default();
    Ok(files.into_iter().map(|f| f.path().to_path_buf()).collect())
}

#[cfg(not(any(target_os = "linux", windows)))]
pub async fn pick() -> Result<Vec<PathBuf>, String> {
    Err("No file dialog on this system. Drop the file on the window instead.".into())
}

/// A local path from a file:// URI.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn file_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = bytes.get(i + 1..i + 3)
            && let Some(b) = std::str::from_utf8(hex).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
    }
    #[cfg(not(unix))]
    {
        Some(PathBuf::from(String::from_utf8(out).ok()?))
    }
}

/// Reads files for upload, refusing any over Discord's limit.
pub async fn read(paths: Vec<PathBuf>) -> Result<Vec<Upload>, String> {
    let mut out = Vec::new();
    for p in paths {
        let meta = tokio::fs::metadata(&p).await.map_err(|e| format!("{}: {e}", name(&p)))?;
        if !meta.is_file() {
            continue;
        }
        if meta.len() > MAX_BYTES {
            return Err(format!("{} is over Discord's 10 MB limit.", name(&p)));
        }
        let bytes = tokio::fs::read(&p).await.map_err(|e| format!("{}: {e}", name(&p)))?;
        out.push(Upload { name: name(&p), mime: mime(&p).to_owned(), bytes: bytes.into() });
    }
    Ok(out)
}

fn name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into())
}

pub fn mime(p: &Path) -> &'static str {
    let ext = p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "txt" | "log" | "md" | "rs" | "py" | "toml" | "json" => "text/plain; charset=utf-8",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_portal_uris() {
        assert_eq!(file_path("file:///home/o/My%20File.txt"), Some(PathBuf::from("/home/o/My File.txt")));
        assert_eq!(file_path("file:///home/o/%D9%85.png"), Some(PathBuf::from("/home/o/م.png")));
        assert_eq!(file_path("https://x"), None);
    }
}
