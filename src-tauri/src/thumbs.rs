//! `thumb://` protocol: serves remote thumbnails/avatars through a disk cache
//! so grids load instantly on revisit and work offline.
//!
//! The UI requests `convertFileSrc(remoteUrl, "thumb")`, so the remote URL
//! arrives percent-encoded as the request path.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use sha2::{Digest, Sha256};
use tauri::http::{header, Request, Response, StatusCode};

use crate::core::Core;

const MAX_BYTES: usize = 25 * 1024 * 1024;

/// Icons of the external file hosts, shown next to downloads. (The sites'
/// own icons are on their own hosts, which are allowed anyway.)
const HOST_ICONS: [&str; 13] = [
    "https://mega.nz/favicon.ico",
    "https://drive.google.com/favicon.ico",
    "https://catbox.moe/favicon.ico",
    "https://pixeldrain.com/favicon.ico",
    "https://www.dropbox.com/favicon.ico",
    "https://www.redgifs.com/favicon.ico",
    "https://gofile.io/favicon.ico",
    "https://www.mediafire.com/favicon.ico",
    "https://bunkr.cr/favicon.ico",
    "https://krakenfiles.com/favicon.ico",
    "https://workupload.com/favicon.ico",
    "https://files.fm/favicon.ico",
    "https://onedrive.live.com/favicon.ico",
];

fn cache_path(dir: &Path, url: &str) -> PathBuf {
    let key = hex::encode(Sha256::digest(url.as_bytes()));
    dir.join(&key[..2]).join(&key)
}

fn sniff(b: &[u8]) -> &'static str {
    match b {
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [b'G', b'I', b'F', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        [_, _, _, _, b'f', b't', b'y', b'p', b'a', b'v', b'i', b'f', ..] => "image/avif",
        [0, 0, 1, 0, ..] => "image/x-icon",
        _ if b.starts_with(b"<svg") || b.starts_with(b"<?xml") => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

fn respond(status: StatusCode, body: Vec<u8>) -> Response<Vec<u8>> {
    let ct = if status.is_success() {
        sniff(&body)
    } else {
        "text/plain"
    };
    // A failure is never kept: the next look tries again.
    let cache = if status.is_success() {
        "public, max-age=31536000, immutable"
    } else {
        "no-store"
    };
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, ct)
        .header(header::CACHE_CONTROL, cache)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(body)
        .unwrap()
}

pub async fn handle(core: Arc<Core>, req: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let raw = req.uri().path().trim_start_matches('/');
    let url = match urlencoding::decode(raw) {
        Ok(u) => u.into_owned(),
        Err(_) => return respond(StatusCode::BAD_REQUEST, b"bad url".to_vec()),
    };
    if !url.starts_with("https://")
        || !(core.http.is_known_host(&url) || HOST_ICONS.contains(&url.as_str()) || crate::boorus::Booru::is_booru_host(&url))
    {
        return respond(StatusCode::FORBIDDEN, b"host not allowed".to_vec());
    }
    let path = cache_path(&core.thumbs_dir, &url);
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) if sniff(&bytes) != "image/gif" => return respond(StatusCode::OK, bytes),
        Ok(bytes) => bytes, // Convert cached copies from versions that played GIF thumbnails.
        Err(_) => match fetch(&core, &url).await {
            Ok(bytes) => bytes,
            Err(code) => return respond(code, Vec::new()),
        },
    };
    let mime = sniff(&bytes);
    if !mime.starts_with("image/") {
        return respond(StatusCode::BAD_GATEWAY, Vec::new());
    }
    let bytes = if mime == "image/gif" {
        let Ok(_turn) = crate::media::SHRINKING.acquire().await else {
            return respond(StatusCode::SERVICE_UNAVAILABLE, Vec::new());
        };
        match tokio::task::spawn_blocking(move || crate::media::gif_thumb_bytes(&bytes)).await {
            Ok(Ok(still)) => still,
            // Never serve the animation as a fallback in a gallery.
            _ => return respond(StatusCode::UNPROCESSABLE_ENTITY, Vec::new()),
        }
    } else {
        bytes
    };
    if let Some(dir) = path.parent() {
        let _ = tokio::fs::create_dir_all(dir).await;
    }
    let tmp = path.with_extension("tmp");
    if tokio::fs::write(&tmp, &bytes).await.is_ok() {
        let _ = tokio::fs::rename(&tmp, &path).await;
    }
    respond(StatusCode::OK, bytes)
}

/// Thumbnails fetched at once from one booru: a page of 60 at once gets
/// rate limited (and the boorus are run by volunteers).
const BOORU_AT_ONCE: usize = 4;

fn booru_gate(b: crate::boorus::Booru) -> Arc<tokio::sync::Semaphore> {
    static GATES: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<&'static str, Arc<tokio::sync::Semaphore>>>> =
        std::sync::LazyLock::new(Default::default);
    GATES
        .lock()
        .entry(b.key())
        .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(BOORU_AT_ONCE)))
        .clone()
}

async fn fetch(core: &Core, url: &str) -> Result<Vec<u8>, StatusCode> {
    let mut network = core.http.network.enter().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let gate = crate::boorus::Booru::for_url(url).map(booru_gate);
    let _turn = match &gate {
        Some(g) => Some(network.run(g.acquire()).await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?),
        None => None,
    };
    let req = crate::boorus::Booru::file_request(core.http.client().get(url), url);
    let r = network.run(req.send()).await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    if !r.status().is_success() {
        log::debug!("thumbnail {url}: {}", r.status());
        return Err(StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY));
    }
    if r.content_length().is_some_and(|l| l as usize > MAX_BYTES) {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    use futures_util::StreamExt;
    let mut stream = r.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = network.run(stream.next()).await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)? {
        let chunk = chunk.map_err(|_| StatusCode::BAD_GATEWAY)?;
        crate::activity::received(chunk.len());
        if chunk.len() > MAX_BYTES.saturating_sub(bytes.len()) {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Trim the cache to 80% of the cap, oldest files first.
pub fn prune(dir: &Path, cap_mb: u64) -> std::io::Result<(u64, usize)> {
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total = 0u64;
    if !dir.exists() {
        return Ok((0, 0));
    }
    for sub in std::fs::read_dir(dir)?.flatten() {
        if !sub.path().is_dir() {
            continue;
        }
        for f in std::fs::read_dir(sub.path())?.flatten() {
            if let Ok(m) = f.metadata() {
                total += m.len();
                files.push((
                    m.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    m.len(),
                    f.path(),
                ));
            }
        }
    }
    let cap = cap_mb * 1024 * 1024;
    if total <= cap {
        return Ok((total, 0));
    }
    files.sort_by_key(|f| f.0);
    let target = cap / 10 * 8;
    let mut removed = 0;
    for (_, len, p) in files {
        if total <= target {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= len;
            removed += 1;
        }
    }
    Ok((total, removed))
}

pub fn size_bytes(dir: &Path) -> u64 {
    walk_size(dir)
}

fn walk_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| match e.metadata() {
                    Ok(m) if m.is_dir() => walk_size(&e.path()),
                    Ok(m) => m.len(),
                    Err(_) => 0,
                })
                .sum()
        })
        .unwrap_or(0)
}
