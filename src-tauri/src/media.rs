//! Local playback of downloaded files.
//!
//! A tiny HTTP server on 127.0.0.1 (random port) streams finished downloads to
//! the webview's `<video>`, `<audio>` and `<img>` elements. Media players load
//! through their own stacks (GStreamer, AVFoundation, Media Foundation), and
//! custom URL schemes don't reach them reliably on every platform, so plain
//! HTTP is used instead.
//!
//! URLs look like `http://127.0.0.1:<port>/<token>/<library id>`. The random
//! token keeps other local programs and web pages out, and only files in the
//! library (finished downloads) can be served, so no arbitrary paths are exposed.
//! HTTP Range is supported so playback can seek.
//!
//! `/<token>/r/<url>` streams a remote file through the app instead, for
//! when a proxy is set: the webview's own connections don't use it.

use base64::Engine as _;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use r2d2_sqlite::rusqlite::OptionalExtension;
use tauri::Emitter;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use crate::core::Core;

pub fn mime_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "aac" => "audio/aac",
        _ => "application/octet-stream",
    }
}

/// Parse a single `bytes=start-end` / `bytes=start-` / `bytes=-suffix` range.
pub fn parse_range(value: &str, len: u64) -> Option<(u64, u64)> {
    let spec = value
        .trim()
        .strip_prefix("bytes=")?
        .split(',')
        .next()?
        .trim();
    let (a, b) = spec.split_once('-')?;
    if len == 0 {
        return None;
    }
    let (start, end) = if a.is_empty() {
        let suffix: u64 = b.parse().ok()?;
        (len.saturating_sub(suffix), len - 1)
    } else {
        let start: u64 = a.parse().ok()?;
        let end = if b.is_empty() {
            len - 1
        } else {
            b.parse::<u64>().ok()?.min(len - 1)
        };
        (start, end)
    };
    (start <= end && start < len).then_some((start, end))
}

