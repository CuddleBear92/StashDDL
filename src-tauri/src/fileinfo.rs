//! What the library knows about each downloaded file, kept in the database
//! so the download folder (often on a NAS) is read as little as possible:
//!
//! - width, height and duration, read from the file's own header (PNG,
//!   JPEG, GIF, WebP, MP4/MOV/M4V, WebM/MKV) when it's downloaded — a few
//!   small reads, no ffmpeg or MediaInfo needed;
//! - hashes, for files the download found already in the folder;
//! - each post's post.json, rewritten (once for a burst of files) with what
//!   was saved and those details;
//! - a check of the whole library against the folder, on request, which
//!   notes files that are gone (or back) and fills in what's missing.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;
use tauri::Emitter;

use crate::core::Core;
use crate::db::now;
use crate::error::Result;
use crate::sites::{MediaKind, SiteId};

/// Width, height and duration of an image or video.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MediaInfo {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<i64>,
}

impl MediaInfo {
    fn is_empty(&self) -> bool {
        self.width.is_none() && self.height.is_none() && self.duration_ms.is_none()
    }
}

/// Read a file's dimensions (and a video's duration) from its header.
pub fn media_info(path: &Path) -> Option<MediaInfo> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 32];
    let n = read_up_to(&mut f, &mut head).ok()?;
    let head = &head[..n];
    let info = if head.starts_with(b"\x89PNG\r\n\x1a\n") && n >= 24 {
        MediaInfo {
            width: Some(be32(&head[16..20])),
            height: Some(be32(&head[20..24])),
            duration_ms: None,
        }
    } else if (head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a")) && n >= 10 {
        MediaInfo {
            width: Some(u16::from_le_bytes([head[6], head[7]]) as u32),
            height: Some(u16::from_le_bytes([head[8], head[9]]) as u32),
            duration_ms: None,
        }
    } else if head.starts_with(&[0xFF, 0xD8]) {
        jpeg(&mut f)?
    } else if head.starts_with(b"RIFF") && n >= 30 && &head[8..12] == b"WEBP" {
        webp(head)?
    } else if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        matroska(&mut f)?
    } else if n >= 8 && matches!(&head[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide" | b"skip") {
        mp4(&mut f)?
    } else {
        return None;
    };
    (!info.is_empty()).then_some(info)
}

fn read_up_to(f: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

fn be16(b: &[u8]) -> u32 {
    u16::from_be_bytes([b[0], b[1]]) as u32
}
fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn jpeg(f: &mut (impl Read + Seek)) -> Option<MediaInfo> {
    f.seek(SeekFrom::Start(2)).ok()?;
    let mut r = std::io::BufReader::new(f);
    let mut b = [0u8; 1];
    for _ in 0..1000 {
        // Next marker (0xFF, then its type; 0xFF fill bytes are skipped).
        r.read_exact(&mut b).ok()?;
        if b[0] != 0xFF {
            continue;
        }
        let mut t = 0xFF;
        while t == 0xFF {
            r.read_exact(&mut b).ok()?;
            t = b[0];
        }
        if t == 0xD8 || t == 0x01 || (0xD0..=0xD7).contains(&t) {
            continue; // no length
        }
        let mut len = [0u8; 2];
        r.read_exact(&mut len).ok()?;
        let len = be16(&len) as usize;
        if len < 2 {
            return None;
        }
        let mut body = vec![0u8; len - 2];
        r.read_exact(&mut body).ok()?;
        // Start of frame (not DHT, JPG or DAC).
        if (0xC0..=0xCF).contains(&t) && !matches!(t, 0xC4 | 0xC8 | 0xCC) && body.len() >= 5 {
            return Some(MediaInfo {
                width: Some(be16(&body[3..5])),
                height: Some(be16(&body[1..3])),
                duration_ms: None,
            });
        }
        if t == 0xDA {
            return None; // image data started without a frame header
        }
    }
    None
}

fn webp(head: &[u8]) -> Option<MediaInfo> {
    let le24 = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], 0]);
    let (w, h) = match &head[12..16] {
        b"VP8X" => (le24(&head[24..27]) + 1, le24(&head[27..30]) + 1),
        b"VP8L" => {
            let b = &head[21..25];
            let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            ((v & 0x3FFF) + 1, ((v >> 14) & 0x3FFF) + 1)
        }
        b"VP8 " => (
            u16::from_le_bytes([head[26], head[27]]) as u32 & 0x3FFF,
            u16::from_le_bytes([head[28], head[29]]) as u32 & 0x3FFF,
        ),
        _ => return None,
    };
    Some(MediaInfo {
        width: Some(w),
        height: Some(h),
        duration_ms: None,
    })
}

