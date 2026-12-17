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
use std::path::Path;
use std::sync::Arc;

use r2d2_sqlite::rusqlite::OptionalExtension;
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
    let dir: Option<String> = core
        .db
        .conn()
        .ok()?
        .query_row(
            "SELECT extracted_to FROM library_files WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    dir.map(std::path::PathBuf::from).filter(|d| d.is_dir())
}

/// A file inside an archive's extracted folder (`rel` is relative to it),
/// only if it really is inside that folder.
pub fn extracted_file(core: &Core, id: i64, rel: &str) -> Option<String> {
    let root = extracted_folder_of(core, id)?.canonicalize().ok()?;
    let p = root.join(rel).canonicalize().ok()?;
    (p.starts_with(&root) && p.is_file()).then(|| p.to_string_lossy().into_owned())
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
            // /<token>/x/<archive id>/<path>: a file extracted from an archive.
            (true, Some("x")) => {
                let id = segs.next().and_then(|s| s.parse::<i64>().ok());
                let rel = segs.next().map(|r| {
                    urlencoding::decode(r)
                        .map(|c| c.into_owned())
                        .unwrap_or_default()
                });
                match (id, rel) {
                    (Some(id), Some(rel)) => extracted_file(&core, id, &rel),
                    _ => None,
                }
            }
            // A library file's thumbnail: the file itself on disk (the
            // webview scales it), else Hydrus's thumbnail from its storage
            // or its API.
            (true, Some("t")) => {
                let id = segs.next().and_then(|s| s.parse::<i64>().ok());
                let found = id.and_then(|id| {
                    dest_for_id(&core, id)
                        .or_else(|| crate::hydrus_store::library_thumb_in_hydrus(&core, id))
                });
                if found.is_none() {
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
                        let saved = video_still_path(&core, id, Path::new(&path)).filter(|p| p.is_file());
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

/// Generated video stills live with the other persistent library thumbnails.
fn video_still_path(core: &Core, id: i64, source: &Path) -> Option<std::path::PathBuf> {
    if !mime_for(source).starts_with("video/") { return None; }
    let meta = std::fs::metadata(source).ok()?;
    if !meta.is_file() { return None; }
    let stamp = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some(library_thumbs_dir(core).join(format!("{id}-{}-{stamp}-v30.jpg", meta.len())))
}

#[derive(serde::Serialize)]
pub struct VideoStillStatus {
    key: String,
    ready: bool,
}

pub fn library_video_still(core: &Core, id: i64, key: Option<&str>, jpeg: Option<&str>) -> crate::error::Result<Option<VideoStillStatus>> {
    let Some(source) = dest_for_id(core, id) else { return Ok(None) };
    let Some(out) = video_still_path(core, id, Path::new(&source)) else { return Ok(None) };
    let name = out.file_name().and_then(|s| s.to_str()).unwrap_or_default().to_owned();
    if let Some(encoded) = jpeg.filter(|_| key == Some(name.as_str())) {
        static WRITE_STILL: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        let _lock = WRITE_STILL.lock();
        if !out.is_file() {
            let bytes = decode_video_still_jpeg(encoded)?;
            let dir = library_thumbs_dir(core);
            std::fs::create_dir_all(&dir)?;
            let tmp = out.with_extension(format!("{}.part", std::process::id()));
            {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
                let result = f.write_all(&bytes);
                drop(f);
                if let Err(e) = result.and_then(|()| std::fs::rename(&tmp, &out)) {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e.into());
                }
            }
            // Drop only old generated video stills, not other cached thumbs.
            if let Ok(entries) = std::fs::read_dir(&dir) {
                let prefix = format!("{id}-");
                for entry in entries.flatten() {
                    let n = entry.file_name();
                    let n = n.to_string_lossy();
                    if n != name && n.starts_with(&prefix) && n.ends_with("-v30.jpg") {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
            }
        }
    }
    Ok(Some(VideoStillStatus { key: name, ready: out.is_file() }))
}

fn decode_video_still_jpeg(encoded: &str) -> crate::error::Result<Vec<u8>> {
    use crate::error::Error;
    if encoded.len() > 1024 * 1024 { return Err(Error::other("Video still is too large")); }
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).map_err(|e| Error::other(e.to_string()))?;
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(&bytes), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(SMALL_THUMB_PX);
    limits.max_image_height = Some(SMALL_THUMB_PX);
    limits.max_alloc = Some(8 << 20);
    reader.limits(limits);
    reader.decode().map_err(|e| Error::other(e.to_string()))?;
    Ok(bytes)
}

/// The thumbnail to serve for a library file on disk: the file itself, or
/// for a picture over the size setting a small copy of it (made once, kept
/// for good, made again when the file changes).
async fn small_thumb(core: &Core, id: i64, path: String) -> Option<String> {
    let ext = Path::new(&path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let gif = ext == "gif";
    let fallback = (!gif).then(|| path.clone());
    let Ok(meta) = std::fs::metadata(&path) else {
        return fallback;
    };
    if !gif {
        let over = core.settings().small_thumb_over_mb;
        if over <= 0.0 || (meta.len() as f64) < over * 1_048_576.0
            || !matches!(ext.as_str(), "jpg" | "jpeg" | "jfif" | "png" | "webp" | "bmp")
        {
            return fallback;
        }
    }
    let stamp = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let dir = library_thumbs_dir(core);
    let out = dir.join(format!("{id}-{}-{stamp}.webp", meta.len()));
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
        let r = shrink(Path::new(&src), &dst, gif);
        if r.is_ok() {
            // An earlier copy, of the file before it changed.
            let prefix = format!("{id}-");
            if let Ok(list) = std::fs::read_dir(dst.parent().unwrap_or(Path::new("."))) {
                for e in list.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with(&prefix) && e.path() != dst {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
        }
        r
    })
    .await;
    match made {
        Ok(Ok(())) => Some(out.to_string_lossy().into_owned()),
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
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = out.with_extension("part");
    std::fs::write(&tmp, &data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, out).map_err(|e| e.to_string())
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

/// Small copies of files no longer in the library (deleted or moved out):
/// removed. Returns how many.
pub(crate) fn prune_library_thumbs(core: &Core) -> usize {
    let Ok(list) = std::fs::read_dir(library_thumbs_dir(core)) else {
        return 0;
    };
    let Ok(conn) = core.db.conn() else { return 0 };
    let Ok(mut st) = conn.prepare("SELECT 1 FROM library_files WHERE id = ?1") else {
        return 0;
    };
    let mut n = 0;
    for e in list.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let id = name.split('-').next().and_then(|x| x.parse::<i64>().ok());
        let keep = id.is_some_and(|id| st.exists([id]).unwrap_or(true)) && !name.ends_with(".part");
        if !keep && std::fs::remove_file(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod video_still_tests {
    #[tokio::test(flavor = "multi_thread")]
    async fn library_video_still_survives_lookup_without_replacing_source() {
        use base64::Engine as _;
        let tmp = std::env::temp_dir().join(format!("stashddl-video-still-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let source = tmp.join("synthetic.mp4");
        std::fs::write(&source, b"original synthetic video bytes").unwrap();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&tmp.join("t.db")).unwrap();
        let http = std::sync::Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let core = std::sync::Arc::new(crate::core::Core::new(app.handle().clone(), db, http,
            crate::settings::Settings::default(), crate::storage::Dirs::for_test(&tmp)));
        core.db.conn().unwrap().execute(
            "INSERT INTO library_files (id,site,service,creator_id,post_id,url,dest,name,completed_at)
             VALUES (7,'cumst','onlyfans','test','test','https://example.invalid',?1,'synthetic.mp4',1)",
            [source.to_str().unwrap()],
        ).unwrap();
        assert_eq!(super::booru_file_name(&core, "rule34us", "123", Some(7)).await.as_deref(), Some("synthetic.mp4"));
        assert!(super::booru_file_name(&core, "rule34us", "123/extra", Some(7)).await.is_none());
        let before = super::library_video_still(&core, 7, None, None).unwrap().unwrap();
        assert!(!before.ready);
        let pixel = image::RgbImage::from_pixel(8, 4, image::Rgb([200u8, 20, 30]));
        let mut jpeg = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(pixel).write_to(&mut jpeg, image::ImageFormat::Jpeg).unwrap();
        let jpeg = jpeg.into_inner();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&jpeg);
        assert!(super::library_video_still(&core, 7, Some(&before.key), Some("not JPEG")).is_err());
        assert!(super::library_video_still(&core, 7, Some(&before.key), Some(&encoded)).unwrap().unwrap().ready);
        assert!(super::library_thumbs_dir(&core).join(&before.key).is_file());
        assert!(super::library_video_still(&core, 7, None, None).unwrap().unwrap().ready);
        let bases = super::start(core.clone()).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client.get(format!("{}/t/7", bases[0])).send().await.unwrap();
        assert_eq!(resp.headers()["content-type"], "image/jpeg");
        assert_eq!(&resp.bytes().await.unwrap()[..], &jpeg[..]);
        assert_eq!(std::fs::read(&source).unwrap(), b"original synthetic video bytes");
        std::fs::write(&source, b"new version").unwrap();
        let replaced = super::library_video_still(&core, 7, Some(&before.key), Some(&encoded)).unwrap().unwrap();
        assert_ne!(replaced.key, before.key);
        assert!(!replaced.ready);
        let _ = std::fs::remove_dir_all(&tmp);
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