/// The folder an archive (library id) was extracted into, if it is there.
pub fn extracted_folder_of(core: &Core, id: i64) -> Option<std::path::PathBuf> {
    let conn = core.db.conn().ok()?;
    let (dir, was_missing): (Option<String>, bool) = conn
        .query_row(
            "SELECT extracted_to, extracted_missing_at IS NOT NULL FROM library_files WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    let dir = std::path::PathBuf::from(dir?);
    drop(conn);
    let exists = match std::fs::metadata(&dir) {
        Ok(meta) => meta.is_dir(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => return None,
    };
    // Learn from an existing gallery lookup, not from applying a filter.
    // A disconnected drive or an unreadable parent does not prove loss.
    if exists == was_missing && (exists || dir.parent().is_some_and(|p| p.is_dir())) {
        if let Ok(conn) = core.db.conn() {
            let changed = conn.execute(
                "UPDATE library_files SET extracted_missing_at = ?3,
                   missing_at = CASE WHEN dest = extracted_to THEN ?3 ELSE missing_at END
                 WHERE id = ?1 AND extracted_to = ?2",
                r2d2_sqlite::rusqlite::params![id, dir.to_string_lossy(), (!exists).then(crate::db::now)],
            );
            if changed.is_ok_and(|n| n > 0) {
                let _ = core.app.emit("downloads-changed", ());
            }
        }
    }
    exists.then_some(dir)
}

/// A file inside an archive's extracted folder (`rel` is relative to it),
/// only if it really is inside that folder.
pub fn extracted_file(core: &Core, id: i64, rel: &str) -> Option<String> {
    let (_, resolved) = extracted_file_paths(core, id, rel)?;
    Some(resolved.to_string_lossy().into_owned())
}

/// Keep the stored path for Explorer, but validate against the resolved path
/// and use that resolved path for I/O (including Windows long paths).
pub(crate) fn extracted_file_paths(core: &Core, id: i64, rel: &str) -> Option<(PathBuf, PathBuf)> {
    checked_member_paths(&extracted_folder_of(core, id)?, rel)
}

pub(crate) fn checked_member_paths(folder: &Path, rel: &str) -> Option<(PathBuf, PathBuf)> {
    let path = folder.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    let root = folder.canonicalize().ok()?;
    let resolved = path.canonicalize().ok()?;
    (resolved.starts_with(root) && resolved.is_file()).then_some((path, resolved))
}

/// Path of a library file (by library id), if it is still on disk as a file.
pub fn dest_for_id(core: &Core, id: i64) -> Option<String> {
    library_path(core, id).filter(|d| Path::new(d).is_file())
}

/// Path of a library entry that is still on disk: a file, or the folder of
/// an archive deleted after extracting.
pub fn library_path(core: &Core, id: i64) -> Option<String> {
    let conn = core.db.conn().ok()?;
    let (dest, size): (String, Option<i64>) = conn
        .query_row(
            "SELECT dest, size FROM library_files WHERE id = ?1 AND missing_at IS NULL",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten()?;
    drop(conn);
    // Opening it looks anyway: a file found gone is noted in the library.
    match crate::core::probe_library_file(&dest, size) {
        Some(false) => {
            let _ = core.mark_missing(&dest);
            None
        }
        _ => Some(dest),
    }
}

fn random_token() -> String {
    // RandomState is seeded from OS randomness; two of them give 128 bits.
    let a = RandomState::new().build_hasher().finish();
    let mut h = RandomState::new().build_hasher();
    h.write_u64(a);
    format!("{:016x}{:016x}", a, h.finish())
}

/// How many loopback ports the server listens on. The webview opens at most
/// about six connections to one host:port, and every playing video keeps one
/// busy, so a single port caps how many videos can stream at once.
const PORTS: usize = 16;

/// Start the server and return its base URLs (`http://127.0.0.1:<port>/<token>`),
/// one per port. They all serve the same files.
pub async fn start(core: Arc<Core>) -> std::io::Result<Vec<String>> {
    let token = random_token();
    let mut bases = Vec::with_capacity(PORTS);
    for _ in 0..PORTS {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        bases.push(format!("http://127.0.0.1:{port}/{token}"));
        let (core, token) = (core.clone(), token.clone());
        tauri::async_runtime::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((sock, _)) => {
                        let (core, token) = (core.clone(), token.clone());
                        tauri::async_runtime::spawn(async move {
                            let _ = serve_conn(core, sock, &token).await;
                        });
                    }
                    Err(e) => {
                        log::warn!("media server accept: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                }
            }
        });
    }
    log::info!("local media server on {} loopback ports", bases.len());
    Ok(bases)
}

struct Req {
    method: String,
    path: String,
    range: Option<String>,
    close: bool,
}

async fn read_request(
    r: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
) -> std::io::Result<Option<Req>> {
    let mut line = String::new();
    if r.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut range = None;
    let mut close = false;
    let mut total = line.len();
    loop {
        let mut h = String::new();
        let n = r.read_line(&mut h).await?;
        total += n;
        if n == 0 || total > 32 * 1024 {
            return Ok(None);
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            match k.trim().to_ascii_lowercase().as_str() {
                "range" => range = Some(v.trim().to_string()),
                "connection" => close = v.trim().eq_ignore_ascii_case("close"),
                _ => {}
            }
        }
    }
    Ok(Some(Req {
        method,
        path,
        range,
        close,
    }))
}

async fn simple(
    w: &mut tokio::net::tcp::OwnedWriteHalf,
    status: &str,
    extra: &str,
) -> std::io::Result<()> {
    w.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n{extra}\r\n").as_bytes())
        .await
}

async fn serve_conn(core: Arc<Core>, sock: TcpStream, token: &str) -> std::io::Result<()> {
    let (rd, mut w) = sock.into_split();
    let mut rd = BufReader::new(rd);
    while let Some(req) = read_request(&mut rd).await? {
        let head = req.method == "HEAD";
        if req.method != "GET" && !head {
            simple(&mut w, "405 Method Not Allowed", "Allow: GET, HEAD\r\n").await?;
            continue;
        }
        let path_only = req.path.split('?').next().unwrap_or("");
        let mut segs = path_only.trim_start_matches('/').splitn(4, '/');
        let ok_token = segs.next() == Some(token);
        let first = segs.next();
        // /<token>/r/<url>: a remote file streamed through the app, so it
        // goes out through the proxy setting like everything else.
        if ok_token && first == Some("r") {
            let rest = req.path.split_once("/r/").map(|(_, r)| r).unwrap_or("");
            let url = urlencoding::decode(rest)
                .map(|u| u.into_owned())
                .unwrap_or_default();
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                simple(&mut w, "404 Not Found", "").await?;
                continue;
            }
            relay(&core, &url, &req, head, &mut w).await?;
            if req.close {
                break;
            }
            continue;
        }
        // /<token>/f/<booru>/<post id>: a booru file its list left out
        // (Idol Complex), asked for when played.
        if ok_token && first == Some("f") {
            let key = segs.next().unwrap_or("").to_string();
            let id = segs.next().unwrap_or("").split('?').next().unwrap_or("").to_string();
            match booru_file_url(&core, &key, &id).await {
                Some(url) => relay(&core, &url, &req, head, &mut w).await?,
                None => simple(&mut w, "404 Not Found", "").await?,
            }
            if req.close {
                break;
            }
            continue;
        }
        let dest = match (ok_token, first) {
            // A cache-only thumbnail deliberately avoids fetching or making
            // anything for the Home gallery.
            (true, Some("tc")) => segs.next()
                .and_then(|sha| sharded_thumbnail(&library_thumbs_dir(&core), sha))
                .filter(|p| p.is_file())
                .map(|p| p.to_string_lossy().into_owned()),
            // /x is the original; /xt is its gallery thumbnail.
            (true, Some(route @ ("x" | "xt"))) => {
                let id = segs.next().and_then(|s| s.parse::<i64>().ok());
                let rel = segs.next().map(|r| {
                    urlencoding::decode(r)
                        .map(|c| c.into_owned())
                        .unwrap_or_default()
                });
                match (id, rel) {
                    (Some(id), Some(rel)) => match extracted_file(&core, id, &rel) {
                        Some(path) if route == "xt" => extracted_thumb(&core, id, rel, path).await,
                        path => path,
                    },
                    _ => None,
                }
            }
            // A library file's thumbnail: the file itself on disk (the
            // webview scales it), else Hydrus's thumbnail from its storage
            // or its API.
            (true, Some(route @ ("t" | "tl"))) => {
                let id = segs.next().and_then(|s| s.parse::<i64>().ok());
                let found = id.and_then(|id| {
                    dest_for_id(&core, id).or_else(|| match route {
                        "t" => crate::hydrus_store::library_thumb_in_hydrus(&core, id),
                        _ => None,
                    })
                });
                if found.is_none() && route == "t" {
                    if let Some((api, sha)) =
                        id.and_then(|id| crate::hydrus_store::api_source_for_library(&core, id))
                    {
                        relay_guarded(&api.network, api.thumbnail_request(&sha), &sha, &req, head, &mut w)
                            .await?;
                        if req.close {
                            break;
                        }
                        continue;
                    }
                }
                // A large picture: a small copy of it (made once, kept
                // with the thumbnails).
                match (id, found) {
                    (Some(id), Some(path)) => {
                        let saved = video_still_paths(&core, id, Path::new(&path))
                            .and_then(|(webp, flat, jpeg)| [webp, flat, jpeg].into_iter().find(|p| p.is_file()));
                        match saved {
                            Some(p) => Some(p.to_string_lossy().into_owned()),
                            None => small_thumb(&core, id, path).await,
                        }
                    }
                    (_, found) => found,
                }
            }
            // A library file: StashDDL's copy, else the one in Hydrus's
            // storage, else streamed from Hydrus through its API.
            (true, Some(id)) => {
                let id = id.parse::<i64>().ok();
                let found = id.and_then(|id| {
                    dest_for_id(&core, id)
                        .or_else(|| crate::hydrus_store::library_file_in_hydrus(&core, id))
                });
                if found.is_none() {
                    if let Some((api, sha)) =
                        id.and_then(|id| crate::hydrus_store::api_source_for_library(&core, id))
                    {
                        relay_guarded(&api.network, api.file_request(&sha), &sha, &req, head, &mut w).await?;
                        if req.close {
                            break;
                        }
                        continue;
                    }
                }
                found
            }
            _ => None,
        };
        let Some(dest) = dest else {
            simple(&mut w, "404 Not Found", "").await?;
            continue;
        };
        let path = Path::new(&dest);
        let Ok(mut file) = tokio::fs::File::open(path).await else {
            simple(&mut w, "404 Not Found", "").await?;
            continue;
        };
        let len = file.metadata().await?.len();
        let (status, start, end) = match &req.range {
            Some(r) => match parse_range(r, len) {
                Some((s, e)) => ("206 Partial Content", s, e),
                None => {
                    simple(
                        &mut w,
                        "416 Range Not Satisfiable",
                        &format!("Content-Range: bytes */{len}\r\n"),
                    )
                    .await?;
                    continue;
                }
            },
            None => ("200 OK", 0, len.saturating_sub(1)),
        };
        let size = if len == 0 { 0 } else { end - start + 1 };
        let mut headers = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {}\r\nContent-Length: {size}\r\nAccept-Ranges: bytes\r\n\
             Cache-Control: no-cache\r\nAccess-Control-Allow-Origin: *\r\n",
            if path.extension().is_some_and(|e| e == "thumbnail") {
                sniff_image(&mut file).await
            } else {
                mime_for(path)
            }
        );
        if status.starts_with("206") {
            headers.push_str(&format!("Content-Range: bytes {start}-{end}/{len}\r\n"));
        }
        if req.close {
            headers.push_str("Connection: close\r\n");
        }
        headers.push_str("\r\n");
        w.write_all(headers.as_bytes()).await?;
        if !head && size > 0 {
            file.seek(SeekFrom::Start(start)).await?;
            // Streams straight from disk; a seek in the player simply drops
            // this connection and opens a new range request.
            tokio::io::copy(&mut (&mut file).take(size), &mut w).await?;
        }
        w.flush().await?;
        if req.close {
            break;
        }
    }
    Ok(())
}