/// MP4 / MOV: the movie header's duration and the first video track's size.
fn mp4(f: &mut (impl Read + Seek)) -> Option<MediaInfo> {
    let end = f.seek(SeekFrom::End(0)).ok()?;
    let mut pos = 0u64;
    while pos + 8 <= end {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let (kind, size, header) = box_header(f, end - pos)?;
        if &kind == b"moov" {
            // The movie box is small next to the media; read it whole.
            if size - header > 64 << 20 {
                return None;
            }
            let mut moov = vec![0u8; (size - header) as usize];
            f.read_exact(&mut moov).ok()?;
            return Some(parse_moov(&moov));
        }
        pos += size;
    }
    None
}

/// (type, size of the whole box, size of its header).
fn box_header(f: &mut impl Read, left: u64) -> Option<([u8; 4], u64, u64)> {
    let mut h = [0u8; 8];
    f.read_exact(&mut h).ok()?;
    let kind = [h[4], h[5], h[6], h[7]];
    let (size, header) = match be32(&h[0..4]) as u64 {
        1 => {
            let mut l = [0u8; 8];
            f.read_exact(&mut l).ok()?;
            (be64(&l), 16)
        }
        0 => (left, 8),
        n => (n, 8),
    };
    (size >= header && size <= left).then_some((kind, size, header))
}

/// The boxes directly inside `b`: (type, body).
fn boxes(b: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 8 <= b.len() {
        let mut size = be32(&b[i..i + 4]) as usize;
        let kind = [b[i + 4], b[i + 5], b[i + 6], b[i + 7]];
        let mut header = 8;
        if size == 1 && i + 16 <= b.len() {
            size = be64(&b[i + 8..i + 16]) as usize;
            header = 16;
        } else if size == 0 {
            size = b.len() - i;
        }
        if size < header || i + size > b.len() {
            break;
        }
        out.push((kind, &b[i + header..i + size]));
        i += size;
    }
    out
}

fn parse_moov(moov: &[u8]) -> MediaInfo {
    let mut info = MediaInfo::default();
    for (kind, body) in boxes(moov) {
        match &kind {
            b"mvhd" if !body.is_empty() => {
                let (scale, dur) = if body[0] == 1 && body.len() >= 32 {
                    (be32(&body[20..24]) as u64, be64(&body[24..32]))
                } else if body.len() >= 20 {
                    (be32(&body[12..16]) as u64, be32(&body[16..20]) as u64)
                } else {
                    (0, 0)
                };
                if scale > 0 && dur > 0 && dur != u32::MAX as u64 && dur != u64::MAX {
                    info.duration_ms = Some((dur as u128 * 1000 / scale as u128) as i64);
                }
            }
            b"trak" if info.width.is_none() => {
                for (k, tkhd) in boxes(body) {
                    // Width and height (16.16 fixed point) end the track header.
                    if &k == b"tkhd" && tkhd.len() >= 8 {
                        let n = tkhd.len();
                        let (w, h) = (be32(&tkhd[n - 8..n - 4]) >> 16, be32(&tkhd[n - 4..n]) >> 16);
                        if w > 0 && h > 0 {
                            info.width = Some(w);
                            info.height = Some(h);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    info
}

/// WebM / MKV: the segment info's duration and the first video track's size.
fn matroska(f: &mut (impl Read + Seek)) -> Option<MediaInfo> {
    const SEGMENT: u64 = 0x18538067;
    const INFO: u64 = 0x1549A966;
    const TRACKS: u64 = 0x1654AE6B;
    const CLUSTER: u64 = 0x1F43B675;
    let end = f.seek(SeekFrom::End(0)).ok()?;
    f.seek(SeekFrom::Start(0)).ok()?;
    // The EBML header, then the segment.
    let (_, size) = ebml_element(f)?;
    f.seek(SeekFrom::Current(size? as i64)).ok()?;
    let (id, _) = ebml_element(f)?;
    if id != SEGMENT {
        return None;
    }
    let mut info = MediaInfo::default();
    let (mut have_info, mut have_tracks) = (false, false);
    while !(have_info && have_tracks) {
        let pos = f.stream_position().ok()?;
        if pos >= end {
            break;
        }
        let Some((id, size)) = ebml_element(f) else {
            break;
        };
        let Some(size) = size else { break };
        match id {
            INFO | TRACKS if size <= 16 << 20 => {
                let mut b = vec![0u8; size as usize];
                f.read_exact(&mut b).ok()?;
                if id == INFO {
                    have_info = true;
                    let mut scale = 1_000_000f64;
                    let mut dur = None;
                    for (cid, body) in ebml_children(&b) {
                        match cid {
                            0x2AD7B1 => scale = uint(body) as f64,
                            0x4489 => {
                                dur = match body.len() {
                                    4 => Some(f32::from_be_bytes(body.try_into().ok()?) as f64),
                                    8 => Some(f64::from_be_bytes(body.try_into().ok()?)),
                                    _ => None,
                                }
                            }
                            _ => {}
                        }
                    }
                    info.duration_ms = dur
                        .map(|d| (d * scale / 1_000_000.0).round() as i64)
                        .filter(|d| *d > 0);
                } else {
                    have_tracks = true;
                    'tracks: for (cid, entry) in ebml_children(&b) {
                        if cid != 0xAE {
                            continue;
                        }
                        for (vid, video) in ebml_children(entry) {
                            if vid != 0xE0 {
                                continue;
                            }
                            for (pid, v) in ebml_children(video) {
                                match pid {
                                    0xB0 => info.width = Some(uint(v) as u32),
                                    0xBA => info.height = Some(uint(v) as u32),
                                    _ => {}
                                }
                            }
                            if info.width.is_some() {
                                break 'tracks;
                            }
                        }
                    }
                }
            }
            CLUSTER => break, // the media starts: the headers are before it
            _ => {
                f.seek(SeekFrom::Current(size as i64)).ok()?;
            }
        }
    }
    Some(info)
}

/// An element's ID and data size (`None`: unknown size).
fn ebml_element(f: &mut impl Read) -> Option<(u64, Option<u64>)> {
    let id = vint(f, true)?.0;
    let (size, all_ones) = vint(f, false)?;
    Some((id, (!all_ones).then_some(size)))
}

/// A variable-length integer: (value, whether its bits were all ones).
/// IDs keep their length marker.
fn vint(f: &mut impl Read, keep_marker: bool) -> Option<(u64, bool)> {
    let mut b = [0u8; 1];
    f.read_exact(&mut b).ok()?;
    let len = b[0].leading_zeros() as usize + 1;
    if len > 8 {
        return None;
    }
    let mut v = if keep_marker {
        b[0] as u64
    } else {
        (b[0] as u64) & ((1u64 << (8 - len)) - 1)
    };
    let mut ones = v == (1u64 << (8 - len)) - 1;
    for _ in 1..len {
        f.read_exact(&mut b).ok()?;
        v = (v << 8) | b[0] as u64;
        ones &= b[0] == 0xFF;
    }
    Some((v, ones && !keep_marker))
}

fn ebml_children(b: &[u8]) -> Vec<(u64, &[u8])> {
    let mut out = Vec::new();
    let mut r = std::io::Cursor::new(b);
    while (r.position() as usize) < b.len() {
        let Some((id, Some(size))) = ebml_element(&mut r) else {
            break;
        };
        let start = r.position() as usize;
        let Some(body) = b.get(start..start + size as usize) else {
            break;
        };
        out.push((id, body));
        r.set_position((start + size as usize) as u64);
    }
    out
}

fn uint(b: &[u8]) -> u64 {
    b.iter().fold(0, |v, x| (v << 8) | *x as u64)
}

// ---- keeping the library's file details ---------------------------------------------------

/// Posts whose post.json is due to be rewritten (and files' details filled
/// in), gathered so a burst of finished files writes it once.
type PostKey = (String, String, String, String);
static PENDING: OnceLock<Mutex<HashSet<PostKey>>> = OnceLock::new();
static FLUSHER: AtomicBool = AtomicBool::new(false);

/// A file of this post finished downloading (or was found in the folder):
/// soon, fill in the post's files' details and rewrite its post.json.
pub fn file_saved(core: &Arc<Core>, site: &str, service: &str, creator_id: &str, post_id: &str) {
    PENDING
        .get_or_init(Default::default)
        .lock()
        .insert((site.into(), service.into(), creator_id.into(), post_id.into()));
    if FLUSHER.swap(true, Ordering::SeqCst) {
        return;
    }
    let core = core.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let batch: Vec<PostKey> = PENDING.get_or_init(Default::default).lock().drain().collect();
            if batch.is_empty() {
                continue;
            }
            let core = core.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                for (site, service, creator_id, post_id) in batch {
                    if let Err(e) = fill_post(&core, &site, &service, &creator_id, &post_id, true) {
                        log::warn!("post {post_id}: could not note its files' details: {e}");
                    }
                    if let Err(e) = core.rewrite_post_json(&site, &service, &creator_id, &post_id) {
                        log::warn!("post {post_id}: could not update its post.json: {e}");
                    }
                }
            })
            .await;
        }
    });
}