pub(crate) fn sniff_common_image(header: &[u8]) -> Option<&'static str> {
    match header {
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [b'G', b'I', b'F', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// The image type of a Hydrus thumbnail (stored without an extension).
async fn sniff_image(file: &mut tokio::fs::File) -> &'static str {
    let mut head = [0u8; 12];
    let n = file.read(&mut head).await.unwrap_or(0);
    let _ = file.seek(SeekFrom::Start(0)).await;
    sniff_common_image(&head[..n]).unwrap_or("image/jpeg")
}

/// Resolve the filename for a post without a file URL so the viewer can
/// pick the correct player. Playback reuses the same relay cache.
pub async fn booru_file_name(core: &Core, key: &str, id: &str, library_id: Option<i64>) -> Option<String> {
    let board = crate::boorus::Booru::parse(key)?;
    if !board.valid_post_id(id) {
        return None;
    }
    if let Some(path) = library_id.and_then(|id| dest_for_id(core, id)) {
        return Path::new(&path).file_name().map(|name| name.to_string_lossy().into_owned());
    }
    let url = booru_file_url(core, key, id).await?;
    let url = url::Url::parse(&url).ok()?;
    let name = url.path_segments()?.next_back().filter(|name| !name.is_empty())?;
    Some(urlencoding::decode(name).ok()?.into_owned())
}

/// A booru post's file URL, read from the booru once and kept a while (a
/// video asks again for every seek; the booru's links expire).
async fn booru_file_url(core: &Core, key: &str, id: &str) -> Option<String> {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    static SEEN: std::sync::LazyLock<parking_lot::Mutex<HashMap<String, (Instant, String)>>> =
        std::sync::LazyLock::new(Default::default);
    let k = format!("{key}/{id}");
    if let Some((at, url)) = SEEN.lock().get(&k) {
        if at.elapsed() < Duration::from_secs(20 * 60) {
            return Some(url.clone());
        }
    }
    let b = crate::boorus::Booru::all().iter().copied().find(|b| b.key() == key)?;
    let acct = core.settings().boorus.account(b);
    let post = crate::boorus::post_by_id(&core.http, b, &acct, id).await.ok().flatten()?;
    let url = post.file_url.filter(|u| crate::boorus::Booru::valid_media_url(u))?;
    let mut seen = SEEN.lock();
    seen.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(20 * 60));
    seen.insert(k, (Instant::now(), url.clone()));
    Some(url)
}

/// Pass a remote file on to the webview, Range and all.
async fn relay(
    core: &Core,
    url: &str,
    req: &Req,
    head: bool,
    w: &mut tokio::net::tcp::OwnedWriteHalf,
) -> std::io::Result<()> {
    let r = crate::boorus::Booru::file_request(core.http.dl_client().get(url), url);
    relay_guarded(&core.http.network, r, url, req, head, w).await
}

async fn relay_guarded(
    gate: &crate::network_gate::NetworkGate,
    r: reqwest::RequestBuilder,
    url: &str,
    req: &Req,
    head: bool,
    w: &mut tokio::net::tcp::OwnedWriteHalf,
) -> std::io::Result<()> {
    let Ok(mut permit) = gate.enter() else {
        return simple(w, "503 Network is paused", "").await;
    };
    match permit.run(relay_request(r, url, req, head, w)).await {
        Ok(result) => result,
        // The header/body may already be partially written, so close the
        // local connection rather than writing a second HTTP response.
        Err(_) => Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "Network is paused")),
    }
}

/// Send a request (with the player's Range) and pass the answer on.
async fn relay_request(
    mut r: reqwest::RequestBuilder,
    url: &str,
    req: &Req,
    head: bool,
    w: &mut tokio::net::tcp::OwnedWriteHalf,
) -> std::io::Result<()> {
    use futures_util::StreamExt;
    if let Some(range) = &req.range {
        r = r.header(reqwest::header::RANGE, range);
    }
    let resp = match r.send().await {
        Ok(resp) => resp,
        Err(e) => {
            log::info!("relaying {url}: {e}");
            return simple(w, "502 Bad Gateway", "").await;
        }
    };
    let status = resp.status();
    let mut headers = format!(
        "HTTP/1.1 {} {}\r\nCache-Control: no-cache\r\nAccess-Control-Allow-Origin: *\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    );
    // A file named without an extension (paheal) may come as
    // application/octet-stream: the type from the extension in its fragment.
    let upstream_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
    if upstream_type.is_empty() || upstream_type.starts_with("application/octet-stream") || upstream_type.starts_with("binary/") {
        let guessed = match crate::boorus::url_ext(url).as_deref() {
            Some("mp4" | "m4v") => Some("video/mp4"),
            Some("webm") => Some("video/webm"),
            Some("mov") => Some("video/quicktime"),
            Some("jpg" | "jpeg") => Some("image/jpeg"),
            Some("png") => Some("image/png"),
            Some("gif") => Some("image/gif"),
            Some("webp") => Some("image/webp"),
            _ => None,
        };
        if let Some(t) = guessed.or((!upstream_type.is_empty()).then_some(upstream_type)) {
            headers.push_str(&format!("content-type: {t}\r\n"));
        }
    } else {
        headers.push_str(&format!("content-type: {upstream_type}\r\n"));
    }
    for name in [
        "content-length",
        "content-range",
        "accept-ranges",
    ] {
        if let Some(v) = resp.headers().get(name).and_then(|v| v.to_str().ok()) {
            headers.push_str(&format!("{name}: {v}\r\n"));
        }
    }
    let chunked = resp.headers().get("content-length").is_none() && !head;
    if chunked {
        headers.push_str("Transfer-Encoding: chunked\r\n");
    }
    if req.close {
        headers.push_str("Connection: close\r\n");
    }
    headers.push_str("\r\n");
    w.write_all(headers.as_bytes()).await?;
    if !head {
        let mut body = resp.bytes_stream();
        while let Some(chunk) = body.next().await {
            let Ok(chunk) = chunk else { break };
            crate::activity::received(chunk.len());
            if chunked {
                w.write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                    .await?;
                w.write_all(&chunk).await?;
                w.write_all(b"\r\n").await?;
            } else {
                w.write_all(&chunk).await?;
            }
        }
        if chunked {
            w.write_all(b"0\r\n\r\n").await?;
        }
    }
    w.flush().await
}

#[cfg(test)]
mod tests {
    use super::parse_range;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 100), Some((0, 99)));
        assert_eq!(parse_range("bytes=10-19", 100), Some((10, 19)));
        assert_eq!(parse_range("bytes=90-200", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=100-", 100), None);
        assert_eq!(parse_range("items=0-1", 100), None);
    }

    #[test]
    fn extracted_members_keep_the_folder_path_but_validate_the_target() {
        use super::checked_member_paths;
        use std::fs;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("archive");
        let member = root.join("sub folder").join("image.png");
        fs::create_dir_all(member.parent().unwrap()).unwrap();
        fs::write(&member, b"member").unwrap();
        fs::write(tmp.path().join("outside.png"), b"outside").unwrap();

        // Preserve the configured spelling rather than exposing the canonical path.
        let configured = root.join("sub folder").join("..");
        let (path, resolved) = checked_member_paths(&configured, "sub folder/image.png").unwrap();
        assert_eq!(path, configured.join("sub folder").join("image.png"));
        assert_eq!(resolved, member.canonicalize().unwrap());

        assert!(checked_member_paths(&root, "sub folder").is_none());
        assert!(checked_member_paths(&root, "missing.png").is_none());
        assert!(checked_member_paths(&root, "../outside.png").is_none());

        #[cfg(unix)]
        {
            let alias = tmp.path().join("mapped");
            std::os::unix::fs::symlink(&root, &alias).unwrap();
            let (path, _) = checked_member_paths(&alias, "sub folder/image.png").unwrap();
            assert_eq!(path, alias.join("sub folder").join("image.png"));

            std::os::unix::fs::symlink(tmp.path().join("outside.png"), root.join("link.png")).unwrap();
            assert!(checked_member_paths(&root, "link.png").is_none());
        }
    }

    /// A remote file streams through `/r/`, with its Range and headers.
    #[tokio::test(flavor = "multi_thread")]
    async fn relays_remote_files() {
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let origin = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let oport = origin.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut sock, _) = origin.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
            assert!(req.contains("range: bytes=2-4"), "{req}");
            sock.write_all(
                b"HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Length: 3\r\nContent-Range: bytes 2-4/10\r\n\r\ncde",
            )
            .await
            .unwrap();
        });
        let tmp = std::env::temp_dir().join(format!("stashddl-relay-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let core = Arc::new(crate::core::Core::new(
            app.handle().clone(),
            db,
            http,
            crate::settings::Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        let bases = super::start(core).await.unwrap();
        let url = format!(
            "{}/r/{}",
            bases[0],
            urlencoding::encode(&format!("http://127.0.0.1:{oport}/v.mp4"))
        );
        let r = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(&url)
            .header("Range", "bytes=2-4")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 206);
        assert_eq!(r.headers()["content-range"], "bytes 2-4/10");
        assert_eq!(r.headers()["content-type"], "video/mp4");
        assert_eq!(r.text().await.unwrap(), "cde");
        // Only with the token.
        let no_token = format!(
            "http://{}/nope/r/{}",
            bases[0].split('/').nth(2).unwrap(),
            urlencoding::encode("http://127.0.0.1:1/")
        );
        let r = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(&no_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 404);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

/// Longest side of the small copies made of large pictures.
const SMALL_THUMB_PX: u32 = 640;

/// Pictures being made small at once (decoding a large one takes a lot of
/// memory and CPU).
pub(crate) static SHRINKING: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(2));

/// Where the small copies are kept: with the app's data, not in the
/// thumbnail cache (its limit never removes them). Named
/// `{library id}-{size}-{modified}.webp`.
pub(crate) fn library_thumbs_dir(core: &Core) -> std::path::PathBuf {
    core.dirs.data.join("library-thumbs")
}

/// Hydrus-style sharding by the original media hash, not its library row.
fn sharded_thumbnail(dir: &Path, sha256: &str) -> Option<std::path::PathBuf> {
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let sha256 = sha256.to_ascii_lowercase();
    Some(dir.join(&sha256[..2]).join(format!("{sha256}.webp")))
}

fn hashed_thumbnail(core: &Core, id: i64, source: &Path) -> Option<std::path::PathBuf> {
    let conn = core.db.conn().ok()?;
    let sha256: String = conn.query_row(
        "SELECT sha256 FROM library_files WHERE id = ?1 AND dest = ?2 AND sha256 IS NOT NULL AND missing_at IS NULL",
        rusqlite::params![id, source.to_str()?],
        |row| row.get(0),
    ).ok()?;
    sharded_thumbnail(&library_thumbs_dir(core), &sha256)
}

fn legacy_video_jpeg(core: &Core, id: i64, source: &Path) -> Option<std::path::PathBuf> {
    if !mime_for(source).starts_with("video/") { return None; }
    let meta = std::fs::metadata(source).ok()?;
    if !meta.is_file() { return None; }
    let stamp = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some(library_thumbs_dir(core).join(format!("{id}-{}-{stamp}-v30.jpg", meta.len())))
}

fn video_still_paths(core: &Core, id: i64, source: &Path) -> Option<(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf)> {
    let jpeg = legacy_video_jpeg(core, id, source)?;
    let flat = jpeg.with_extension("webp");
    let webp = hashed_thumbnail(core, id, source).unwrap_or_else(|| flat.clone());
    Some((webp, flat, jpeg))
}

#[derive(serde::Serialize)]
pub struct VideoStillStatus {
    key: String,
    ready: bool,
}

pub fn library_video_still(core: &Core, id: i64, key: Option<&str>, frame: Option<&str>) -> crate::error::Result<Option<VideoStillStatus>> {
    let Some(source) = dest_for_id(core, id) else { return Ok(None) };
    let Some((out, flat, legacy)) = video_still_paths(core, id, Path::new(&source)) else { return Ok(None) };
    // Include the source stat so an in-flight frame cannot overwrite a changed source.
    let name = format!("{}:{}", out.file_name().and_then(|s| s.to_str()).unwrap_or_default(),
        legacy.file_name().and_then(|s| s.to_str()).unwrap_or_default());
    if !out.is_file() { reuse_flat_webp(&flat, &out); }
    let ready = save_video_frame(&out, &name, key, frame)?;
    // Keep the old JPEG as a fallback until a newly captured WebP exists.
    if ready { let _ = std::fs::remove_file(legacy); }
    Ok(Some(VideoStillStatus { key: name, ready }))
}

fn save_video_frame(out: &Path, name: &str, key: Option<&str>, frame: Option<&str>) -> crate::error::Result<bool> {
    if !out.is_file() {
        if let Some(encoded) = frame.filter(|_| key == Some(name)) {
            use crate::error::Error;
            if encoded.len() > 3 * 1024 * 1024 { return Err(Error::other("Video still is too large")); }
            let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).map_err(|e| Error::other(e.to_string()))?;
            let webp = frame_as_webp(&bytes).map_err(Error::other)?;
            write_small_thumbnail(out, &webp)?;
        }
    }
    Ok(out.is_file())
}

/// A cache key for this exact path and stat, not a hash of the file's contents.
fn extracted_thumb_path(core: &Core, id: i64, path: &str, meta: &std::fs::Metadata) -> Option<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    let key = hex::encode(Sha256::digest(format!("{id}:{modified}:{}:{path}", meta.len()).as_bytes()));
    Some(core.dirs.thumbs.join(format!("extracted-{key}.webp")))
}

// Archive members and loose library files share a preview only when the member
// still matches its indexed bytes. Old indexes did not record an mtime, so
// verify those once on demand before publishing to the shared cache.
fn extracted_index_hash(core: &Core, id: i64, rel: &str, path: &Path, meta: &std::fs::Metadata) -> Option<String> {
    let stamp = crate::archives::member_mtime(meta)?;
    let size = i64::try_from(meta.len()).ok()?;
    let conn = core.db.conn().ok()?;
    let (sha, indexed_stamp): (String, Option<i64>) = conn.query_row(
        "SELECT sha256, mtime_ns FROM archive_files WHERE archive_id = ?1 AND rel_path = ?2 AND size = ?3",
        rusqlite::params![id, rel, size],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).ok()?;
    drop(conn);
    if let Some(indexed_stamp) = indexed_stamp {
        return (indexed_stamp == stamp).then_some(sha);
    }
    if !crate::download::sha256_of(path).ok()?.eq_ignore_ascii_case(&sha) {
        return None;
    }
    let after = std::fs::metadata(path).ok()?;
    if after.len() != meta.len() || crate::archives::member_mtime(&after) != Some(stamp) {
        return None;
    }
    core.db.conn().ok()?.execute(
        "UPDATE archive_files SET mtime_ns = ?4
         WHERE archive_id = ?1 AND rel_path = ?2 AND size = ?3 AND sha256 = ?5 AND mtime_ns IS NULL",
        rusqlite::params![id, rel, size, stamp, sha],
    ).ok()?;
    Some(sha)
}

fn extracted_thumb_paths(core: &Core, id: i64, rel: &str, path: &str, meta: &std::fs::Metadata) -> Option<(PathBuf, PathBuf)> {
    let legacy = extracted_thumb_path(core, id, path, meta)?;
    let out = extracted_index_hash(core, id, rel, Path::new(path), meta)
        .and_then(|sha| sharded_thumbnail(&library_thumbs_dir(core), &sha))
        .unwrap_or_else(|| legacy.clone());
    Some((out, legacy))
}