/// Fill in what the library lacks about a post's files on disk: size,
/// dimensions and duration, and (with `hash`) SHA-256 and MD5.
fn fill_post(core: &Core, site: &str, service: &str, creator_id: &str, post_id: &str, hash: bool) -> Result<()> {
    type Row = (i64, String, String, Option<i64>, Option<String>, Option<String>, Option<i64>);
    let rows: Vec<Row> = {
        let conn = core.db.conn()?;
        let mut st = conn.prepare(
            "SELECT id, dest, name, size, sha256, md5, width FROM library_files
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4
               AND missing_at IS NULL AND extracted_to IS NULL",
        )?;
        let rows = st
            .query_map(params![site, service, creator_id, post_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        rows
    };
    for (id, dest, name, size, sha, md5, width) in rows {
        fill_file(core, id, &dest, &name, size, width.is_none(), hash && (sha.is_none() || md5.is_none()))?;
    }
    Ok(())
}

/// Fill in one library file's details from the file. Returns whether
/// anything was learned.
fn fill_file(
    core: &Core,
    id: i64,
    dest: &str,
    name: &str,
    size: Option<i64>,
    dims: bool,
    hash: bool,
) -> Result<bool> {
    let path = Path::new(dest);
    let kind = MediaKind::from_name(name);
    let info = (dims && matches!(kind, MediaKind::Image | MediaKind::Video))
        .then(|| media_info(path))
        .map(|i| i.unwrap_or_default());
    let len = if size.is_none_or(|s| s <= 0) {
        std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| m.len() as i64)
    } else {
        None
    };
    let hashes = if hash {
        crate::download::hashes_of(path).ok()
    } else {
        None
    };
    if info.is_none() && len.is_none() && hashes.is_none() {
        return Ok(false);
    }
    let (sha, md5) = hashes.unzip();
    // Width 0: looked, nothing readable (so it isn't read again).
    let w = info.map(|i| i.width.unwrap_or(0) as i64);
    core.db.conn()?.execute(
        "UPDATE library_files SET
           size = COALESCE(?2, size), width = COALESCE(?3, width), height = COALESCE(?4, height),
           duration_ms = COALESCE(?5, duration_ms), sha256 = COALESCE(sha256, ?6), md5 = COALESCE(md5, ?7)
         WHERE id = ?1",
        params![
            id,
            len,
            w,
            info.and_then(|i| i.height).map(|h| h as i64),
            info.and_then(|i| i.duration_ms),
            sha,
            md5
        ],
    )?;
    Ok(true)
}

/// Progress of a check of the library against the download folder.
#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryCheck {
    pub total: i64,
    pub checked: i64,
    /// Found gone (or another size) now.
    pub missing: i64,
    /// Back in the folder after being noted gone.
    pub restored: i64,
    /// Files whose details were filled in.
    pub filled: i64,
    /// Couldn't be read (the drive was busy): left as they were.
    pub unreadable: i64,
    /// Files in the folder the library didn't know about, taken in.
    pub found: i64,
    pub running: bool,
    pub error: Option<String>,
}