pub fn extracted_video_still(core: &Core, id: i64, rel: &str, key: Option<&str>, frame: Option<&str>) -> crate::error::Result<Option<VideoStillStatus>> {
    let Some(path) = extracted_file(core, id, rel) else { return Ok(None) };
    if !mime_for(Path::new(&path)).starts_with("video/") { return Ok(None); }
    let meta = std::fs::metadata(&path)?;
    let Some((out, legacy)) = extracted_thumb_paths(core, id, rel, &path, &meta) else { return Ok(None) };
    let name = format!("{}:{}", out.file_name().and_then(|s| s.to_str()).unwrap_or_default(),
        legacy.file_name().and_then(|s| s.to_str()).unwrap_or_default());
    if !out.is_file() { reuse_flat_webp(&legacy, &out); }
    let ready = save_video_frame(&out, &name, key, frame)?;
    Ok(Some(VideoStillStatus { key: name, ready }))
}

async fn extracted_thumb(core: &Arc<Core>, id: i64, rel: String, path: String) -> Option<String> {
    let source = Path::new(&path);
    let mime = mime_for(source);
    let meta = std::fs::metadata(source).ok()?;
    let video = mime.starts_with("video/");
    if !video && !mime.starts_with("image/") { return None; }
    let gif = if video { false } else {
        let Some(gif) = small_picture_kind(source, meta.len(), core.settings().small_thumb_over_mb) else { return Some(path) };
        gif
    };
    let fallback = (!video && !gif).then(|| path.clone());
    let paths = {
        let Ok(_turn) = SHRINKING.acquire().await else { return fallback };
        let (core, path) = (core.clone(), path.clone());
        tokio::task::spawn_blocking(move || extracted_thumb_paths(&core, id, &rel, &path, &meta)).await.ok().flatten()
    };
    let Some((out, legacy)) = paths else { return fallback };
    if video { return out.is_file().then(|| out.to_string_lossy().into_owned()); }
    render_small_thumb(path, out, Some(legacy), gif, fallback).await
}

/// Warm only verified, freshly indexed images and GIFs. Video stills need
/// the gallery's WebView and stay on demand. A slow archive takes one turn
/// at a time in the same decoder pool as ordinary thumbnails.
pub(crate) async fn warm_extracted_thumbnails(core: &Arc<Core>, id: i64, folder: &Path, job: &crate::activity::Running) {
    let owner = core.clone();
    let cutoff = core.settings().small_thumb_over_mb;
    let rows = tokio::task::spawn_blocking(move || -> crate::error::Result<Vec<_>> {
        let conn = owner.db.conn()?;
        let mut st = conn.prepare(
            "SELECT rel_path, size, sha256, mtime_ns FROM archive_files
             WHERE archive_id = ?1 AND mtime_ns IS NOT NULL AND size > 0 ORDER BY rel_path",
        )?;
        let rows = st.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64,
            r.get::<_, String>(2)?, r.get::<_, i64>(3)?)))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }).await;
    let Ok(Ok(mut rows)) = rows else { return };
    rows.retain(|(rel, size, _, _)| small_picture_kind(Path::new(rel), *size, cutoff).is_some());
    let total = rows.len() as u64;
    job.progress(0, total);
    let cache = library_thumbs_dir(core);
    for (i, (rel, size, sha, stamp)) in rows.into_iter().enumerate() {
        let (folder, cache, owner) = (folder.to_path_buf(), cache.clone(), core.clone());
        let candidate = tokio::task::spawn_blocking(move || {
            let out = sharded_thumbnail(&cache, &sha)?;
            if out.is_file() { return None; }
            let (_, source) = checked_member_paths(&folder, &rel)?;
            let meta = std::fs::metadata(&source).ok()?;
            if meta.len() != size || crate::archives::member_mtime(&meta) != Some(stamp) {
                return None;
            }
            let gif = small_picture_kind(&source, size, cutoff)?;
            let path = source.to_string_lossy().into_owned();
            let legacy = extracted_thumb_path(&owner, id, &path, &meta);
            Some((path, out, legacy, gif))
        }).await;
        if let Ok(Some((path, out, legacy, gif))) = candidate {
            render_small_thumb(path, out, legacy, gif, None).await;
        }
        job.progress(i as u64 + 1, total);
    }
}

/// Validate capture dimensions even when the browser already encoded WebP.
fn frame_as_webp(bytes: &[u8]) -> std::result::Result<Vec<u8>, String> {
    if bytes.len() > 2 * 1024 * 1024 { return Err("Video still is too large".into()); }
    let format = image::guess_format(bytes).map_err(|e| e.to_string())?;
    if !matches!(format, image::ImageFormat::WebP | image::ImageFormat::Png) {
        return Err("Expected a WebP or PNG video still".into());
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(SMALL_THUMB_PX);
    limits.max_image_height = Some(SMALL_THUMB_PX);
    limits.max_alloc = Some(8 << 20);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| e.to_string())?;
    Ok(if format == image::ImageFormat::WebP { bytes.to_vec() } else { encode_small(img) })
}

/// Reuse an existing WebP without decoding it or making a second physical copy.
fn reuse_flat_webp(flat: &Path, out: &Path) -> bool {
    use std::io::Read as _;
    if flat == out || !flat.is_file() { return false; }
    let Some(parent) = out.parent() else { return false };
    if std::fs::create_dir_all(parent).is_err() { return false; }
    let linked = std::fs::hard_link(flat, out).is_ok() || out.is_file();
    if !linked {
        // Some portable filesystems do not support hard links.
        let Ok(file) = std::fs::File::open(flat) else { return false };
        let mut bytes = Vec::new();
        if file.take(2_097_153).read_to_end(&mut bytes).is_err() || bytes.len() > 2_097_152
            || image::guess_format(&bytes).ok() != Some(image::ImageFormat::WebP)
            || write_small_thumbnail(out, &bytes).is_err()
        {
            return false;
        }
    }
    let _ = std::fs::remove_file(flat);
    true
}

/// Stage a generated thumbnail in its final directory. Another request may
/// publish the same hash concurrently; keep its already complete file.
fn write_small_thumbnail(out: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let dir = out.parent().ok_or_else(|| std::io::Error::other("thumbnail has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    match tmp.persist_noclobber(out) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.error),
    }
}

/// Shared gate for normal and extracted thumbnails. GIFs always use a still.
fn small_picture_kind(path: &Path, bytes: u64, cutoff_mb: f64) -> Option<bool> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "gif" { return Some(true); }
    (cutoff_mb > 0.0 && (bytes as f64) >= cutoff_mb * 1_048_576.0
        && matches!(ext.as_str(), "jpg" | "jpeg" | "jfif" | "png" | "webp" | "bmp"))
        .then_some(false)
}

fn legacy_picture_thumb_name(id: i64, meta: &std::fs::Metadata) -> String {
    let stamp = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    format!("{id}-{}-{stamp}.webp", meta.len())
}

/// The thumbnail to serve for a library file on disk: the file itself, or
/// for a picture over the size setting a small copy of it (made once, kept
/// for good, made again when the file changes).
async fn small_thumb(core: &Core, id: i64, path: String) -> Option<String> {
    let source = Path::new(&path);
    let fallback = (!source.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif"))).then(|| path.clone());
    let Ok(meta) = std::fs::metadata(&path) else {
        return fallback;
    };
    let Some(gif) = small_picture_kind(source, meta.len(), core.settings().small_thumb_over_mb) else { return fallback };
    let legacy = library_thumbs_dir(core).join(legacy_picture_thumb_name(id, &meta));
    let out = hashed_thumbnail(core, id, source).unwrap_or_else(|| legacy.clone());
    render_small_thumb(path, out, Some(legacy), gif, fallback).await
}

async fn render_small_thumb(path: String, out: std::path::PathBuf, legacy: Option<std::path::PathBuf>, gif: bool, fallback: Option<String>) -> Option<String> {
    if out.is_file() {
        return Some(out.to_string_lossy().into_owned());
    }
    let Ok(_turn) = SHRINKING.acquire().await else {
        return fallback;
    };
    if out.is_file() {
        return Some(out.to_string_lossy().into_owned());
    }
    let (src, dst) = (path.clone(), out.clone());
    let made = tokio::task::spawn_blocking(move || {
        // Existing image thumbnails already are WebP; reuse without encoding.
        if let Some(legacy) = legacy.filter(|p| p != &dst && p.is_file()) {
            return Ok(if reuse_flat_webp(&legacy, &dst) { dst } else { legacy });
        }
        shrink(Path::new(&src), &dst, gif)?;
        Ok::<_, String>(dst)
    }).await;
    match made {
        Ok(Ok(out)) => Some(out.to_string_lossy().into_owned()),
        Ok(Err(e)) => {
            log::info!("thumbnail of {path}: {e}");
            fallback
        }
        Err(_) => fallback,
    }
}

/// A WebP copy of the picture at most `SMALL_THUMB_PX` on its longest side
/// (lossy, transparency kept).
fn shrink(src: &Path, out: &Path, gif: bool) -> std::result::Result<(), String> {
    let mut r = image::ImageReader::open(src)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let data = if gif {
        gif_still(r)?
    } else {
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(2 << 30);
        r.limits(limits);
        let img = r.decode().map_err(|e| e.to_string())?;
        encode_small(img)
    };
    write_small_thumbnail(out, &data).map_err(|e| e.to_string())
}

// Decode only the first GIF frame, with bounded working dimensions. The
// generated WebP is static; viewers still receive the original via /<id>.
fn gif_still<R: std::io::BufRead + std::io::Seek>(mut reader: image::ImageReader<R>) -> std::result::Result<Vec<u8>, String> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(32 << 20);
    reader.limits(limits);
    reader.decode().map(encode_small).map_err(|e| e.to_string())
}

pub(crate) fn gif_thumb_bytes(bytes: &[u8]) -> std::result::Result<Vec<u8>, String> {
    gif_still(image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Gif))
}

fn encode_small(img: image::DynamicImage) -> Vec<u8> {
    let small = if img.width().max(img.height()) > SMALL_THUMB_PX {
        img.thumbnail(SMALL_THUMB_PX, SMALL_THUMB_PX)
    } else {
        img
    };
    let (w, h) = (small.width(), small.height());
    if small.color().has_alpha() {
        let px = small.to_rgba8();
        webp::Encoder::from_rgba(px.as_raw(), w, h).encode(80.0).to_vec()
    } else {
        let px = small.to_rgb8();
        webp::Encoder::from_rgb(px.as_raw(), w, h).encode(80.0).to_vec()
    }
}

const THUMB_MIGRATION_PROMPT: &str = "library_thumbnail_webp_offer_v1";

#[derive(Default, serde::Serialize)]
pub struct ThumbnailMigration {
    offer: bool,
    converted: usize,
    kept: usize,
}

/// Only a legacy filename we would have written, not an arbitrary cache file.
fn legacy_thumb_id(entry: &std::fs::DirEntry) -> Option<i64> {
    if !entry.file_type().ok()?.is_file() { return None; }
    let name = entry.file_name();
    let name = name.to_str()?;
    let stem = name.strip_suffix("-v30.webp").or_else(|| name.strip_suffix(".webp"))?;
    let mut parts = stem.split('-');
    let id = parts.next()?.parse::<i64>().ok()?;
    parts.next()?.parse::<u64>().ok()?;
    parts.next()?.parse::<u128>().ok()?;
    (id > 0 && parts.next().is_none()).then_some(id)
}

fn migrate_flat_thumb(core: &Core, id: i64, path: &Path) -> bool {
    // Rebuild the exact legacy name from current metadata. An older file with
    // the same library id must not get filed under the current content hash.
    let Some(source) = dest_for_id(core, id) else { return false };
    let source = Path::new(&source);
    let Some(target) = hashed_thumbnail(core, id, source) else { return false };
    if let Some(jpeg) = legacy_video_jpeg(core, id, source) {
        return path == jpeg.with_extension("webp") && reuse_flat_webp(path, &target);
    }
    let Ok(meta) = std::fs::metadata(source) else { return false };
    let expected = legacy_picture_thumb_name(id, &meta);
    path.file_name().is_some_and(|n| n == expected.as_str()) && reuse_flat_webp(path, &target)
}

pub fn library_thumbnail_migration(core: &Core, choice: Option<bool>) -> crate::error::Result<ThumbnailMigration> {
    let root = library_thumbs_dir(core);
    let entries = || std::fs::read_dir(&root).into_iter().flatten().flatten();
    let mut result = ThumbnailMigration::default();
    let Some(convert) = choice else {
        result.offer = core.db.get_setting(THUMB_MIGRATION_PROMPT)?.is_none()
            && entries().any(|e| legacy_thumb_id(&e).is_some());
        return Ok(result);
    };
    static MIGRATION: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _guard = MIGRATION.try_lock().ok_or_else(|| crate::error::Error::other("Thumbnail conversion is already running"))?;
    if convert {
        let total = entries().filter(|e| legacy_thumb_id(e).is_some()).count() as u64;
        let job = crate::activity::start("thumb-migration", "Moving saved library thumbnails");
        job.progress(0, total);
        for entry in entries() {
            let Some(id) = legacy_thumb_id(&entry) else { continue };
            if migrate_flat_thumb(core, id, &entry.path()) { result.converted += 1; }
            else { result.kept += 1; }
            job.progress((result.converted + result.kept) as u64, total);
        }
    }
    core.db.set_setting(THUMB_MIGRATION_PROMPT, if convert { "converted" } else { "skipped" })?;
    Ok(result)
}