static CHECK: OnceLock<Mutex<LibraryCheck>> = OnceLock::new();
static CHECK_CANCEL: AtomicBool = AtomicBool::new(false);

pub fn check_status() -> LibraryCheck {
    CHECK.get_or_init(Default::default).lock().clone()
}

pub fn cancel_check() {
    CHECK_CANCEL.store(true, Ordering::SeqCst);
}

/// Look at every library file in the download folder: note files that are
/// gone (or back), and fill in sizes, dimensions and durations (and, with
/// `hash`, missing hashes, which reads whole files). The only thing that
/// reads the whole folder; it runs only when asked.
pub fn start_check(core: Arc<Core>, hash: bool) -> Result<LibraryCheck> {
    {
        let mut st = CHECK.get_or_init(Default::default).lock();
        if st.running {
            return Ok(st.clone());
        }
        *st = LibraryCheck {
            running: true,
            ..Default::default()
        };
    }
    CHECK_CANCEL.store(false, Ordering::SeqCst);
    tauri::async_runtime::spawn_blocking(move || {
        let r = run_check(&core, hash);
        let st = {
            let mut st = CHECK.get_or_init(Default::default).lock();
            st.running = false;
            if let Err(e) = r {
                st.error = Some(e.to_string());
            }
            st.clone()
        };
        log::info!("library check: {st:?}");
        let _ = core.app.emit("library-check", &st);
        let _ = core.app.emit("downloads-changed", ());
    });
    Ok(check_status())
}

fn run_check(core: &Arc<Core>, hash: bool) -> Result<()> {
    let emit = |core: &Core| {
        let _ = core.app.emit("library-check", check_status());
    };
    if !core.download_root_reachable() {
        return Err(crate::error::Error::other(
            "the download folder can't be reached; nothing was changed",
        ));
    }
    type Row = (i64, String, String, String, String, String, String, Option<i64>, Option<String>, Option<String>, Option<i64>, bool);
    let rows: Vec<Row> = {
        let conn = core.db.conn()?;
        let mut st = conn.prepare(
            "SELECT id, site, service, creator_id, post_id, dest, name, size, sha256, md5, width, missing_at IS NOT NULL
             FROM library_files ORDER BY dest",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?,
                    r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?,
                ))
            })?
            .collect::<std::result::Result<_, _>>()?;
        rows
    };
    CHECK.get_or_init(Default::default).lock().total = rows.len() as i64;
    emit(core);
    let mut changed: HashSet<PostKey> = HashSet::new();
    let mut unreadable_run = 0;
    for (i, (id, site, service, creator_id, post_id, dest, name, size, sha, md5, width, was_missing)) in
        rows.into_iter().enumerate()
    {
        if CHECK_CANCEL.load(Ordering::SeqCst) {
            break;
        }
        let probe = crate::core::probe_library_file(&dest, size);
        let mut st_delta = (0, 0, 0, 0); // missing, restored, filled, unreadable
        match probe {
            Some(true) => {
                unreadable_run = 0;
                let conn = core.db.conn()?;
                conn.execute(
                    "UPDATE library_files SET missing_at = NULL, checked_at = ?2 WHERE id = ?1",
                    params![id, now()],
                )?;
                drop(conn);
                if was_missing {
                    st_delta.1 = 1;
                }
                let is_dir = Path::new(&dest).is_dir();
                if !is_dir && fill_file(core, id, &dest, &name, size, width.is_none(), hash && (sha.is_none() || md5.is_none()))? {
                    st_delta.2 = 1;
                }
                if was_missing || st_delta.2 > 0 {
                    changed.insert((site, service, creator_id, post_id));
                }
            }
            Some(false) => {
                unreadable_run = 0;
                if !was_missing {
                    // Gone just now, or the whole drive? Only a reachable
                    // folder makes it gone.
                    if !core.download_root_reachable() {
                        return Err(crate::error::Error::other(
                            "the download folder stopped being reachable; the check stopped",
                        ));
                    }
                    core.db.conn()?.execute(
                        "UPDATE library_files SET missing_at = ?2, checked_at = ?2 WHERE id = ?1",
                        params![id, now()],
                    )?;
                    st_delta.0 = 1;
                    changed.insert((site, service, creator_id, post_id));
                }
            }
            None => {
                st_delta.3 = 1;
                unreadable_run += 1;
                if unreadable_run >= 50 {
                    return Err(crate::error::Error::other(
                        "the download folder isn't answering; the check stopped",
                    ));
                }
            }
        }
        {
            let mut st = CHECK.get_or_init(Default::default).lock();
            st.checked += 1;
            st.missing += st_delta.0;
            st.restored += st_delta.1;
            st.filled += st_delta.2;
            st.unreadable += st_delta.3;
        }
        if i % 100 == 0 {
            emit(core);
        }
    }
    if !CHECK_CANCEL.load(Ordering::SeqCst) {
        take_in_untracked(core, &mut changed)?;
    }
    for (site, service, creator_id, post_id) in changed {
        if let Err(e) = core.rewrite_post_json(&site, &service, &creator_id, &post_id) {
            log::warn!("post {post_id}: could not update its post.json: {e}");
        }
    }
    Ok(())
}

/// Files already in the folder that the library doesn't know about (from
/// an earlier version, another folder pattern or another site's copy):
/// every stored post of a creator something was downloaded from is looked
/// for in the folder, and what's there is recorded as downloaded.
fn take_in_untracked(core: &Arc<Core>, changed: &mut HashSet<PostKey>) -> Result<()> {
    // Creators with downloads (any site: the folder is shared).
    let creators: Vec<(String, String)> = {
        let conn = core.db.conn()?;
        let mut st = conn.prepare(
            "SELECT service, creator_id FROM downloads UNION SELECT service, creator_id FROM library_files",
        )?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        rows
    };
    for (service, creator_id) in creators {
        for site in SiteId::ALL {
            if CHECK_CANCEL.load(Ordering::SeqCst) {
                return Ok(());
            }
            let posts: Vec<String> = {
                let conn = core.db.conn()?;
                let mut st = conn.prepare_cached(
                    "SELECT data FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                )?;
                let rows = st
                    .query_map(params![site.as_str(), service, creator_id], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?;
                rows
            };
            if posts.is_empty() {
                continue;
            }
            let name = crate::relayout::creator_name(core, site, &service, &creator_id)?;
            for data in posts {
                let Ok(post) = serde_json::from_str::<crate::sites::Post>(&data) else {
                    continue;
                };
                match core.take_in_from_disk(&post, &name, None) {
                    Ok(0) => {}
                    Ok(n) => {
                        CHECK.get_or_init(Default::default).lock().found += n as i64;
                        changed.insert((site.as_str().to_string(), service.clone(), creator_id.clone(), post.id.clone()));
                        let _ = core.app.emit("library-check", check_status());
                    }
                    Err(e) => log::warn!("post {}: could not look in its folder: {e}", post.id),
                }
            }
        }
    }
    Ok(())
}

/// The library's details of a post's files, by URL, for its post.json.
pub(crate) struct SavedFile {
    pub completed_at: i64,
    pub size: Option<i64>,
    pub sha256: Option<String>,
    pub md5: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
}

pub(crate) fn saved_files(
    core: &Core,
    site: SiteId,
    service: &str,
    creator_id: &str,
    post_id: &str,
) -> Result<std::collections::HashMap<String, SavedFile>> {
    let conn = core.db.conn()?;
    let mut st = conn.prepare_cached(
        "SELECT url, completed_at, size, sha256, md5, width, height, duration_ms FROM library_files
         WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4
           AND missing_at IS NULL AND revision IS NULL",
    )?;
    let rows = st.query_map(params![site.as_str(), service, creator_id, post_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            SavedFile {
                completed_at: r.get(1)?,
                size: r.get(2)?,
                sha256: r.get(3)?,
                md5: r.get(4)?,
                width: r.get::<_, Option<i64>>(5)?.filter(|w| *w > 0),
                height: r.get::<_, Option<i64>>(6)?.filter(|h| *h > 0),
                duration_ms: r.get(7)?,
            },
        ))
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The creator's name as their downloads were saved under.
pub(crate) fn saved_creator_name(core: &Core, site: &str, service: &str, creator_id: &str, post_id: &str) -> Result<Option<String>> {
    Ok(core
        .db
        .conn()?
        .query_row(
            "SELECT creator_name FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3
             ORDER BY post_id = ?4 DESC LIMIT 1",
            params![site, service, creator_id, post_id],
            |r| r.get(0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fixture(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn reads_image_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        let i = media_info(&write_fixture(dir.path(), "a.png", &png)).unwrap();
        assert_eq!((i.width, i.height), (Some(640), Some(480)));

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&[0x20, 0x03, 0x58, 0x02]); // 800 x 600
        gif.extend_from_slice(&[0; 10]);
        let i = media_info(&write_fixture(dir.path(), "a.gif", &gif)).unwrap();
        assert_eq!((i.width, i.height), (Some(800), Some(600)));

        // JPEG: SOI, an APP0 segment, then SOF0 (1080 x 1920).
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00];
        jpg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x07, 0x80, 0x04, 0x38, 0x03, 0, 0, 0, 0, 0]);
        let i = media_info(&write_fixture(dir.path(), "a.jpg", &jpg)).unwrap();
        assert_eq!((i.width, i.height), (Some(1080), Some(1920)));
    }

    #[test]
    fn reads_mp4_size_and_duration() {
        let dir = tempfile::tempdir().unwrap();
        // mvhd v0: timescale 1000, duration 12_345.
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&12_345u32.to_be_bytes());
        // An audio track (no size), then a 1920x1080 video track.
        let audio = mp4_box(b"trak", &mp4_box(b"tkhd", &[0u8; 84]));
        let mut tkhd = vec![0u8; 84];
        tkhd[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
        tkhd[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
        let video = mp4_box(b"trak", &mp4_box(b"tkhd", &tkhd));
        let moov = mp4_box(b"moov", &[mp4_box(b"mvhd", &mvhd), audio, video].concat());
        let mut file = mp4_box(b"ftyp", b"isom\0\0\0\0");
        file.extend(mp4_box(b"mdat", &[0u8; 1000]));
        file.extend(moov); // at the end, as many encoders write it
        let i = media_info(&write_fixture(dir.path(), "a.mp4", &file)).unwrap();
        assert_eq!(i, MediaInfo { width: Some(1920), height: Some(1080), duration_ms: Some(12_345) });
    }

    #[test]
    fn reads_webm_size_and_duration() {
        let dir = tempfile::tempdir().unwrap();
        let el = |id: &[u8], body: &[u8]| {
            let mut v = id.to_vec();
            v.push(0x80 | body.len() as u8); // 1-byte size (bodies < 127)
            v.extend_from_slice(body);
            v
        };
        let header = el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"webm"));
        let info = el(
            &[0x15, 0x49, 0xA9, 0x66],
            &[el(&[0x2A, 0xD7, 0xB1], &[0x0F, 0x42, 0x40]), el(&[0x44, 0x89], &2500.0f64.to_be_bytes())].concat(),
        );
        let video = el(&[0xE0], &[el(&[0xB0], &[0x05, 0x00]), el(&[0xBA], &[0x02, 0xD0])].concat());
        let tracks = el(&[0x16, 0x54, 0xAE, 0x6B], &el(&[0xAE], &[el(&[0xD7], &[1]), video].concat()));
        let mut seg = vec![0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]; // unknown size
        seg.extend(info);
        seg.extend(tracks);
        seg.extend(el(&[0x1F, 0x43, 0xB6, 0x75], &[0; 20]));
        let i = media_info(&write_fixture(dir.path(), "a.webm", &[header, seg].concat())).unwrap();
        assert_eq!(i, MediaInfo { width: Some(1280), height: Some(720), duration_ms: Some(2500) });
    }
}

#[cfg(test)]
mod real_files {
    /// `STASHDDL_MEDIA_DIR=... cargo test real_media -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_media() {
        let dir = std::env::var("STASHDDL_MEDIA_DIR").unwrap();
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
        names.sort();
        for p in names {
            println!("{} {:?}", p.file_name().unwrap().to_string_lossy(), super::media_info(&p));
        }
    }
}