/// Drain a small batch of hashes queued by committed library changes.
pub(crate) fn prune_sharded_thumbs(core: &Core) -> crate::error::Result<usize> {
    use rusqlite::OptionalExtension as _;
    let mut conn = core.db.conn()?;
    let now = crate::db::now();
    let hashes: Vec<String> = conn.prepare(
        "SELECT sha256 FROM library_thumb_gc WHERE retry_at <= ?1 ORDER BY retry_at LIMIT 64",
    )?.query_map([now], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    if hashes.is_empty() { return Ok(0); }
    let configured: std::collections::HashSet<String> =
        core.settings().hydrus.clients.iter().map(|client| client.id.clone()).collect();
    let known: Vec<String> = conn.prepare("SELECT DISTINCT client_id FROM hydrus_files")?
        .query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let root = library_thumbs_dir(core);
    let mut removed = 0;
    for hash in hashes {
        let tx = conn.write_transaction()?;
        // A subsequent replacement can postpone a candidate after we read the batch.
        if !tx.prepare_cached("SELECT 1 FROM library_thumb_gc WHERE sha256 = ?1 AND retry_at <= ?2")?
            .exists(rusqlite::params![hash, now])? {
            continue;
        }
        let Some(path) = sharded_thumbnail(&root, &hash).filter(|p| p.is_file()) else {
            tx.execute("DELETE FROM library_thumb_gc WHERE sha256 = ?1", [&hash])?;
            tx.commit()?;
            continue;
        };
        let shared = tx.prepare_cached(
            "SELECT 1 FROM library_files WHERE sha256 IN (?1, upper(?1))
             UNION ALL
             SELECT 1 FROM archive_files af JOIN library_files a ON a.id = af.archive_id
             WHERE af.sha256 IN (?1, upper(?1)) AND a.extracted_to IS NOT NULL
             LIMIT 1",
        )?.exists([&hash])?;
        let mut retain = false;
        if !shared {
            let mut state = tx.prepare_cached(
                "SELECT state, checked_at FROM hydrus_files WHERE client_id = ?1 AND sha256 = ?2",
            )?;
            for client in &configured {
                // No remote lookup for housekeeping. An unknown or old result is not proof of absence.
                let cached: Option<(String, i64)> = state.query_row(rusqlite::params![client, hash],
                    |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                if !cached.is_some_and(|(state, at)| state == "absent" && at >= now - 86_400) {
                    retain = true;
                    break;
                }
            }
            for client in known.iter().filter(|id| !configured.contains(*id)) {
                let cached: Option<String> = state.query_row(rusqlite::params![client, hash], |r| r.get(0)).optional()?;
                retain |= cached.is_some_and(|state| state != "absent");
            }
        }
        let forget = if shared {
            // Deleting the remaining row later queues this hash again.
            true
        } else if retain || !path.parent().is_some_and(|parent| {
            root.canonicalize().ok().zip(parent.canonicalize().ok())
                .is_some_and(|(dir, shard)| parent.file_name().is_some_and(|prefix| shard == dir.join(prefix)))
        }) {
            false
        } else {
            match std::fs::remove_file(&path) {
                Ok(()) => { removed += 1; true }
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            }
        };
        if forget {
            tx.execute("DELETE FROM library_thumb_gc WHERE sha256 = ?1", [&hash])?;
        } else {
            tx.execute("UPDATE library_thumb_gc SET retry_at = ?2 WHERE sha256 = ?1",
                rusqlite::params![hash, now + 900])?;
        }
        tx.commit()?;
    }
    Ok(removed)
}

/// Small copies of files no longer in the library (deleted or moved out):
/// removed. Returns how many.
pub(crate) fn prune_library_thumbs(core: &Core) -> usize {
    if !core.settings().hydrus.clients.is_empty() { return 0; }
    let Ok(list) = std::fs::read_dir(library_thumbs_dir(core)) else {
        return 0;
    };
    let Ok(conn) = core.db.conn() else { return 0 };
    if conn.query_row("SELECT EXISTS(SELECT 1 FROM hydrus_files WHERE state != 'absent')", [],
        |r| r.get::<_, bool>(0)).unwrap_or(true) { return 0; }
    let Ok(mut st) = conn.prepare("SELECT 1 FROM library_files WHERE id = ?1") else {
        return 0;
    };
    let mut n = 0;
    for e in list.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let id = name.split('-').next().and_then(|x| x.parse::<i64>().ok());
        let is_legacy_thumb = name.ends_with(".webp") || name.ends_with("-v30.jpg");
        if is_legacy_thumb && id.is_some_and(|id| !st.exists([id]).unwrap_or(true))
            && std::fs::remove_file(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod video_still_tests {
    #[test]
    fn generated_thumbnail_publish_keeps_existing_file_and_cleans_up_failure() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("example.webp");
        super::write_small_thumbnail(&out, b"first complete thumbnail").unwrap();
        super::write_small_thumbnail(&out, b"competing thumbnail").unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"first complete thumbnail");

        // Test a publish failure after staging by exceeding the destination's
        // filename component limit, without changing permissions.
        let impossible = dir.path().join("x".repeat(512));
        assert!(super::write_small_thumbnail(&impossible, b"never published").is_err());
        let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap()
            .map(|entry| entry.unwrap().path()).collect();
        assert_eq!(entries, [out]);
    }

    #[test]
    fn picture_cutoff_preserves_originals_and_gif_stills() {
        use std::path::Path;
        let kind = super::small_picture_kind;
        assert_eq!(kind(Path::new("small.PNG"), 1_048_575, 1.0), None);
        assert_eq!(kind(Path::new("large.PNG"), 1_048_576, 1.0), Some(false));
        assert_eq!(kind(Path::new("large.png"), 20_000_000, 0.0), None);
        assert_eq!(kind(Path::new("animated.GIF"), 100, 0.0), Some(true));
        assert_eq!(kind(Path::new("video.mp4"), 20_000_000, 1.0), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn warm_archive_images_uses_the_shared_cache_without_changing_inputs() {
        use std::path::Path;
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path();
        let folder = tmp.join("archive");
        std::fs::create_dir(&folder).unwrap();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let default = crate::settings::Settings::default();
        assert!(!default.warm_extracted_thumbnails);
        let core = Arc::new(crate::core::Core::new(app.handle().clone(), db, http,
            crate::settings::Settings { small_thumb_over_mb: 0.0, ..default },
            crate::storage::Dirs::for_test(tmp)));

        let png = folder.join("picture.png");
        let gif = folder.join("animation.gif");
        let bad = folder.join("bad.gif");
        let changed = folder.join("changed.gif");
        let pixel = image::RgbImage::from_pixel(8, 4, image::Rgb([200u8, 20, 30]));
        pixel.save(&png).unwrap();
        let gif_file = std::fs::File::create(&gif).unwrap();
        image::codecs::gif::GifEncoder::new(gif_file).encode(
            image::RgbaImage::from_pixel(8, 4, image::Rgba([200u8, 20, 30, 255])).as_raw(),
            8, 4, image::ExtendedColorType::Rgba8,
        ).unwrap();
        std::fs::write(&bad, b"broken GIF").unwrap();
        std::fs::write(&changed, b"changed").unwrap();
        let original = std::fs::read(&gif).unwrap();
        let gif_sha = crate::download::sha256_of(&gif).unwrap();
        let kind = super::sharded_thumbnail;
        let cache = super::library_thumbs_dir(&core);
        let output = kind(&cache, &gif_sha).unwrap();

        core.db.conn().unwrap().execute(
            "INSERT INTO library_files (id,site,service,creator_id,post_id,url,dest,name,completed_at,extracted_to)
             VALUES (1,'cumst','onlyfans','test','test','https://example.invalid/archive',?1,'archive.zip',1,?1)",
            [folder.to_str().unwrap()],
        ).unwrap();
        crate::archives::index(&core, 1, &folder).unwrap();
        std::fs::File::options().write(true).open(&changed).unwrap().set_times(
            std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000)),
        ).unwrap();
        let job = crate::activity::start("extract", "Synthetic archive");
        super::warm_extracted_thumbnails(&core, 1, &folder, &job).await;
        assert_eq!(std::fs::read(&gif).unwrap(), original);
        assert_eq!(std::fs::read(&bad).unwrap(), b"broken GIF");
        for p in [&png, &bad, &changed] {
            assert!(!kind(&cache, &crate::download::sha256_of(p).unwrap()).unwrap().exists());
        }
        let cached = std::fs::read(&output).unwrap();
        assert_eq!(image::guess_format(&cached).unwrap(), image::ImageFormat::WebP);

        // The extracted gallery and loose library twin point to the warmed file.
        let path = super::extracted_file(&core, 1, "animation.gif").unwrap();
        assert_eq!(super::extracted_thumb(&core, 1, "animation.gif".into(), path.clone()).await.as_deref().map(Path::new), Some(output.as_path()));
        core.db.conn().unwrap().execute(
            "INSERT INTO library_files (id,site,service,creator_id,post_id,url,dest,name,completed_at,sha256)
             VALUES (2,'cumst','onlyfans','test','loose','https://example.invalid/loose',?1,'animation.gif',1,?2)",
            rusqlite::params![path, gif_sha],
        ).unwrap();
        assert_eq!(super::small_thumb(&core, 2, path).await.as_deref().map(Path::new), Some(output.as_path()));
        super::warm_extracted_thumbnails(&core, 1, &folder, &job).await;
        assert_eq!(std::fs::read(&output).unwrap(), cached);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn library_video_still_survives_lookup_without_replacing_source() {
        use base64::Engine as _;
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path();
        let source = tmp.join("synthetic.mp4");
        std::fs::write(&source, b"original synthetic video bytes").unwrap();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&tmp.join("t.db")).unwrap();
        let http = std::sync::Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let core = std::sync::Arc::new(crate::core::Core::new(app.handle().clone(), db, http,
            crate::settings::Settings::default(), crate::storage::Dirs::for_test(tmp)));
        let hash = crate::download::sha256_of(&source).unwrap();
        core.db.conn().unwrap().execute(
            "INSERT INTO library_files (id,site,service,creator_id,post_id,url,dest,name,completed_at,sha256)
             VALUES (7,'cumst','onlyfans','test','test','https://example.invalid',?1,'synthetic.mp4',1,?2)",
            rusqlite::params![source.to_str().unwrap(), hash],
        ).unwrap();
        assert_eq!(super::booru_file_name(&core, "rule34us", "123", Some(7)).await.as_deref(), Some("synthetic.mp4"));
        assert!(super::booru_file_name(&core, "rule34us", "123/extra", Some(7)).await.is_none());
        let before = super::library_video_still(&core, 7, None, None).unwrap().unwrap();
        assert!(!before.ready);
        let pixel = image::RgbImage::from_pixel(8, 4, image::Rgb([200u8, 20, 30]));
        let img = image::DynamicImage::ImageRgb8(pixel);
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
        let (webp, _, legacy) = super::video_still_paths(&core, 7, &source).unwrap();
        assert_eq!(webp, super::library_thumbs_dir(&core).join(&hash[..2]).join(format!("{hash}.webp")));
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        let mut jpeg = std::io::Cursor::new(Vec::new());
        img.write_to(&mut jpeg, image::ImageFormat::Jpeg).unwrap();
        std::fs::write(&legacy, jpeg.into_inner()).unwrap();
        // Looking up an old JPEG does not transcode it.
        assert!(!super::library_video_still(&core, 7, None, None).unwrap().unwrap().ready);
        assert!(legacy.is_file() && !webp.exists());
        assert!(super::library_video_still(&core, 7, Some(&before.key), Some("not an image")).is_err());
        assert!(super::library_video_still(&core, 7, Some(&before.key), Some(&encoded)).unwrap().unwrap().ready);
        assert!(webp.is_file() && !legacy.exists());
        let bases = super::start(core.clone()).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client.get(format!("{}/t/7", bases[0])).send().await.unwrap();
        assert_eq!(resp.headers()["content-type"], "image/webp");
        assert_eq!(resp.bytes().await.unwrap().as_ref(), std::fs::read(&webp).unwrap());
        assert_eq!(std::fs::read(&source).unwrap(), b"original synthetic video bytes");

        // An old archive index can reuse this exact preview without recapturing it.
        let folder = tmp.join("extracted");
        std::fs::create_dir(&folder).unwrap();
        let member = folder.join("copy.mp4");
        std::fs::copy(&source, &member).unwrap();
        let conn = core.db.conn().unwrap();
        conn.execute(
            "INSERT INTO library_files (id,site,service,creator_id,post_id,url,dest,name,completed_at,extracted_to)
             VALUES (8,'cumst','onlyfans','test','test','https://example.invalid/archive',?1,'archive.zip',1,?1)",
            [folder.to_str().unwrap()],
        ).unwrap();
        conn.execute(
            "INSERT INTO archive_files(archive_id, rel_path, size, sha256) VALUES(8,'copy.mp4',?1,?2)",
            rusqlite::params![std::fs::metadata(&member).unwrap().len() as i64, hash],
        ).unwrap();
        drop(conn);
        let extracted = super::extracted_video_still(&core, 8, "copy.mp4", None, None).unwrap().unwrap();
        assert!(extracted.ready);
        let r = client.get(format!("{}/xt/8/copy.mp4", bases[0])).send().await.unwrap();
        assert_eq!(r.bytes().await.unwrap().as_ref(), std::fs::read(&webp).unwrap());

        // A same-size replacement may not publish under the old archive hash.
        std::fs::write(&member, vec![b'x'; std::fs::metadata(&source).unwrap().len() as usize]).unwrap();
        std::fs::File::options().write(true).open(&member).unwrap().set_times(
            std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000)),
        ).unwrap();
        let changed = super::extracted_video_still(&core, 8, "copy.mp4", Some(&extracted.key), Some(&encoded)).unwrap().unwrap();
        assert_ne!(changed.key, extracted.key);
        assert!(!changed.ready);

        std::fs::write(&source, b"new version").unwrap();
        core.db.conn().unwrap().execute("UPDATE library_files SET sha256=?1 WHERE id=7", [crate::download::sha256_of(&source).unwrap()]).unwrap();
        let replaced = super::library_video_still(&core, 7, Some(&before.key), Some(&encoded)).unwrap().unwrap();
        assert_ne!(replaced.key, before.key);
        assert!(!replaced.ready);
    }
}

#[cfg(test)]
mod shrink_tests {
    #[test]
    fn gif_gallery_thumbnail_keeps_only_the_first_frame() {
        let frame = |rgb| image::Frame::new(image::RgbaImage::from_pixel(16, 8, image::Rgba(rgb)));
        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            encoder.encode_frames([frame([240, 10, 10, 255]), frame([10, 240, 10, 255])]).unwrap();
        }
        let thumbnail = super::gif_thumb_bytes(&gif).unwrap();
        let decoder = image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(&thumbnail)).unwrap();
        assert!(!decoder.has_animation());
        let img = image::load_from_memory_with_format(&thumbnail, image::ImageFormat::WebP).unwrap();
        assert_eq!((img.width(), img.height()), (16, 8));
        let pixel = img.to_rgba8().get_pixel(0, 0).0;
        assert!(pixel[0] > pixel[1]); // red first frame, not the green second frame
        assert!(super::gif_thumb_bytes(b"not a GIF").is_err());
    }

    #[test]
    fn large_pictures_get_a_small_copy() {
        let dir = std::env::temp_dir().join(format!("stashddl-shrink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("big.png");
        image::RgbImage::from_pixel(3000, 1500, image::Rgb([200, 30, 30])).save(&src).unwrap();
        let out = dir.join("t").join("1-2-3.webp");
        super::shrink(&src, &out, false).unwrap();
        let small = image::open(&out).unwrap();
        assert_eq!((small.width(), small.height()), (640, 320));
        let src = dir.join("alpha.png");
        image::RgbaImage::from_pixel(1000, 2000, image::Rgba([0, 0, 0, 0])).save(&src).unwrap();
        let out = dir.join("t").join("4-5-6.webp");
        super::shrink(&src, &out, false).unwrap();
        assert!(image::open(&out).unwrap().color().has_alpha());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
