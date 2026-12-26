//! Shared booru cache packs: cached post IDs, MD5s, tags, dimensions
//! and reusable download URL patterns, for sharing Booru post metadata.
//!
//! Version 2 uses immutable, content-addressed 7z files in stable post-ID
//! ranges. The all-sites pack references the same files as individual sites.
//! Only changed ranges are recompressed when exporting into the same folder.
//! Keep v1's manifest.json and files unchanged for older clients.
//!
//! Each archive has pack.json, tags.txt (a pack-local tag dictionary) and
//! posts.tsv. Standard full-MD5 URLs reference a prefix/extension pattern in
//! pack.json; other URLs are left blank in new V2 exports. Cursor metadata is in the
//! manifest so advancing an index doesn't force rewriting an archive.
//!
//! The cache never exports downloaded-file SHA-256s or Hydrus-only rows.
//! Import remains additive: existing values and local cursors win.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::boorus::Booru;
use crate::booru_cache_stats::HashCounts;
use crate::core::Core;
use crate::db::now;
use crate::download::sha256_of as sha256_file;
use crate::error::{Error, Result};

#[path = "booru_share/cleanup.rs"]
mod cleanup;
pub use cleanup::ArchiveCleanup;

static EXPORT: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[path = "booru_share/peer.rs"]
mod peer;

#[path = "booru_share/contribution_upload.rs"]
mod contribution_upload;
#[path = "booru_share/creator_profile_upload.rs"]
pub(crate) mod creator_profile_upload;
#[path = "booru_share/contribution_queue.rs"]
mod contribution_queue;
#[path = "booru_share/dirty.rs"]
mod dirty;
pub(crate) use dirty::install as install_contribution_tracking;
pub(crate) use contribution_queue::{clear_local_booru_cache, ContributionQueueStatus, configure_contribution_queue, contribution_queue_status, retry_contribution_site, set_contribution_queue_paused, stop_contribution_queue};

// A prepared ticket is valid only while this app process is running. The
// JSON and archive names are frozen before the UI can approve the transfer.
struct PreparedTicket {
    id: String,
    dir: PathBuf,
    proposal: Vec<u8>,
    draft: tempfile::TempDir,
}

fn close_prepared_draft(ticket: Arc<PreparedTicket>) {
    if let Ok(ticket) = Arc::try_unwrap(ticket) {
        if let Err(e) = ticket.draft.close() {
            log::warn!("Could not clean up a submitted cache contribution: {e}");
        }
    }
}

static PREPARED_TICKETS: std::sync::Mutex<VecDeque<Arc<PreparedTicket>>> =
    std::sync::Mutex::new(VecDeque::new());
static SUBMITTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) fn discard_prepared_contributions() {
    // In-memory tickets cannot be submitted after restart. Active uploads keep
    // their own Arc, so this only drops drafts that no upload still needs.
    let tickets = std::mem::take(&mut *PREPARED_TICKETS.lock().unwrap());
    drop(tickets);
}

const WRITE_SCOPE: &str = "argonaut-cache-write";
const WRITE_ACCOUNT: &str = "Argonaut-Cache";

fn valid_submission_token(token: &str) -> bool {
    token.strip_prefix("github_pat_").is_some_and(|suffix| {
        suffix.len() >= 16 && token.len() <= 512
            && suffix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

fn contribution_token(db: &crate::db::Db) -> Result<Option<String>> {
    crate::credential_vault::get(db, WRITE_SCOPE, WRITE_ACCOUNT, None)
        .map_err(|_| Error::other("Could not read the cache submission token from the system credential store."))
}

pub(crate) fn contribution_token_saved(db: &crate::db::Db) -> Result<bool> {
    Ok(contribution_token(db)?.is_some())
}

pub(crate) fn set_contribution_token(db: &crate::db::Db, token: Option<&str>) -> Result<bool> {
    let token = token.map(str::trim);
    if token.is_some_and(|value| !valid_submission_token(value)) {
        return Err(Error::other("Enter a GitHub fine-grained personal access token."));
    }
    crate::credential_vault::set(db, WRITE_SCOPE, WRITE_ACCOUNT, token)
        .map_err(|_| Error::other("Could not update the cache submission token in the system credential store."))?;
    Ok(token.is_some())
}

pub const FORMAT: &str = "stashddl-booru-cache";
const MANIFEST_V2: &str = "manifest-v2.json";
const PACK_V2: u32 = 2;
const SHARD_ID_SPAN: i64 = 500_000;
// Stay below GitHub’s 50 MiB large-file warning, with some headroom.
const MAX_SHARD_BYTES: u64 = 48_000_000;
type FillCursor = (String, String, Option<String>, Option<i64>);
const CACHE_FEED: &str =
    "https://raw.githubusercontent.com/The-Nautilus-Society/Argonaut-Cache/main/booru-cache/";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackFile {
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
    pub posts: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackInfo {
    /// The booru's key, or none for the pack of every booru.
    pub booru: Option<String>,
    pub label: String,
    pub posts: usize,
    pub tags: usize,
    /// Counts inferred from original file URLs; absent in older manifests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_counts: Option<MediaCounts>,
    /// Deduplicated MD5s in exactly these archives (optional for old manifests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash_counts: Option<HashCounts>,
    pub files: Vec<PackFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fill: Vec<FillCursor>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaCounts {
    pub images: usize,
    pub videos: usize,
    pub gifs: usize,
    pub unknown: usize,
}

impl MediaCounts {
    fn record(&mut self, url: &str) {
        // Count the original URL before export redacts its path. Never infer
        // from thumbnail, query parameters or post dimensions.
        let path = url
            .split(['?', '#'])
            .next()
            .and_then(|u| {
                u.strip_prefix("https://")
                    .or_else(|| u.strip_prefix("http://"))
            })
            .and_then(|u| u.split_once('/'))
            .filter(|(host, _)| !host.is_empty())
            .map_or("", |(_, path)| path);
        match crate::media::mime_for(Path::new(path)) {
            "image/gif" => self.gifs += 1,
            mime if mime.starts_with("image/") => self.images += 1,
            mime if mime.starts_with("video/") => self.videos += 1,
            _ => self.unknown += 1,
        }
    }

    fn add(&mut self, other: Self) {
        self.images += other.images;
        self.videos += other.videos;
        self.gifs += other.gifs;
        self.unknown += other.unknown;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub format: String,
    pub version: u32,
    pub exported: i64,
    pub packs: Vec<PackInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackMeta {
    format: String,
    version: u32,
    booru: Option<String>,
    exported: i64,
    /// (booru, search, cursor, done_at) of the exporter's fill.
    fill: Vec<FillCursor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    urls: Vec<FilePattern>,
}

/// Keep an archive's origin bound to its manifest across the entire import.
struct PublishedManifest<'a> {
    base: &'a str,
    manifest: Manifest,
}

impl PublishedManifest<'_> {
    fn archive_url(&self, name: &str) -> Result<String> {
        if !safe_pack_name(name) {
            return Err(Error::other("bad file name in the manifest"));
        }
        Ok(format!("{}{name}", self.base))
    }
}

async fn read_manifest(http: &crate::http::Http, url: String, version: u32) -> Result<Option<Manifest>> {
    // Shared cache downloads are anonymous, even if a GitHub token is configured.
    let req = http.client().get(url);
    let response = http.send(req).await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let manifest: Manifest = response.error_for_status()?.json().await?;
    if manifest.format != FORMAT || manifest.version != version {
        return Err(Error::other(
            "the published booru cache is in a format this version doesn't read",
        ));
    }
    Ok(Some(manifest))
}

async fn fetch_published_manifest<'a>(
    http: &crate::http::Http,
    base: &'a str,
) -> Result<PublishedManifest<'a>> {
    let manifest = read_manifest(http, format!("{base}{MANIFEST_V2}"), PACK_V2).await?
        .ok_or_else(|| Error::other("The published Booru cache manifest is not available in Argonaut-Cache."))?;
    Ok(PublishedManifest { base, manifest })
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Proposal {
    base_manifest_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_site_sha256: Option<String>,
    site: String,
    replace: Vec<String>,
    archives: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedContribution {
    pub prepared_id: String,
    pub archive_count: usize,
    pub replacement_count: usize,
    pub posts: u64,
}

fn contribution_files<'a>(manifest: &'a Manifest, site: &str) -> Result<HashMap<&'a str, &'a PackFile>> {
    // Mirror the proposal workflow's wire limits; the server still validates
    // decompressed content, IDs and exact superset coverage.
    let mut packs = manifest.packs.iter().filter(|p| p.booru.as_deref() == Some(site));
    let Some(pack) = packs.next() else { return Ok(HashMap::new()) };
    if packs.next().is_some() || pack.posts == 0
        || pack.files.is_empty() || pack.files.len() > 120 {
        return Err(Error::other("The site pack must have between 1 and 120 contribution archives."));
    }
    let mut files = HashMap::new();
    for f in &pack.files {
        if f.sha256.len() != 64
            || !f.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || f.file != format!("v2-{site}-{}.7z", f.sha256)
            || f.bytes == 0 || f.bytes > MAX_SHARD_BYTES
            || f.posts == 0 || f.posts > SHARD_ID_SPAN as usize
            || files.insert(f.file.as_str(), f).is_some()
        {
            return Err(Error::other("The site pack contains an invalid or duplicate contribution archive."));
        }
    }
    if pack.files.iter().map(|f| f.posts).sum::<usize>() != pack.posts {
        return Err(Error::other("The site pack post total does not match its archives."));
    }
    Ok(files)
}

// Archive names contain the validated SHA-256 of immutable archive bytes.
// Other sites and derived manifest statistics cannot change this baseline.
fn archive_set_digest<'a>(names: impl Iterator<Item = &'a str>) -> String {
    use sha2::{Digest, Sha256};
    let mut sorted: Vec<_> = names.collect();
    sorted.sort_unstable();
    hex::encode(Sha256::digest(sorted.join("\n").as_bytes()))
}

fn site_digest(manifest: &Manifest, site: &str) -> Result<String> {
    let files = contribution_files(manifest, site)?;
    Ok(archive_set_digest(files.keys().copied()))
}

fn proposal_for(base: &Manifest, next: &Manifest, site: &str, digest: String) -> Result<Option<Proposal>> {
    let before = contribution_files(base, site)?;
    let after = contribution_files(next, site)?;
    let mut kept = HashSet::new();
    let mut archives = Vec::new();
    for (&name, file) in &after {
        if before.contains_key(name) {
            kept.insert(name);
            continue;
        }
        // The archive bytes can differ between compressors, even when the
        // ordered uncompressed entries have the same published digest.
        let same_content = file.content.as_deref().filter(|digest| {
            digest.len() == 64
                && digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && after.values().filter(|f| f.content.as_deref() == Some(*digest)).count() == 1
        }).and_then(|digest| {
            let mut matches = before.iter().filter(|(_, f)| f.content.as_deref() == Some(digest));
            let (prior, _) = matches.next()?;
            (matches.next().is_none() && !after.contains_key(*prior)).then_some(*prior)
        });
        if let Some(prior) = same_content {
            kept.insert(prior);
        } else {
            archives.push(name.to_owned());
        }
    }
    let mut replace: Vec<_> = before.keys().filter(|name| !kept.contains(**name))
        .map(|name| (*name).to_owned()).collect();
    if archives.is_empty() {
        return if replace.is_empty() { Ok(None) } else {
            Err(Error::other("A contribution cannot only remove published archives."))
        };
    }
    archives.sort_unstable();
    replace.sort_unstable();
    Ok(Some(Proposal { base_manifest_sha256: digest, base_site_sha256: Some(archive_set_digest(before.keys().copied())), site: site.into(), replace, archives }))
}

async fn contribution_base(http: &crate::http::Http) -> Result<(PublishedManifest<'static>, String)> {
    use sha2::{Digest, Sha256};

    use std::sync::atomic::{AtomicU64, Ordering};
    static CHECK: AtomicU64 = AtomicU64::new(0);
    let check = CHECK.fetch_add(1, Ordering::Relaxed);
    let url = format!("{CACHE_FEED}{MANIFEST_V2}?contribution={}-{}-{check}", now(), std::process::id());
    // Contributions must use the authoritative source, never the read fallback.
    let reply = http.send(http.client().get(url).header(reqwest::header::CACHE_CONTROL, "no-cache")).await?;
    if reply.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(Error::other("Argonaut-Cache isn't publicly available. You can still export a local cache, but cannot prepare a contribution yet."));
    }
    let raw = reply.error_for_status()?.bounded_bytes(8 * 1024 * 1024).await?;
    let manifest: Manifest = serde_json::from_slice(&raw)?;
    if manifest.format != FORMAT || manifest.version != PACK_V2
        || !manifest.packs.iter().any(|p| p.booru.is_none() && !p.files.is_empty())
    {
        return Err(Error::other("Argonaut-Cache needs a valid V2 manifest before accepting contributions."));
    }
    let digest = hex::encode(Sha256::digest(&raw));
    Ok((PublishedManifest { base: CACHE_FEED, manifest }, digest))
}

/// One post row as exported.
struct Row {
    booru: String,
    id: String,
    md5: String,
    file_url: String,
    width: Option<i64>,
    height: Option<i64>,
    tags: Vec<String>,
}

const EXPORT_ROWS: &str = "SELECT booru, post_id, COALESCE(md5, ''), COALESCE(file_url, ''), width, height,
    (SELECT tags FROM booru_post_tags_read t WHERE t.booru=p.booru AND t.post_id=p.post_id)
    FROM booru_posts_read p WHERE booru=?1 AND via_hydrus=0";

fn decode_export_row(r: &r2d2_sqlite::rusqlite::Row<'_>) -> r2d2_sqlite::rusqlite::Result<Row> {
    let tags: String = r.get(6)?;
    Ok(Row { booru:r.get(0)?, id:r.get(1)?, md5:r.get(2)?, file_url:r.get(3)?,
        width:r.get(4)?, height:r.get(5)?, tags:serde_json::from_str(&tags).unwrap_or_default() })
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct FilePattern {
    prefix: String,
    suffix: String,
    sharded: bool,
}

fn md5_text(md5: &str) -> bool {
    md5.len() == 32 && md5.bytes().all(|c| c.is_ascii_hexdigit())
}

impl FilePattern {
    fn from_url(booru: &str, url: &str, md5: &str) -> Option<Self> {
        if !md5_text(md5)
            || matches!(booru, "sankaku" | "idolcomplex")
            || !(url.starts_with("https://") || url.starts_with("http://"))
            || url
                .bytes()
                .any(|c| !c.is_ascii_graphic() || matches!(c, b'?' | b'#' | b'@' | b'%' | b'\\'))
        {
            return None;
        }
        // Only pack predictable filenames on known hosts. Never guess a CDN,
        // share tokens, or keep a one-off directory as a literal URL.
        let (dir, filename) = url.rsplit_once('/')?;
        let ext = filename.strip_prefix(md5)?.strip_prefix('.')?;
        if ext.is_empty() || ext.len() > 8 || !ext.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        let root = dir
            .strip_suffix(&md5[2..4])
            .and_then(|s| s.strip_suffix('/'))
            .and_then(|s| s.strip_suffix(&md5[..2]))
            .and_then(|s| s.strip_suffix('/'));
        Some(Self {
            prefix: format!("{}/", root.unwrap_or(dir)),
            suffix: format!(".{ext}"),
            sharded: root.is_some(),
        })
    }

    fn expand(&self, md5: &str) -> Option<String> {
        if !md5_text(md5) {
            return None;
        }
        Some(if self.sharded {
            format!(
                "{}{}/{}/{}{}",
                self.prefix,
                &md5[..2],
                &md5[2..4],
                md5,
                self.suffix
            )
        } else {
            format!("{}{}{}", self.prefix, md5, self.suffix)
        })
    }
}

fn encode_pack(meta: &PackMeta, rows: &[Row]) -> Result<(usize, PackedEntries)> {
    use std::fmt::Write as _;
    let mut ids: HashMap<&str, usize> = HashMap::new();
    let mut tags: Vec<&str> = Vec::new();
    let mut url_ids = HashMap::new();
    let mut meta = meta.clone();
    let mut uses = HashMap::new();
    if meta.version >= PACK_V2 {
        for r in rows {
            if let Some(pattern) = FilePattern::from_url(&r.booru, &r.file_url, &r.md5) {
                *uses.entry(pattern).or_insert(0usize) += 1;
            }
        }
        // Check the host once per reusable pattern, not once per post.
        uses.retain(|pattern, count| *count > 1 && Booru::is_booru_host(&pattern.prefix));
    }
    let mut posts = String::with_capacity(rows.len() * 90);
    posts.push_str("# booru\tpost\tmd5\tfile_url\twidth\theight\ttags\n");
    for r in rows {
        write!(posts, "{}\t{}\t{}\t", r.booru, clean(&r.id), r.md5)
            .expect("writing a String cannot fail");
        let pattern = if meta.version >= PACK_V2 {
            FilePattern::from_url(&r.booru, &r.file_url, &r.md5)
                .filter(|pattern| uses.contains_key(pattern))
        } else {
            None
        };
        if let Some(pattern) = pattern {
            let id = *url_ids.entry(pattern.clone()).or_insert_with(|| {
                let id = meta.urls.len();
                meta.urls.push(pattern);
                id
            });
            write!(posts, "@{id}").expect("writing a String cannot fail");
        } else if meta.version < PACK_V2 {
            posts.push_str(&clean(&r.file_url));
        }
        posts.push('\t');
        if let Some(width) = r.width {
            write!(posts, "{width}").expect("writing a String cannot fail");
        }
        posts.push('\t');
        if let Some(height) = r.height {
            write!(posts, "{height}").expect("writing a String cannot fail");
        }
        posts.push('\t');
        for (i, tag) in r.tags.iter().enumerate() {
            if i != 0 {
                posts.push(',');
            }
            let id = *ids.entry(tag).or_insert_with(|| {
                let id = tags.len();
                tags.push(tag);
                id
            });
            write!(posts, "{id}").expect("writing a String cannot fail");
        }
        posts.push('\n');
    }
    let mut tags_txt = String::new();
    for tag in &tags {
        tags_txt.push_str(&clean(tag));
        tags_txt.push('\n');
    }
    let entries = [
        ("pack.json", serde_json::to_vec(&meta)?),
        ("tags.txt", tags_txt.into_bytes()),
        ("posts.tsv", posts.into_bytes()),
    ];
    Ok((tags.len(), entries))
}

type PackedEntries = [(&'static str, Vec<u8>); 3];

fn content_hash(entries: &PackedEntries) -> String {
    use sha2::Digest;
    let mut hash = sha2::Sha256::new();
    for (_, bytes) in entries {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    hex::encode(hash.finalize())
}

fn write_archive(path: &Path, entries: PackedEntries) -> Result<()> {
    let result = (|| -> Result<()> {
        use sevenz_rust2::encoder_options::Lzma2Options;
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration};
        let mut w = ArchiveWriter::create(path).map_err(|e| Error::other(e.to_string()))?;
        let threads = std::thread::available_parallelism()
            .map_or(2, |n| n.get() as u32)
            .min(4);
        w.set_content_methods(vec![EncoderConfiguration::from(
            Lzma2Options::from_level_mt(7, threads, 8 << 20),
        )]);
        for (name, data) in entries {
            let mut entry = ArchiveEntry::new_file(name);
            entry.size = data.len() as u64;
            w.push_archive_entry(entry, Some(std::io::Cursor::new(data)))
                .map_err(|e| Error::other(e.to_string()))?;
        }
        w.finish().map_err(|e| Error::other(e.to_string()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

fn safe_pack_name(name: &str) -> bool {
    name.ends_with(".7z")
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
}

fn shard_bucket(id: &str) -> i64 {
    id.parse::<i64>()
        .unwrap_or_default()
        .div_euclid(SHARD_ID_SPAN)
}

fn write_shards(
    dir: &Path,
    key: &str,
    meta: &PackMeta,
    rows: &[Row],
    previous: &HashMap<String, PackFile>,
    max_bytes: u64,
    published: bool,
) -> Result<(usize, Vec<PackFile>)> {
    let (tags, entries) = encode_pack(meta, rows)?;
    let content = content_hash(&entries);
    if let Some(file) = previous.get(&content) {
        if file.bytes <= max_bytes && safe_pack_name(&file.file) {
            // A prepared contribution can reference an unchanged archive
            // already present in the exact verified published manifest. It
            // stages only changed archives; manual exports still need bytes.
            if published && file.posts == rows.len()
                && file.file == format!("v2-{key}-{}.7z", file.sha256) {
                return Ok((tags, vec![file.clone()]));
            }
            let path = dir.join(&file.file);
            if path.metadata().is_ok_and(|m| m.len() == file.bytes)
                && sha256_file(&path).is_ok_and(|hash| hash == file.sha256)
            {
                return Ok((tags, vec![file.clone()]));
            }
        }
    }
    let temp = dir.join("stashddl-shard.7z.part");
    write_archive(&temp, entries)?;
    let bytes = std::fs::metadata(&temp)?.len();
    if bytes > max_bytes {
        let _ = std::fs::remove_file(&temp);
        if rows.len() < 2 {
            return Err(Error::other(
                "one Booru post is too large for a shared cache file",
            ));
        }
        let (left, right) = rows.split_at(rows.len() / 2);
        let (left_tags, mut left_files) = write_shards(dir, key, meta, left, previous, max_bytes, published)?;
        let (right_tags, right_files) = write_shards(dir, key, meta, right, previous, max_bytes, published)?;
        left_files.extend(right_files);
        return Ok((left_tags + right_tags, left_files));
    }
    let sha256 = sha256_file(&temp)?;
    let file = format!("v2-{key}-{sha256}.7z");
    std::fs::rename(temp, dir.join(&file))?;
    Ok((
        tags,
        vec![PackFile {
            file,
            bytes,
            sha256,
            posts: rows.len(),
            content: Some(content),
        }],
    ))
}

/// Read a pack file: its meta, tags and rows.
fn read_pack(path: &Path) -> Result<(PackMeta, Vec<Row>)> {
    let mut entries: HashMap<String, Vec<u8>> = HashMap::new();
    sevenz_rust2::decompress_with_extract_fn(std::fs::File::open(path)?, "", |entry, reader, _| {
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf)?;
        entries.insert(entry.name().to_string(), buf);
        Ok(true)
    })
    .map_err(|e| Error::other(format!("not a booru cache pack: {e}")))?;
    let meta: PackMeta = serde_json::from_slice(
        entries
            .get("pack.json")
            .ok_or_else(|| Error::other("not a booru cache pack"))?,
    )?;
    if meta.format != FORMAT || !matches!(meta.version, 1 | PACK_V2) {
        return Err(Error::other("not a booru cache pack"));
    }
    let tags_txt = String::from_utf8_lossy(
        entries
            .get("tags.txt")
            .map(Vec::as_slice)
            .unwrap_or_default(),
    )
    .into_owned();
    let tags: Vec<&str> = tags_txt.lines().collect();
    let posts = String::from_utf8_lossy(
        entries
            .get("posts.tsv")
            .map(Vec::as_slice)
            .unwrap_or_default(),
    )
    .into_owned();
    let mut rows = Vec::new();
    for line in posts
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
    {
        let fields: Vec<_> = line.splitn(7, '\t').collect();
        let [booru, id, md5, stored, width, height, tag_ids] = fields.as_slice() else {
            return Err(Error::other("incomplete booru cache row"));
        };
        let file_url = if meta.version == PACK_V2 {
            if let Some(value) = stored.strip_prefix("@@") {
                format!("@{value}")
            } else if let Some(index) = stored.strip_prefix('@') {
                index
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| meta.urls.get(i))
                    .and_then(|pattern| pattern.expand(md5))
                    .ok_or_else(|| Error::other("bad file URL pattern in the booru cache"))?
            } else {
                stored.to_string()
            }
        } else {
            stored.to_string()
        };
        rows.push(Row {
            booru: booru.to_string(),
            id: id.to_string(),
            md5: md5.to_string(),
            file_url,
            width: width.parse().ok(),
            height: height.parse().ok(),
            tags: tag_ids
                .split(',')
                .filter_map(|i| i.parse::<usize>().ok())
                .filter_map(|i| tags.get(i).map(|t| t.to_string()))
                .collect(),
        });
    }
    Ok((meta, rows))
}

fn import_fill(conn: &r2d2_sqlite::rusqlite::Connection, cursors: &[FillCursor]) -> Result<()> {
    let mut fill = conn.prepare(
        "INSERT OR IGNORE INTO booru_fill (booru, search, cursor, done_at, pages, updated_at)
         VALUES (?1, ?2, ?3, ?4, 0, ?5)",
    )?;
    for (b, s, c, d) in cursors {
        if Booru::parse(b).is_some() {
            fill.execute(params![b, s, c, d, now()])?;
        }
    }
    Ok(())
}

struct ImportResult {
    added: usize,
    complete: bool,
}

fn import_pack(
    db: &crate::db::Db,
    path: &Path,
    installed: Option<(&str, &str)>,
) -> Result<ImportResult> {
    let (meta, rows) = read_pack(path)?;
    let Some(receipt) = installed else {
        return import_rows(db, meta, rows.into_iter().map(Ok), None);
    };
    // Published archives are verified and fully decoded before importing.
    // A 500k-post shard must not monopolize SQLite's single writer.
    // Upserts are idempotent; a crash between batches leaves no receipt,
    // so the next sync safely repeats the archive and finishes it.
    let mut batch_meta = meta.clone();
    batch_meta.fill.clear();
    batch_meta.urls.clear();
    let mut rows = rows.into_iter();
    let mut added = 0;
    let mut complete = meta.booru.as_deref().is_none_or(|b| Booru::parse(b).is_some());
    loop {
        let batch: Vec<_> = rows.by_ref().take(1000).collect();
        if batch.is_empty() { break; }
        let result = import_rows(db, batch_meta.clone(), batch.into_iter().map(Ok), None)?;
        added += result.added;
        complete &= result.complete;
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Fill progress and the exact archive receipt are recorded only after
    // every batch commits. Unknown sites still prevent marking installed.
    let result = import_rows(db, meta, std::iter::empty(), complete.then_some(receipt))?;
    Ok(ImportResult { added, complete: complete && result.complete })
}

fn import_rows(
    db: &crate::db::Db,
    meta: PackMeta,
    rows: impl Iterator<Item = Result<Row>>,
    installed: Option<(&str, &str)>,
) -> Result<ImportResult> {
    let mut conn = db.conn()?;
    let tx = conn.write_transaction()?;
    let mut complete = meta
        .booru
        .as_deref()
        .is_none_or(|b| Booru::parse(b).is_some());
    let mut added = 0;
    {
        let mut ins = tx.prepare(
            "INSERT INTO booru_posts (booru, post_id, md5, url, tags, sources, file_url, width, height, via_hydrus, fetched_at)
             VALUES (?1, ?2, NULLIF(?3, ''), ?4, ?5, '[]', NULLIF(?6, ''), ?7, ?8, 0, ?9)
             ON CONFLICT(booru, post_id) DO UPDATE SET
               md5 = COALESCE(md5, excluded.md5),
               file_url = COALESCE(file_url, excluded.file_url),
               width = COALESCE(width, excluded.width), height = COALESCE(height, excluded.height),
               tags = CASE WHEN tags_ids IS NULL AND tags = '[]' THEN excluded.tags ELSE tags END",
        )?;
        let mut known =
            tx.prepare("SELECT 1 FROM booru_posts WHERE booru = ?1 AND post_id = ?2")?;
        for r in rows {
            let r = r?;
            let Some(b) = Booru::parse(&r.booru) else {
                complete = false;
                continue;
            };
            if !known.exists(params![r.booru, r.id])? {
                added += 1;
            }
            ins.execute(params![
                r.booru,
                r.id,
                r.md5.to_ascii_lowercase(),
                b.post_url(&r.id),
                serde_json::to_string(&r.tags)?,
                r.file_url,
                r.width,
                r.height,
                if meta.exported == 0 {
                    now()
                } else {
                    meta.exported
                },
            ])?;
        }
        // The exporter's fill progress, where there's none here.
        import_fill(&tx, &meta.fill)?;
    }
    // Known rows can still help older clients, but only a complete pack is
    // installed. Keep this marker in the same commit as the cache writes.
    if let Some((key, sha)) = installed.filter(|_| complete) {
        record_archive_presence(&tx, key, sha)?;
    }
    tx.commit()?;
    Ok(ImportResult { added, complete })
}

fn stage_pack(data_dir: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let mut file = tempfile::Builder::new()
        .prefix(".booru-cache-download-")
        .suffix(".7z")
        .tempfile_in(data_dir)?;
    file.write_all(bytes)?;
    Ok(file)
}

// Full exports already read the exact rows sent to the archives. Keep one
// site's compact sorted keys in memory, spool them, then count the sorted
// union without a second scan of the database or all archives in RAM.
#[derive(Default)]
struct HashSpool(Vec<BufReader<std::fs::File>>);

impl HashSpool {
    fn add(&mut self, dir: &Path, hashes: &[[u8; 16]]) -> std::io::Result<()> {
        let mut file = tempfile::tempfile_in(dir)?;
        {
            let mut writer = BufWriter::new(&mut file);
            for hash in hashes { writer.write_all(hash)?; }
            writer.flush()?;
        }
        file.rewind()?;
        self.0.push(BufReader::new(file));
        Ok(())
    }

    fn distinct(mut self) -> std::io::Result<u64> {
        fn next(reader: &mut BufReader<std::fs::File>) -> std::io::Result<Option<[u8; 16]>> {
            if reader.fill_buf()?.is_empty() { return Ok(None); }
            let mut bytes = [0; 16];
            reader.read_exact(&mut bytes)?;
            Ok(Some(bytes))
        }
        let mut heap = BinaryHeap::new();
        for (i, reader) in self.0.iter_mut().enumerate() {
            if let Some(k) = next(reader)? { heap.push(Reverse((k,i))); }
        }
        let mut total = 0;
        let mut previous = None;
        while let Some(Reverse((hash,i))) = heap.pop() {
            if previous != Some(hash) {
                total += 1;
                previous = Some(hash);
            }
            if let Some(k) = next(&mut self.0[i])? { heap.push(Reverse((k,i))); }
        }
        Ok(total)
    }
}

fn compose_manifest(exported: i64, mut sites: Vec<PackInfo>, distinct: Option<u64>) -> Manifest {
    sites.sort_by(|a, b| a.booru.cmp(&b.booru));
    let media_counts = sites
        .iter()
        .try_fold(MediaCounts::default(), |mut total, site| {
            total.add(site.media_counts?);
            Some(total)
        });
    // A partial contribution is mixed with retained published archives.
    // Their union is not the sum of per-site distinct counts.
    let hash_counts = if let [only] = sites.as_slice() {
        only.hash_counts
    } else {
        distinct.and_then(|unique_files| {
            let posts_without_md5 = sites.iter().try_fold(0, |n, p| Some(n + p.hash_counts?.posts_without_md5))?;
            Some(HashCounts { unique_files, posts_without_md5 })
        })
    };
    sites.insert(
        0,
        PackInfo {
            booru: None,
            label: "Every booru".into(),
            posts: sites.iter().map(|p| p.posts).sum(),
            tags: sites.iter().map(|p| p.tags).sum(),
            media_counts,
            hash_counts,
            files: sites.iter().flat_map(|p| p.files.iter().cloned()).collect(),
            fill: Vec::new(),
        },
    );
    Manifest {
        format: FORMAT.into(),
        version: PACK_V2,
        exported,
        packs: sites,
    }
}

fn record_archive_presence(
    conn: &r2d2_sqlite::rusqlite::Connection, key: &str, sha: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, sha],
    )?;
    Ok(())
}

fn archive_key(name: &str) -> String {
    format!("booru_pack:{name}")
}

fn remember_submitted_archives(db: &crate::db::Db, archives: &[(String, String)]) -> Result<()> {
    let mut conn = db.conn()?;
    let tx = conn.write_transaction()?;
    for (name, sha) in archives {
        // Same per-archive marker as import: publication must match both the
        // immutable site-scoped name and hash. Never change the export receipt.
        record_archive_presence(&tx, &archive_key(name), sha)?;
    }
    tx.commit()?;
    Ok(())
}

const EXPORT_RECEIPT: &str = "booru_pack_last_export";

#[derive(Default, Serialize, Deserialize)]
struct ExportReceipt {
    exported: i64,
    hashes: HashSet<String>,
    #[serde(default)]
    booru: Option<String>,
    #[serde(default)]
    cleared_sites: HashSet<String>,
}

impl ExportReceipt {
    fn from_manifest(m: &Manifest, booru: Option<&str>) -> Self {
        Self {
            exported: m.exported,
            hashes: m
                .packs
                .iter()
                .filter(|p| p.booru.as_deref() == booru)
                .flat_map(|p| &p.files)
                .map(|f| f.sha256.clone())
                .collect(),
            booru: booru.map(str::to_owned),
            cleared_sites: HashSet::new(),
        }
    }

    fn load(conn: &r2d2_sqlite::rusqlite::Connection) -> Result<Option<Self>> {
        let json: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [EXPORT_RECEIPT],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json.as_deref().map(serde_json::from_str).transpose()?)
    }

    fn matches(&self, f: &PackFile) -> bool {
        self.hashes.contains(&f.sha256)
            && !self.cleared_sites.iter().any(|site| f.file.starts_with(&format!("v2-{site}-")))
    }
}

/// All effects are local and scoped to one exact board. Shared dictionaries,
/// library files, downloads, user blocks and other sites' rows are untouched.
fn clear_site_rows(tx: &r2d2_sqlite::rusqlite::Connection, site: &str) -> Result<usize> {
    for table in ["booru_checks", "booru_hash_checks", "booru_creator_posts",
        "booru_fill", "booru_catchup", "booru_gap_audit", "booru_gap_audit_queue",
        "booru_gap_audit_history", "booru_scan_windows", "booru_scan_manual_reviews", "booru_scan_posts"] {
        tx.execute(&format!("DELETE FROM {table} WHERE booru=?1"), [site])?;
    }
    // Preserve manually configured creator searches, but invalidate cached lists.
    tx.execute("UPDATE booru_creators SET indexed_at=NULL WHERE booru=?1", [site])?;
    tx.execute("DELETE FROM settings WHERE key=?1 OR key GLOB ?2",
        params![format!("{FOLLOW_PREFIX}{site}"), format!("booru_pack:v2-{site}-*.7z")])?;
    if let Some(mut receipt) = ExportReceipt::load(tx)? {
        receipt.cleared_sites.insert(site.to_owned());
        tx.execute("UPDATE settings SET value=?1 WHERE key=?2",
            params![serde_json::to_string(&receipt)?, EXPORT_RECEIPT])?;
    }
    // A matching publication must not promote a pre-deletion snapshot.
    tx.execute("DELETE FROM booru_contribution_tracking WHERE site=?1", [site])?;
    tx.execute("DELETE FROM booru_contribution_generations WHERE site=?1", [site])?;
    let removed = tx.execute("DELETE FROM booru_posts WHERE booru=?1", [site])?;
    // Live counts use the existing row-delete triggers. Discard only the
    // potentially stale fallback snapshot; never manufacture new totals.
    tx.execute("DELETE FROM settings WHERE key='booru_cache_stats_v1'", [])?;
    Ok(removed)
}

fn archive_is_present(
    file: &PackFile,
    installed_sha: Option<&str>,
    receipt: Option<&ExportReceipt>,
) -> bool {
    installed_sha == Some(file.sha256.as_str()) || receipt.is_some_and(|e| e.matches(file))
}

fn pending_pack_files_in<'a>(
    conn: &r2d2_sqlite::rusqlite::Connection, pack: &'a PackInfo,
) -> Result<Vec<&'a PackFile>> {
    let mut installed = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
    let receipt = ExportReceipt::load(conn)?;
    let mut pending = Vec::new();
    for f in &pack.files {
        if archive_is_present(f, None, receipt.as_ref()) {
            continue;
        }
        let sha: Option<String> = installed
            .query_row([archive_key(&f.file)], |r| r.get(0))
            .optional()?;
        if !archive_is_present(f, sha.as_deref(), None) {
            pending.push(f);
        }
    }
    Ok(pending)
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareStatus {
    /// The published manifest, when it could be read.
    pub manifest: Option<Manifest>,
    /// Published files (by name) imported or exported here, verified by hash.
    pub installed: Vec<String>,
    pub last_export: Option<i64>,
    pub last_export_booru: Option<String>,
    pub published_not_in_export: usize,
    pub export_not_published: usize,
    pub followed: Vec<String>,
    /// Cached exportable boards, found by indexed existence checks only.
    pub local_sites: Vec<String>,
    pub error: Option<String>,
}

/// Only one shared-cache import runs at a time, including automatic sync.
static PROGRESS: parking_lot::Mutex<Option<ShareProgress>> = parking_lot::Mutex::new(None);
static FOLLOW_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();
const FOLLOW_PREFIX: &str = "booru_pack_follow:";

#[derive(Clone, Serialize)]
pub struct ShareProgress {
    booru: Option<String>,
    phase: &'static str,
    done: u64,
    total: u64,
    file: String,
}

pub fn progress() -> Option<ShareProgress> {
    PROGRESS.lock().clone()
}

#[derive(Serialize)]
pub struct PeerImportReport {
    added: usize,
    imported: usize,
    skipped: usize,
    failures: Vec<PeerImportFailure>,
}

#[derive(Serialize)]
struct PeerImportFailure {
    file: String,
    error: String,
}

struct ImportJob;

impl ImportJob {
    fn try_start(booru: Option<String>) -> Option<Self> {
        let mut state = PROGRESS.lock();
        if state.is_some() {
            return None;
        }
        *state = Some(ShareProgress {
            booru,
            phase: "downloading",
            done: 0,
            total: 0,
            file: String::new(),
        });
        Some(Self)
    }

    fn report(&self, phase: &'static str, done: u64, total: u64, file: &str) {
        if let Some(progress) = PROGRESS.lock().as_mut() {
            progress.phase = phase;
            progress.done = done;
            progress.total = total;
            if progress.file != file {
                progress.file = file.to_owned();
            }
        }
    }
}

impl Drop for ImportJob {
    fn drop(&mut self) {
        *PROGRESS.lock() = None;
    }
}

fn followed(conn: &r2d2_sqlite::rusqlite::Connection) -> Result<Vec<String>> {
    let mut query = conn.prepare(
        "SELECT substr(key, ?1) FROM settings WHERE key GLOB 'booru_pack_follow:*' AND value = '1' ORDER BY key",
    )?;
    let sites = query
        .query_map([FOLLOW_PREFIX.len() as i64 + 1], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(sites)
}

fn available(core: &Core) -> bool {
    !core.http.network.is_paused()
        && !core
            .update_gate
            .draining
            .load(std::sync::atomic::Ordering::SeqCst)
}

pub fn spawn(core: Arc<Core>) {
    contribution_queue::spawn(core.clone());
    tauri::async_runtime::spawn(async move {
        use std::time::Duration;
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            if available(&core) {
                if let Err(e) = core.sync_followed_packs().await {
                    log::info!("shared booru cache sync: {e}");
                }
            }
            // Bounded retries also cover API errors and interrupted imports.
            if tokio::time::timeout(Duration::from_secs(60 * 30), FOLLOW_CHANGED.notified())
                .await
                .is_ok()
            {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    });
}

impl Core {
    /// Export the booru cache to `dir`: a pack per booru, one of every
    /// booru, and the manifest. Returns the manifest.
    pub fn export_booru_cache(
        &self,
        dir: &Path,
        contribution: Option<(&str, Manifest)>,
    ) -> Result<Manifest> {
        self.export_booru_cache_inner(dir, contribution, true)
    }

    fn export_booru_cache_inner(
        &self,
        dir: &Path,
        contribution: Option<(&str, Manifest)>,
        save_receipt: bool,
    ) -> Result<Manifest> {
        let _export = EXPORT
            .try_lock()
            .map_err(|_| Error::other("a booru cache export is already running"))?;
        let scope = contribution.as_ref().map(|(site, _)| (*site).to_owned());
        let selected = scope.as_deref();
        if let Some((site, m)) = &contribution {
            if m.version != PACK_V2 {
                return Err(Error::other("Contributions need a published V2 cache"));
            }
            if let Some(pack) = m.packs.iter().find(|p| p.booru.as_deref() == Some(*site)) {
                if !self.pending_pack_files(pack)?.is_empty() {
                    return Err(Error::other(format!("Import the latest published {} cache first so the contribution doesn't drop posts.", pack.label)));
                }
            }
        }
        let job = crate::activity::start("booru-export", "Exporting booru cache");
        job.detail("Checking cached sites and previous files");
        std::fs::create_dir_all(dir)?;
        let exported = now();
        let mut previous: HashMap<String, PackFile> = std::fs::read(dir.join(MANIFEST_V2))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Manifest>(&bytes).ok())
            .filter(|m| m.format == FORMAT && m.version == PACK_V2)
            .into_iter()
            .flat_map(|m| m.packs)
            .filter(|p| p.booru.is_some())
            .flat_map(|p| p.files)
            .filter_map(|f| Some((f.content.clone()?, f)))
            .collect();
        // Only the managed staging path may reuse remote archive references.
        // Local exports must write and verify every file in the chosen folder.
        let reuse_published = !save_receipt && contribution.is_some();
        if reuse_published {
            let (site, manifest) = contribution.as_ref().unwrap();
            previous.clear();
            let mut duplicate = HashSet::new();
            for file in contribution_files(manifest, site)?.into_values() {
                if let Some(content) = &file.content {
                    if previous.insert(content.clone(), file.clone()).is_some() {
                        duplicate.insert(content.clone());
                    }
                }
            }
            previous.retain(|digest, _| !duplicate.contains(digest));
        }

        let (keys, fill) = {
            let conn = self.db.export_connection()?;
            let keys = if reuse_published {
                // The managed export derives its total from retained ranges.
                vec![(selected.unwrap().to_owned(), 0)]
            } else {
                let mut sites =
                    conn.prepare("SELECT booru, COUNT(*) FROM booru_posts WHERE via_hydrus = 0 AND (?1 IS NULL OR booru = ?1) GROUP BY booru ORDER BY booru")?;
                let keys = sites
                    .query_map([selected], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?
                    .into_iter()
                    .filter(|(k, _)| Booru::parse(k).is_some_and(|b| b.def().group.is_none()))
                    .collect::<Vec<_>>();
                keys
            };
            // Take cursor metadata before the posts: do not claim pages added
            // after we read the rows for those sites.
            let mut cursors =
                conn.prepare("SELECT booru, search, cursor, done_at FROM booru_fill")?;
            let fill = cursors
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<std::result::Result<Vec<FillCursor>, _>>()?;
            (keys, fill)
        };

        let mut total: u64 = keys.iter().map(|(_, count)| count).sum();
        let mut done = 0;
        let mut packs = Vec::new();
        let mut hash_spool = selected.is_none().then(HashSpool::default);
        job.progress(0, total);
        for (i, (key, counted)) in keys.iter().enumerate() {
            let label = Booru::parse(key)
                .map(|b| b.label().to_string())
                .unwrap_or_else(|| key.clone());
            let read_label = format!("Sorting/reading {label} · site {}/{}", i + 1, keys.len());
            job.detail(&read_label);
            // The database may have to sort before it yields the first row.
            // An indeterminate bar is honest until then.
            job.progress(0, 0);
            if reuse_published {
                let published = contribution.as_ref().unwrap().1.packs.iter()
                    .find(|p| p.booru.as_deref() == Some(key.as_str()))
                    .ok_or_else(|| Error::other("Published site pack is missing"))?;
                let conn = self.db.export_connection()?;
                let pack = dirty::export(
                    &conn, dir, key, &label, published, &previous,
                    fill.iter().filter(|f| &f.0 == key).cloned().collect(),
                    |read, ranges| job.detail(format!("Checking {label} · {read} posts read · {ranges} ranges packed or reused")),
                )?;
                if pack.posts != 0 {
                    job.progress(pack.posts as u64, pack.posts as u64);
                    packs.push(pack);
                }
                continue;
            }
            let meta = PackMeta {
                format: FORMAT.into(), version: PACK_V2, booru: Some(key.clone()),
                exported: 0, fill: Vec::new(), urls: Vec::new(),
            };
            let mut files = Vec::new();
            let mut tags = 0;
            let mut media_counts = MediaCounts::default();
            let mut hashes = Vec::new();
            let mut site_read = 0u64;
            // Keep one stable ID-range chunk rather than all millions of tags
            // in memory. The WAL reader gives the whole site a consistent
            // snapshot; keep manual exports outside the foreground pool,
            // and drop the reader before computing final counts and manifest.
            {
                let conn = self.db.export_connection()?;
                let mut st = conn.prepare(
                    &format!("{EXPORT_ROWS} ORDER BY CAST(post_id AS INTEGER), post_id"),
                )?;
                let mapped = st.query_map([key], decode_export_row)?;
                let mut chunk: Vec<Row> = Vec::new();
                let mut flush = |chunk: &mut Vec<Row>| -> Result<()> {
                    if chunk.is_empty() { return Ok(()); }
                    job.detail(format!("Packing {label} · file {}", files.len() + 1));
                    let (n, chunk_files) = write_shards(
                        dir, key, &meta, chunk, &previous, MAX_SHARD_BYTES, reuse_published,
                    )?;
                    tags += n;
                    files.extend(chunk_files);
                    chunk.clear();
                    job.detail(&read_label);
                    Ok(())
                };
                for row in mapped {
                    let row = row?;
                    if chunk.len() >= SHARD_ID_SPAN as usize
                        || chunk.last().is_some_and(|prior| shard_bucket(&prior.id) != shard_bucket(&row.id)) {
                        flush(&mut chunk)?;
                    }
                    media_counts.record(&row.file_url);
                    let mut hash = [0; 16];
                    if hex::decode_to_slice(&row.md5, &mut hash).is_ok() {
                        hashes.push(hash);
                    }
                    chunk.push(row);
                    site_read += 1;
                    if site_read % 10_000 == 0 {
                        job.progress(done + site_read, total.max(done + site_read));
                    }
                }
                flush(&mut chunk)?;
            }
            total = total - counted + site_read;
            done += site_read;
            job.progress(done, total);
            if site_read != 0 {
                let posts_without_md5 = site_read - hashes.len() as u64;
                hashes.sort_unstable();
                hashes.dedup();
                let hash_counts = Some(HashCounts { unique_files: hashes.len() as u64, posts_without_md5 });
                if let Some(spool) = &mut hash_spool {
                    if let Err(e) = spool.add(dir, &hashes) {
                        log::warn!("Could not spool the published Booru hash total: {e}");
                        hash_spool = None;
                    }
                }
                packs.push(PackInfo {
                    booru: Some(key.clone()), label, posts: site_read as usize, tags,
                    media_counts: Some(media_counts), hash_counts, files,
                    fill: fill.iter().filter(|f| &f.0 == key).cloned().collect(),
                });
            }
        }
        job.detail("Writing the manifest");
        if let Some((site, published)) = contribution {
            let Some(updated) = packs.first() else {
                return Err(Error::other(
                    "There are no exportable cached posts for that booru",
                ));
            };
            if published
                .packs
                .iter()
                .find(|p| p.booru.as_deref() == Some(site))
                .is_some_and(|p| updated.posts < p.posts)
            {
                return Err(Error::other("This contribution has fewer posts than the published site; the manifest was not changed"));
            }
            packs.extend(
                published
                    .packs
                    .into_iter()
                    .filter(|p| p.booru.as_deref().is_some_and(|key| key != site)),
            );
        }
        let distinct = hash_spool.and_then(|spool| match spool.distinct() {
            Ok(total) => Some(total),
            Err(e) => { log::warn!("Could not finish the published Booru hash total: {e}"); None }
        });
        let manifest = compose_manifest(exported, packs, distinct);
        let temp = dir.join("manifest-v2.json.part");
        std::fs::write(&temp, serde_json::to_vec_pretty(&manifest)?)?;
        std::fs::rename(temp, dir.join(MANIFEST_V2))?;
        if save_receipt {
            self.db.set_setting(EXPORT_RECEIPT, &serde_json::to_string(&ExportReceipt::from_manifest(&manifest, selected))?)
                .map_err(|e| Error::other(format!("The cache files were exported, but The Argonaut could not save the export history: {e}")))?;
        }
        Ok(manifest)
    }

    /// Stage a one-site review proposal locally. No files are uploaded here.
    pub async fn prepare_booru_contribution(
        self: &Arc<Self>, site: String,
    ) -> Result<(Option<PreparedContribution>, u64)> {
        if site.is_empty() || site.len() > 32
            || !site.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            || !Booru::parse(&site).is_some_and(|b| b.key() == site && b.def().group.is_none())
        {
            return Err(Error::other("Choose a single real Booru site for a contribution."));
        }
        let (base, digest) = contribution_base(&self.http).await?;
        contribution_files(&base.manifest, &site)?;
        let pack = base.manifest.packs.iter().find(|p| p.booru.as_deref() == Some(site.as_str()))
            .ok_or_else(|| Error::other("This site doesn't have a published pack yet. Export its cache locally instead."))?;
        if !self.pending_pack_files(pack)?.is_empty() {
            let job = ImportJob::try_start(Some(site.clone()))
                .ok_or_else(|| Error::other("A shared cache import is already running. Try again when it finishes."))?;
            self.import_published_pack(&base, Some(&site), pack, &job, false).await?;
            if !self.pending_pack_files(pack)?.is_empty() {
                return Err(Error::other("The published site cache did not fully sync. No contribution prepared."));
            }
        }
        let core = self.clone();
        let expected = site_digest(&base.manifest, &site)?;
        let site_for_confirmation = site.clone();
        let staged = tauri::async_runtime::spawn_blocking(move || {
            let _work = core.update_gate.begin_work().ok_or_else(|| Error::other("an update is waiting"))?;
            let draft = tempfile::Builder::new().prefix("argonaut-contribution-").tempdir_in(&core.dirs.data)?;
            let scratch = tempfile::tempdir_in(draft.path())?;
            let exported = core.export_booru_cache_inner(
                scratch.path(), Some((&site, base.manifest.clone())), false,
            )?;
            let posts = exported.packs.iter().find(|p| p.booru.as_deref() == Some(site.as_str()))
                .ok_or_else(|| Error::other("Prepared site is missing from the manifest"))?.posts as u64;
            let Some(proposal) = proposal_for(&base.manifest, &exported, &site, digest)? else {
                return Ok((None, posts));
            };
            let files = contribution_files(&exported, &site)?;
            let folder = draft.path().join("submissions").join(&site);
            std::fs::create_dir_all(&folder)?;
            for name in &proposal.archives {
                let source = scratch.path().join(name);
                let target = folder.join(name);
                std::fs::rename(source, &target)?;
                let file = files[name.as_str()];
                if std::fs::metadata(&target)?.len() != file.bytes || sha256_file(&target)? != file.sha256 {
                    return Err(Error::other("A staged cache archive failed verification."));
                }
            }
            let raw = serde_json::to_vec_pretty(&proposal)?;
            std::fs::write(folder.join("proposal.json"), &raw)?;
            let id = draft.path().file_name().and_then(|name| name.to_str())
                .ok_or_else(|| Error::other("Could not name the prepared contribution."))?.to_owned();
            let ticket = PreparedTicket { id, dir: std::fs::canonicalize(folder)?, proposal: raw, draft };
            Ok::<_, Error>((Some((proposal, ticket)), posts))
        }).await.map_err(|e| Error::other(e.to_string()))??;
        let (published, _) = contribution_base(&self.http).await?;
        if site_digest(&published.manifest, &site_for_confirmation)? != expected {
            return Err(Error::other("The published cache changed during export. Try again to sync and prepare from the latest version."));
        }
        let (staged, posts) = staged;
        let Some((proposal, ticket)) = staged else {
            let site = site_for_confirmation;
            let core = self.clone();
            tauri::async_runtime::spawn_blocking(move || dirty::confirm(&core.db, &site, &published.manifest))
                .await.map_err(|e| Error::other(e.to_string()))??;
            return Ok((None, posts));
        };
        let mut tickets = PREPARED_TICKETS.lock().unwrap();
        if tickets.iter().any(|old| old.id == ticket.id) {
            return Err(Error::other("Could not register the prepared contribution. Try again."));
        }
        if tickets.len() >= 128 {
            let _ = tickets.pop_front();
        }
        let prepared_id = ticket.id.clone();
        tickets.push_back(Arc::new(ticket));
        Ok((Some(PreparedContribution {
            prepared_id,
            archive_count: proposal.archives.len(),
            replacement_count: proposal.replace.len(),
            posts,
        }), posts))
    }

    /// Only upload an exact app-generated bundle for the current process.
    pub(crate) async fn submit_prepared_booru_contribution(
        self: &Arc<Self>, prepared_id: String,
    ) -> Result<String> {
        let _submit = SUBMITTING.try_lock()
            .map_err(|_| Error::other("Another cache contribution is already being submitted."))?;
        let ticket = PREPARED_TICKETS.lock().unwrap().iter()
            .find(|entry| entry.id == prepared_id).cloned()
            .ok_or_else(|| Error::other("This prepared contribution is no longer registered. Prepare it again."))?;
        let _work = self.update_gate.begin_work()
            .ok_or_else(|| Error::other("An update is waiting. Try again after it finishes."))?;
        let mut lease = self.http.network.enter()?;
        let core = self.clone();
        let token = lease.run(tauri::async_runtime::spawn_blocking(move || contribution_token(&core.db)))
            .await?
            .map_err(|_| Error::other("Could not read the cache submission credential."))??
            .ok_or_else(|| Error::other("Add the Argonaut-Cache submission token in Settings → Shared Cache."))?;
        let contribution_upload::SubmittedContribution { url, archives } = lease
            .run(contribution_upload::submit(&ticket.dir, &token, &ticket.proposal, self.http.builder()?)).await??;
        let core = self.clone();
        let saved = tauri::async_runtime::spawn_blocking(move || {
            // A verified draft is not publication. Its files only count as
            // present if they later appear in the published manifest.
            let receipt = remember_submitted_archives(&core.db, &archives);
            // GitHub already has the draft. Clean owned staging even if the
            // local receipt failed; the safe fallback is an ordinary sync.
            PREPARED_TICKETS.lock().unwrap().retain(|entry| entry.id != prepared_id);
            close_prepared_draft(ticket);
            receipt
        }).await;
        match saved {
            Ok(Ok(())) => (),
            Ok(Err(e)) => log::warn!("Draft opened, but cache archive receipts could not be saved: {e}"),
            Err(e) => log::warn!("Draft opened, but cache archive receipt task failed: {e}"),
        }
        // Still return the confirmed draft link if saving the receipt failed.
        Ok(url)
    }

    /// Add a pack file's posts to the cache; returns the posts added.
    pub fn import_booru_pack(&self, path: &Path) -> Result<usize> {
        Ok(import_pack(&self.db, path, None)?.added)
    }

    /// Import metadata from user-selected local V2 archives, without going online.
    pub fn import_peer_booru_packs(&self, paths: Vec<String>) -> Result<PeerImportReport> {
        if !(1..=512).contains(&paths.len()) {
            return Err(Error::other("select between 1 and 512 archives"));
        }
        let job = ImportJob::try_start(None)
            .ok_or_else(|| Error::other("a shared booru cache import is already running"))?;
        let mut report = PeerImportReport {
            added: 0,
            imported: 0,
            skipped: 0,
            failures: Vec::new(),
        };
        let total = paths.len();
        for (index, path) in paths.into_iter().enumerate() {
            let Some(_work) = self.update_gate.begin_work() else {
                report.skipped = total - index;
                break;
            };
            let path = Path::new(&path);
            let file = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("cache archive");
            job.report("local", index as u64, total as u64, file);
            let result = peer::read(path)
                .and_then(|pack| import_rows(&self.db, pack.meta.clone(), pack.rows()?, None));
            match result {
                Ok(imported) => {
                    report.added += imported.added;
                    report.imported += 1;
                }
                Err(error) => report.failures.push(PeerImportFailure {
                    file: file.to_owned(),
                    error: error.to_string(),
                }),
            }
        }
        Ok(report)
    }

    /// The published manifest, what's imported here, and the local cache.
    pub async fn booru_share_status(self: &Arc<Self>) -> Result<ShareStatus> {
        let mut out = ShareStatus::default();
        match self.fetch_manifest().await {
            Ok(m) => out.manifest = Some(m),
            Err(e) => out.error = Some(e.to_string()),
        }
        let core = self.clone();
        // Keep local status cheap: counts use the separate saved snapshot.
        tauri::async_runtime::spawn_blocking(move || {
            let conn = core.db.conn()?;
            out.followed = followed(&conn)?;
            let mut has_posts = conn.prepare("SELECT EXISTS(SELECT 1 FROM booru_posts WHERE booru=?1)")?;
            for b in Booru::all().iter().copied().filter(|b| b.def().group.is_none()) {
                if has_posts.query_row([b.key()], |r| r.get::<_, bool>(0))? {
                    out.local_sites.push(b.key().to_owned());
                }
            }
            let receipt = ExportReceipt::load(&conn)?;
            out.last_export = receipt.as_ref().map(|e| e.exported);
            out.last_export_booru = receipt.as_ref().and_then(|e| e.booru.clone());
            if let Some(m) = &out.manifest {
                if let Some(e) = &receipt {
                    let published: HashSet<_> = m
                        .packs
                        .iter()
                        .filter(|p| p.booru == e.booru)
                        .flat_map(|p| &p.files)
                        .map(|f| &f.sha256)
                        .collect();
                    out.published_not_in_export =
                        published.iter().filter(|h| !e.hashes.contains(**h)).count();
                    out.export_not_published =
                        e.hashes.iter().filter(|h| !published.contains(h)).count();
                }
                let mut installed = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
                let mut seen = HashSet::new();
                for f in m
                    .packs
                    .iter()
                    .flat_map(|p| &p.files)
                    .filter(|f| seen.insert(&f.file))
                {
                    let sha: Option<String> = installed
                        .query_row([archive_key(&f.file)], |r| r.get(0))
                        .optional()?;
                    if archive_is_present(f, sha.as_deref(), receipt.as_ref()) {
                        out.installed.push(f.file.clone());
                    }
                }
            }
            Ok(out)
        })
        .await
        .map_err(|e| Error::other(e.to_string()))?
    }

    pub(crate) async fn clean_export_archives(
        self: &Arc<Self>,
        dir: String,
        approved: Option<Vec<String>>,
    ) -> Result<ArchiveCleanup> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static CHECK: AtomicU64 = AtomicU64::new(0);
        let check = CHECK.fetch_add(1, Ordering::Relaxed);
        // This is a distinct check before deleting files from a user-selected
        // export folder, not a sync fallback. Older clients can still reference
        // files on the legacy feed that do not exist in the new repository.
        const LEGACY_CLEANUP_FEED: &str =
            "https://raw.githubusercontent.com/CuddleBear92/StashDDL/main/booru-cache/";
        let suffix = format!("?cleanup={}-{}-{check}", now(), std::process::id());
        let mut published = Vec::new();
        for (base, name) in [(CACHE_FEED, "Argonaut-Cache"), (LEGACY_CLEANUP_FEED, "legacy Argonaut")] {
            let manifest = read_manifest(&self.http, format!("{base}{MANIFEST_V2}{suffix}"), PACK_V2)
                .await
                .map_err(|e| Error::other(format!("Could not verify the {name} manifest: {e}. No archives removed.")))?
                .ok_or_else(|| Error::other(format!("The {name} manifest isn't publicly available. No archives removed.")))?;
            published.push(manifest);
        }
        let core = self.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let _work = core
                .update_gate
                .begin_work()
                .ok_or_else(|| Error::other("an update is waiting"))?;
            let _export = EXPORT
                .try_lock()
                .map_err(|_| Error::other("a Booru cache export or cleanup is already running"))?;
            cleanup::run(Path::new(&dir), &published, approved)
        })
        .await
        .map_err(|e| Error::other(e.to_string()))?
    }

    pub(crate) async fn fetch_manifest(&self) -> Result<Manifest> {
        Ok(fetch_published_manifest(&self.http, CACHE_FEED).await?.manifest)
    }

    pub fn set_booru_pack_followed(&self, booru: &str, yes: bool) -> Result<()> {
        if Booru::parse(booru).is_none() {
            return Err(Error::other("unknown booru"));
        }
        self.db.set_setting(
            &format!("{FOLLOW_PREFIX}{booru}"),
            if yes { "1" } else { "0" },
        )?;
        if yes {
            FOLLOW_CHANGED.notify_one();
        }
        Ok(())
    }

    async fn sync_followed_packs(self: &Arc<Self>) -> Result<()> {
        let sites = {
            let conn = self.db.conn()?;
            followed(&conn)?
        };
        if sites.is_empty() || progress().is_some() {
            return Ok(());
        }
        let published = fetch_published_manifest(&self.http, CACHE_FEED).await?;
        let m = &published.manifest;
        for site in sites {
            if !available(self) {
                break;
            }
            if self
                .db
                .get_setting(&format!("{FOLLOW_PREFIX}{site}"))?
                .as_deref()
                != Some("1")
            {
                continue;
            }
            let Some(pack) = m.packs.iter().find(|p| p.booru.as_ref() == Some(&site)) else {
                continue;
            };
            let Some(job) = ImportJob::try_start(Some(site.clone())) else {
                break;
            };
            if self.db.get_setting(&format!("{FOLLOW_PREFIX}{site}"))?.as_deref() != Some("1") {
                continue;
            }
            if let Err(e) = self
                .import_published_pack(&published, Some(&site), pack, &job, true)
                .await
            {
                log::info!("shared booru cache sync {site}: {e}");
            }
        }
        Ok(())
    }

    fn pending_pack_files<'a>(&self, pack: &'a PackInfo) -> Result<Vec<&'a PackFile>> {
        let conn = self.db.conn()?;
        pending_pack_files_in(&conn, pack)
    }

    /// Download and import a published pack (by its booru key, or none for
    /// every booru), skipping files already imported or exported. Returns posts added.
    pub async fn download_booru_pack(self: &Arc<Self>, booru: Option<String>) -> Result<usize> {
        let job = ImportJob::try_start(booru.clone())
            .ok_or_else(|| Error::other("a shared booru cache import is already running"))?;
        let published = fetch_published_manifest(&self.http, CACHE_FEED).await?;
        let pack = published
            .manifest
            .packs
            .iter()
            .find(|p| p.booru == booru)
            .ok_or_else(|| Error::other("that pack isn't published"))?;
        self.import_published_pack(&published, booru.as_deref(), pack, &job, false)
            .await
    }

    async fn import_published_pack(
        self: &Arc<Self>,
        published: &PublishedManifest<'_>,
        booru: Option<&str>,
        pack: &PackInfo,
        job: &ImportJob,
        automatic: bool,
    ) -> Result<usize> {
        let pending = self.pending_pack_files(pack)?;
        let total = pending.iter().fold(0u64, |n, f| n.saturating_add(f.bytes));
        let mut done = 0u64;
        let mut added = 0;
        let mut complete = true;
        for f in pending {
            if !available(self) {
                return Err(Error::other(
                    "shared cache import interrupted by network pause or update",
                ));
            }
            if automatic
                && self
                    .db
                    .get_setting(&format!("{FOLLOW_PREFIX}{}", booru.unwrap_or_default()))?
                    .as_deref()
                    != Some("1")
            {
                return Ok(added);
            }
            let key = archive_key(&f.file);
            let req = self.http.client().get(published.archive_url(&f.file)?);
            job.report("downloading", done, total, &f.file);
            let response = self.http.send(req).await?.error_for_status()?;
            let bytes = response
                .bytes_with_progress(f.bytes, |n| {
                    job.report("downloading", done.saturating_add(n), total, &f.file);
                })
                .await?;
            if !available(self) {
                return Err(Error::other(
                    "shared cache import interrupted by network pause or update",
                ));
            }
            done = done.saturating_add(f.bytes);
            job.report("importing", done, total, &f.file);
            let file = f.clone();
            let core = self.clone();
            let imported = tauri::async_runtime::spawn_blocking(move || -> Result<ImportResult> {
                let _work = core.update_gate.begin_work().ok_or_else(|| Error::other("an update is waiting"))?;
                let download = stage_pack(&core.dirs.data, &bytes)?;
                if sha256_file(download.path())? != file.sha256 {
                    return Err(Error::other(format!(
                        "{} didn't download whole (hash differs)",
                        file.file
                    )));
                }
                let imported = import_pack(&core.db, download.path(), Some((&key, &file.sha256)))?;
                if !imported.complete {
                    log::warn!("booru cache pack {}: kept supported posts, not marked installed because it includes an unknown Booru", file.file);
                } else {
                    log::info!("booru cache pack {}: {} posts", file.file, file.posts);
                }
                Ok(imported)
            })
            .await
            .map_err(|e| Error::other(e.to_string()))??;
            added += imported.added;
            complete &= imported.complete;
        }
        // A v2 range alone says nothing about how much of the site the
        // importer has. Only apply cursors after every requested file is here.
        if complete {
            self.apply_pack_cursors(&published.manifest, booru).await?;
        }
        Ok(added)
    }

    async fn apply_pack_cursors(self: &Arc<Self>, m: &Manifest, booru: Option<&str>) -> Result<()> {
        if m.version != PACK_V2 || !available(self) {
            return Ok(());
        }
        let fill: Vec<_> = m
            .packs
            .iter()
            .filter(|p| p.booru.is_some() && (booru.is_none() || p.booru.as_deref() == booru))
            .flat_map(|p| p.fill.iter().cloned())
            .collect();
        if fill.is_empty() {
            return Ok(());
        }
        let core = self.clone();
        tauri::async_runtime::spawn_blocking(move || -> Result<()> {
            let conn = core.db.conn()?;
            let _work = core
                .update_gate
                .begin_work()
                .ok_or_else(|| Error::other("an update is waiting"))?;
            import_fill(&conn, &fill)
        })
        .await
        .map_err(|e| Error::other(e.to_string()))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_counts_deduplicate_full_exports_but_do_not_guess_mixed_totals() {
        let dir = tempfile::tempdir().unwrap();
        let mut spool = HashSpool::default();
        spool.add(dir.path(), &[[0;16],[1;16]]).unwrap();
        spool.add(dir.path(), &[[1;16],[2;16]]).unwrap();
        let distinct = spool.distinct().unwrap();
        assert_eq!(distinct,3);
        let pack = |name: &str| PackInfo {
            booru: Some(name.into()), label: name.into(), posts: 3, tags: 0,
            media_counts: None, hash_counts: Some(HashCounts { unique_files:2, posts_without_md5:1 }),
            files: Vec::new(), fill: Vec::new(),
        };
        let a = pack("a");
        let b = pack("b");
        let full = compose_manifest(1, vec![a.clone(),b.clone()], Some(distinct));
        assert_eq!(full.packs[0].hash_counts, Some(HashCounts { unique_files:3, posts_without_md5:2 }));
        let mixed = compose_manifest(2, vec![a.clone(),b], None);
        assert_eq!(mixed.packs[0].hash_counts,None);
        assert_eq!(mixed.packs[1].hash_counts,a.hash_counts);
        let raw = r#"{"booru":"legacy","label":"Legacy","posts":2,"tags":0,"files":[]}"#;
        let previous: PackInfo = serde_json::from_str(raw).unwrap();
        assert_eq!(previous.hash_counts,None);
        let mixed = compose_manifest(2, vec![a,previous], None);
        assert_eq!(mixed.packs[0].hash_counts,None);
    }

    // Exercise the real HTTP client on loopback, with a configured token that
    // must never be attached to the public feed request.
    async fn fixture_feed(
        status: &str, body: &str,
    ) -> Result<String> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let http = crate::http::Http::new(crate::db::Db::open(&dir.path().join("cache.db")).unwrap()).unwrap();
        http.set_github_fixture_token(Some("github_pat_FIXTURE")).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let primary = format!("{root}/primary/");
        let server = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Make an unexpected second request fail, even after a 404.
            drop(listener);
            let mut reader = tokio::io::BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("GET /primary/manifest-v2.json "), "{line}");
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                assert!(!line.to_ascii_lowercase().starts_with("authorization:"));
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        };
        let (_, selected) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(server, fetch_published_manifest(&http, &primary))
        }).await.expect("cache feed fixture timed out");
        let selected = selected?;
        assert!(selected.archive_url("../unsafe.7z").is_err());
        let archive = selected.archive_url("pack.7z")?;
        Ok(archive.strip_prefix(root.as_str()).unwrap().into())
    }

    #[tokio::test]
    async fn sync_uses_only_the_public_cache_feed_and_keeps_archive_origin() {
        const V2: &str = r#"{"format":"stashddl-booru-cache","version":2,"exported":1,"packs":[]}"#;
        const V1: &str = r#"{"format":"stashddl-booru-cache","version":1,"exported":1,"packs":[]}"#;
        assert_eq!(fixture_feed("200 OK", V2).await.unwrap(), "/primary/pack.7z");
        assert!(matches!(
            fixture_feed("404 Not Found", "").await,
            Err(Error::Other(message)) if message.contains("not available in Argonaut-Cache")
        ));
        assert!(matches!(
            fixture_feed("200 OK", V1).await,
            Err(Error::Other(message)) if message.contains("format")
        ));
        assert!(matches!(
            fixture_feed("429 Too Many Requests", "").await,
            Err(Error::Http(error)) if error.status() == Some(reqwest::StatusCode::TOO_MANY_REQUESTS)
        ));
        assert!(matches!(
            fixture_feed("200 OK", "not json").await,
            Err(Error::Http(error)) if error.is_decode()
        ));
    }

    #[test]
    fn submission_tokens_are_distinct_fine_grained_credentials() {
        assert!(valid_submission_token("github_pat_Fixture0123456789_update"));
        assert!(!valid_submission_token("ghp_Fixture0123456789_no"));
        assert!(!valid_submission_token("github_pat_Fixture0123456789\nno"));
        assert!(!valid_submission_token("github_pat_short"));
    }

    fn proposal_manifest(hashes: &[char]) -> Manifest {
        compose_manifest(1, vec![PackInfo {
            booru: Some("danbooru".into()), label: "Danbooru".into(),
            posts: hashes.len(), tags: 0, media_counts: None, hash_counts: None,
            files: hashes.iter().map(|c| {
                let sha256 = c.to_string().repeat(64);
                PackFile { file: format!("v2-danbooru-{sha256}.7z"), bytes: 1, sha256, posts: 1, content: None }
            }).collect(),
            fill: Vec::new(),
        }], None)
    }

    #[test]
    fn closing_a_submitted_draft_leaves_other_staging_and_manual_exports_alone() {
        let data = tempfile::tempdir().unwrap();
        let manual_export = data.path().join("manual-export.7z");
        std::fs::write(&manual_export, b"keep this").unwrap();
        let other_draft = tempfile::tempdir_in(data.path()).unwrap();

        let draft = tempfile::Builder::new().prefix("argonaut-contribution-").tempdir_in(data.path()).unwrap();
        let root = draft.path().to_path_buf();
        let dir = root.join("submissions").join("danbooru");
        std::fs::create_dir_all(&dir).unwrap();
        let staged_archive = dir.join("cache.7z");
        std::fs::write(&staged_archive, b"temporary").unwrap();

        let ticket = Arc::new(PreparedTicket { id: "draft".into(), dir, proposal: Vec::new(), draft });
        drop(ticket.clone()); // failed submit releases its handle but leaves the registered ticket
        assert!(staged_archive.is_file());
        close_prepared_draft(ticket);
        assert!(!root.exists());
        assert!(other_draft.path().is_dir());
        assert_eq!(std::fs::read(&manual_export).unwrap(), b"keep this");
    }

    #[test]
    fn contribution_allows_large_sites_but_bounds_each_archive() {
        let mut manifest = proposal_manifest(&['0','1','2','3','4','5','6','7','8','9','a','b','c']);
        let pack = manifest.packs.iter_mut().find(|p| p.booru.as_deref() == Some("danbooru")).unwrap();
        for file in &mut pack.files {
            file.posts = SHARD_ID_SPAN as usize;
        }
        pack.posts = pack.files.len() * SHARD_ID_SPAN as usize;
        assert_eq!(contribution_files(&manifest, "danbooru").unwrap().len(), 13);
        let pack = manifest.packs.iter_mut().find(|p| p.booru.as_deref() == Some("danbooru")).unwrap();
        pack.files[0].posts += 1;
        pack.posts += 1;
        assert!(contribution_files(&manifest, "danbooru").is_err());
    }

    #[test]
    fn contribution_lists_changed_archives_and_writes_exact_public_contract() {
        let base = proposal_manifest(&['a', 'b']);
        let next = proposal_manifest(&['b', 'c']);
        let digest = "0".repeat(64);
        let proposal = proposal_for(&base, &next, "danbooru", digest.clone()).unwrap().unwrap();
        let actual = serde_json::to_value(proposal).unwrap();
        assert_eq!(actual, serde_json::json!({
            "site": "danbooru",
            "baseManifestSha256": digest,
            "baseSiteSha256": "eda485ea46be55f12bc6d2947bf8c0ca49913e2894dd029c9ae67789fe9f9f02",
            "replace": [format!("v2-danbooru-{}.7z", "a".repeat(64))],
            "archives": [format!("v2-danbooru-{}.7z", "c".repeat(64))],
        }));
        // A derived-statistics refresh or another site changes the global
        // manifest but does not invalidate this exact site's archive set.
        let mut unrelated = base.clone();
        unrelated.exported += 1;
        unrelated.packs[0].files.reverse();
        assert_eq!(site_digest(&base, "danbooru").unwrap(), site_digest(&unrelated, "danbooru").unwrap());
        assert_ne!(site_digest(&base, "danbooru").unwrap(), site_digest(&next, "danbooru").unwrap());
        assert!(proposal_for(&base, &base, "danbooru", String::new()).unwrap().is_none());
        assert!(proposal_for(&base, &proposal_manifest(&['b']), "danbooru", String::new()).is_err());
        assert!(proposal_for(&base, &proposal_manifest(&['b', 'b']), "danbooru", String::new()).is_err());

        let mut base = proposal_manifest(&['a']);
        let mut repacked = proposal_manifest(&['b']);
        base.packs.iter_mut().for_each(|p| p.files[0].content = Some("f".repeat(64)));
        repacked.packs.iter_mut().for_each(|p| p.files[0].content = Some("f".repeat(64)));
        assert!(proposal_for(&base, &repacked, "danbooru", String::new()).unwrap().is_none());
    }

    #[test]
    fn clearing_one_site_preserves_shared_hashes_library_and_other_receipts() {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&root.path().join("cache.db")).unwrap();
        let mut c = db.conn().unwrap();
        let md5 = "a".repeat(32);
        let hash = "b".repeat(64);
        for (site, id) in [("danbooru", "1"), ("e621", "2"), ("borg-allgirl", "3")] {
            c.execute("INSERT INTO booru_posts(booru,post_id,md5,url,fetched_at,sha256) VALUES (?1,?2,?3,'fixture',1,?4)", params![site,id,md5,hash]).unwrap();
            c.execute("INSERT INTO booru_checks(md5,booru,checked_at,post_id) VALUES (?1,?2,1,?3)", params![md5,site,id]).unwrap();
            c.execute("INSERT INTO booru_fill(booru,search,updated_at) VALUES (?1,'',1)", [site]).unwrap();
        }
        c.execute("INSERT INTO library_files(site,service,creator_id,post_id,url,dest,name,sha256,md5,completed_at) VALUES ('booru','fixture','1','1','url','keep','keep',?1,?2,1)", params![hash,md5]).unwrap();
        c.execute("INSERT INTO booru_blocked(booru,post_id,blocked_at,md5) VALUES ('danbooru','1',1,?1)", [&md5]).unwrap();
        let mut published = proposal_manifest(&['a']).packs.remove(1);
        let file = published.files[0].clone();
        let mut other = file.clone();
        other.file = format!("v2-e621-{}.7z", file.sha256);
        record_archive_presence(&c, &archive_key(&file.file), &file.sha256).unwrap();
        record_archive_presence(&c, &archive_key(&other.file), &other.sha256).unwrap();
        let mut receipt = ExportReceipt::from_manifest(&proposal_manifest(&['a']), None);
        receipt.hashes.insert(other.sha256.clone());
        c.execute("INSERT INTO settings(key,value) VALUES (?1,?2)", params![EXPORT_RECEIPT,serde_json::to_string(&receipt).unwrap()]).unwrap();
        c.execute("INSERT INTO settings(key,value) VALUES ('booru_pack_follow:danbooru','1'),('booru_pack_follow:e621','1')", []).unwrap();

        {
            let tx = c.write_transaction().unwrap();
            assert_eq!(clear_site_rows(&tx, "danbooru").unwrap(), 1);
            tx.commit().unwrap();
        }
        assert_eq!(c.query_row("SELECT COUNT(*) FROM booru_posts WHERE md5=?1", [&md5], |r| r.get::<_,i64>(0)).unwrap(), 2);
        assert_eq!(c.query_row("SELECT COUNT(*) FROM library_files WHERE sha256=?1", [&hash], |r| r.get::<_,i64>(0)).unwrap(), 1);
        assert_eq!(c.query_row("SELECT COUNT(*) FROM booru_blocked", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
        assert_eq!(c.query_row("SELECT COUNT(*) FROM booru_checks", [], |r| r.get::<_,i64>(0)).unwrap(), 2);
        assert_eq!(c.query_row("SELECT COUNT(*) FROM booru_fill", [], |r| r.get::<_,i64>(0)).unwrap(), 2);
        assert_eq!(followed(&c).unwrap(), ["e621"]);
        assert_eq!(pending_pack_files_in(&c, &published).unwrap().len(), 1);
        published.files = vec![other];
        assert!(pending_pack_files_in(&c, &published).unwrap().is_empty());
        {
            let tx = c.write_transaction().unwrap();
            assert_eq!(clear_site_rows(&tx, "borg-allgirl").unwrap(), 1);
            tx.commit().unwrap();
        }
        assert_eq!(c.query_row("SELECT booru FROM booru_posts", [], |r| r.get::<_,String>(0)).unwrap(), "e621");
    }

    #[test]
    fn submitted_archive_receipts_skip_only_exact_published_archives() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("cache.db");
        let db = crate::db::Db::open(&path).unwrap();
        let manual = serde_json::to_string(&ExportReceipt::from_manifest(&proposal_manifest(&['e']), None)).unwrap();
        db.set_setting(EXPORT_RECEIPT, &manual).unwrap();

        let mut published = proposal_manifest(&['a', 'b']).packs.remove(1);
        let ours = published.files[0].clone();
        // Without a confirmed submission there is no receipt to skip downloads.
        assert_eq!(pending_pack_files_in(&db.conn().unwrap(), &published).unwrap().len(), 2);
        remember_submitted_archives(&db, &[(ours.file.clone(), ours.sha256.clone())]).unwrap();
        drop(db);
        let db = crate::db::Db::open(&path).unwrap();
        assert_eq!(db.get_setting(EXPORT_RECEIPT).unwrap().as_deref(), Some(manual.as_str()));
        assert_eq!(db.get_setting(&archive_key(&ours.file)).unwrap().as_deref(), Some(ours.sha256.as_str()));
        let pending = pending_pack_files_in(&db.conn().unwrap(), &published).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].file, published.files[1].file);

        // A same-named archive with a differing hash, or a different site with
        // the same hash, must still download; no site-wide marker is inferred.
        published.files[0].sha256 = "f".repeat(64);
        assert_eq!(pending_pack_files_in(&db.conn().unwrap(), &published).unwrap().len(), 2);
        let mut other = proposal_manifest(&['a']).packs.remove(1);
        other.booru = Some("e621".into());
        other.files[0].file = format!("v2-e621-{}.7z", ours.sha256);
        assert_eq!(pending_pack_files_in(&db.conn().unwrap(), &other).unwrap().len(), 1);
        let fresh = crate::db::Db::open(&root.path().join("fresh.db")).unwrap();
        assert!(fresh.get_setting(&archive_key(&ours.file)).unwrap().is_none());
    }

    #[test]
    fn export_receipt_matches_content_not_name_version_time_or_count() {
        let file = PackFile {
            file: "one.7z".into(),
            bytes: 123,
            posts: 7,
            sha256: "same".into(),
            content: None,
        };
        let mut m = Manifest {
            format: FORMAT.into(),
            version: PACK_V2,
            exported: 123,
            packs: Vec::new(),
        };
        let pack = PackInfo {
            booru: Some("danbooru".into()),
            label: "Danbooru".into(),
            posts: 7,
            tags: 0,
            media_counts: None,
            hash_counts: None,
            files: vec![file.clone()],
            fill: Vec::new(),
        };
        m = compose_manifest(m.exported, vec![pack.clone(), pack], None);
        let conn = r2d2_sqlite::rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .unwrap();
        assert!(ExportReceipt::load(&conn).unwrap().is_none());
        conn.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            params![
                EXPORT_RECEIPT,
                serde_json::to_string(&ExportReceipt::from_manifest(&m, None)).unwrap()
            ],
        )
        .unwrap();
        let receipt = ExportReceipt::load(&conn).unwrap().unwrap();
        assert_eq!(receipt.hashes.len(), 1);
        assert_eq!(receipt.exported, 123);
        assert!(archive_is_present(&file, Some("same"), None));
        assert!(!archive_is_present(&file, Some("different"), None));
        assert!(!archive_is_present(&file, None, None));
        assert!(archive_is_present(&file, Some("different"), Some(&receipt)));
        assert!(receipt.matches(&PackFile {
            file: "renamed.7z".into(),
            ..file.clone()
        }));
        assert!(!receipt.matches(&PackFile {
            sha256: "different".into(),
            ..file
        }));
    }

    #[test]
    fn progress_excludes_a_second_import_and_clears_on_exit() {
        let job = ImportJob::try_start(Some("danbooru".into())).unwrap();
        assert!(ImportJob::try_start(None).is_none());
        job.report("downloading", 40, 100, "part.7z");
        let state = progress().unwrap();
        assert_eq!(
            (state.booru.as_deref(), state.phase, state.done, state.total),
            (Some("danbooru"), "downloading", 40, 100)
        );
        drop(job);
        assert!(progress().is_none());
    }

    #[test]
    fn followed_sites_are_opt_in_and_independent() {
        let conn = r2d2_sqlite::rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT);")
            .unwrap();
        assert!(followed(&conn).unwrap().is_empty());
        conn.execute_batch(
            "INSERT INTO settings VALUES
            ('booru_pack_follow:danbooru', '1'),
            ('booru_pack_follow:e621', '0'),
            ('booru_pack:file.7z', '1');",
        )
        .unwrap();
        assert_eq!(followed(&conn).unwrap(), ["danbooru"]);
    }

    const MD5: &str = "abcd0000000011111111222222223333";

    fn meta(version: u32) -> PackMeta {
        PackMeta {
            format: FORMAT.into(),
            version,
            booru: Some("danbooru".into()),
            exported: 0,
            fill: Vec::new(),
            urls: Vec::new(),
        }
    }

    #[test]
    fn peer_pack_adds_metadata_without_links_cursors_or_install_markers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peer.7z");
        let mut pack = meta(PACK_V2);
        pack.exported = 123;
        pack.fill
            .push(("danbooru".into(), String::new(), None, Some(123)));
        let rows = [
            row(
                "10",
                format!("https://cdn.donmai.us/original/ab/cd/{MD5}.jpg"),
            ),
            row(
                "11",
                format!("https://cdn.donmai.us/original/ab/cd/{MD5}.jpg"),
            ),
        ];
        write_archive(&path, encode_pack(&pack, &rows).unwrap().1).unwrap();
        let db = crate::db::Db::open(&dir.path().join("source.db")).unwrap();
        db.conn().unwrap().execute(
            "INSERT INTO booru_posts(booru,post_id,url,file_url,tags,fetched_at) VALUES ('danbooru','10','https://example.test/post/10','https://example.test/local','[\"local\"]',1)", [],
        ).unwrap();
        let pack = peer::read(&path).unwrap();
        assert!(pack
            .rows()
            .unwrap()
            .all(|row| row.unwrap().file_url.is_empty()));
        assert!(pack.meta.fill.is_empty() && pack.meta.urls.is_empty() && pack.meta.exported == 0);
        assert_eq!(
            import_rows(&db, pack.meta.clone(), pack.rows().unwrap(), None)
                .unwrap()
                .added,
            1
        );
        let conn = db.conn().unwrap();
        let first: (String, String) = conn
            .query_row(
                "SELECT file_url,tags FROM booru_posts WHERE post_id='10'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            first,
            ("https://example.test/local".into(), "[\"local\"]".into())
        );
        let next: (Option<String>, String) = conn
            .query_row(
                "SELECT file_url,tags FROM booru_posts WHERE post_id='11'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(next.0.is_none() && next.1 != "[]");
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM booru_fill", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM settings WHERE key LIKE 'booru_pack%'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn offline_pack_round_trips_a_heavily_tagged_post() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peer.7z");
        let mut post = row("10", String::new());
        post.tags = (0..1_236).map(|i| format!("tag_{i}")).collect();
        write_archive(&path, encode_pack(&meta(PACK_V2), std::slice::from_ref(&post)).unwrap().1).unwrap();
        let pack = peer::read(&path).unwrap();
        assert_eq!(pack.rows().unwrap().next().unwrap().unwrap().tags, post.tags);
    }

    #[test]
    fn peer_pack_rejects_wrong_layout_oversize_and_invalid_post_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peer.7z");
        let pack = meta(PACK_V2);
        let (_, entries) = encode_pack(
            &pack,
            &[row("10", String::new()), row("bad/id", String::new())],
        )
        .unwrap();
        write_archive(&path, entries).unwrap();
        let decoded = peer::read(&path).unwrap();
        let db = crate::db::Db::open(&dir.path().join("source.db")).unwrap();
        assert!(import_rows(&db, decoded.meta.clone(), decoded.rows().unwrap(), None).is_err());
        assert_eq!(
            db.conn()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM booru_posts", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let path = dir.path().join("unexpected.7z");
        let (_, mut entries) = encode_pack(&pack, &[row("10", String::new())]).unwrap();
        entries[0].0 = "readme.txt";
        write_archive(&path, entries).unwrap();
        assert!(peer::read(&path).is_err());
        let path = dir.path().join("large.7z");
        let (_, mut entries) = encode_pack(&pack, &[row("10", String::new())]).unwrap();
        entries[0].1 = vec![b' '; 2 * 1024 * 1024 + 1];
        write_archive(&path, entries).unwrap();
        assert!(peer::read(&path).is_err());
    }

    fn row(id: &str, file_url: String) -> Row {
        Row {
            booru: "danbooru".into(),
            id: id.into(),
            md5: MD5.into(),
            file_url,
            width: Some(3),
            height: None,
            tags: vec!["a".into(), "artist:b".into()],
        }
    }

    #[test]
    fn media_counts_use_only_known_original_file_suffixes() {
        let mut counts = MediaCounts::default();
        for url in [
            "https://example.test/file.JPG",
            "https://example.test/file.MP4?signature=private",
            "https://example.test/file.GIF#download",
            "https://example.test?file=spoof.mp4",
            "https://example.jpg",
            "https://example.test/no-extension",
            "https://example.test/file.zip",
            "",
        ] {
            counts.record(url);
        }
        let legacy = serde_json::json!({"booru":null,"label":"All","posts":8,"tags":0,"files":[]});
        let mut pack: PackInfo = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(pack.media_counts, None);
        assert_eq!(serde_json::to_value(&pack).unwrap(), legacy);
        pack.media_counts = Some(counts);
        assert_eq!(
            serde_json::to_value(pack).unwrap()["mediaCounts"],
            serde_json::json!({"images":1,"videos":1,"gifs":1,"unknown":5})
        );
    }

    #[test]
    fn shard_buckets_use_stable_half_million_id_ranges() {
        assert_eq!(shard_bucket("opaque-id"), 0);
        assert_eq!(shard_bucket("64000"), 0);
        assert_eq!(shard_bucket("499999"), 0);
        assert_eq!(shard_bucket("500000"), 1);
        assert_eq!(shard_bucket("999999"), 1);
        assert_eq!(shard_bucket("1000000"), 2);
    }

    #[test]
    fn mixed_pack_is_not_marked_installed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed.7z");
        let db = crate::db::Db::open(&dir.path().join("source.db")).unwrap();
        let known = || row("10", format!("https://cdn.donmai.us/{MD5}.jpg"));
        let mut future = row("11", String::new());
        future.booru = "unsupported-fixture-board".into();
        let mut m = meta(1);
        m.booru = None;
        m.fill = vec![
            ("danbooru".into(), "".into(), Some("b9".into()), None),
            (future.booru.clone(), "".into(), Some("b8".into()), None),
        ];
        write_archive(&path, encode_pack(&m, &[known(), future]).unwrap().1).unwrap();

        let marker = "booru_pack:mixed.7z";
        let imported = import_pack(&db, &path, Some((marker, "mixed-hash"))).unwrap();
        assert_eq!(imported.added, 1);
        assert!(!imported.complete);
        assert_eq!(db.get_setting(marker).unwrap(), None);
        let conn = db.conn().unwrap();
        let fill: i64 = conn
            .query_row("SELECT COUNT(*) FROM booru_fill", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fill, 1);
        drop(conn);

        write_archive(&path, encode_pack(&m, &[known()]).unwrap().1).unwrap();
        let imported = import_pack(&db, &path, Some((marker, "known-hash"))).unwrap();
        assert_eq!(imported.added, 0);
        assert!(imported.complete);
        assert_eq!(
            db.get_setting(marker).unwrap().as_deref(),
            Some("known-hash")
        );
    }

    #[test]
    fn published_archive_receipt_waits_for_every_batch_and_retry_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("batch.7z");
        let db = crate::db::Db::open(&dir.path().join("source.db")).unwrap();
        let mut m = meta(PACK_V2);
        m.fill = vec![("danbooru".into(), "".into(), Some("b9".into()), None)];
        let rows: Vec<_> = (1..=1001).map(|n| row(&n.to_string(), String::new())).collect();
        write_archive(&path, encode_pack(&m, &rows).unwrap().1).unwrap();
        let c = db.conn().unwrap();
        c.execute_batch("CREATE TRIGGER interrupt_import BEFORE INSERT ON booru_posts WHEN NEW.post_id='1001' BEGIN SELECT RAISE(ABORT, 'fixture interruption'); END;").unwrap();
        drop(c);
        let marker = "booru_pack:batch.7z";
        assert!(import_pack(&db, &path, Some((marker, "hash"))).is_err());
        assert_eq!(db.get_setting(marker).unwrap(), None);
        let c = db.conn().unwrap();
        assert_eq!(c.query_row("SELECT COUNT(*) FROM booru_posts", [], |r| r.get::<_,i64>(0)).unwrap(), 1000);
        assert_eq!(c.query_row("SELECT COUNT(*) FROM booru_fill", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
        c.execute_batch("DROP TRIGGER interrupt_import;").unwrap();
        drop(c);
        let result = import_pack(&db, &path, Some((marker, "hash"))).unwrap();
        assert!(result.complete);
        assert_eq!(result.added, 1);
        assert_eq!(db.get_setting(marker).unwrap().as_deref(), Some("hash"));
        let c = db.conn().unwrap();
        assert_eq!(c.query_row("SELECT COUNT(*) FROM booru_posts", [], |r| r.get::<_,i64>(0)).unwrap(), 1001);
        assert_eq!(c.query_row("SELECT COUNT(*) FROM booru_fill", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
    }

    #[test]
    fn concurrent_imports_share_the_cache_without_a_stale_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("parallel.7z");
        let db = crate::db::Db::open(&dir.path().join("source.db")).unwrap();
        let rows: Vec<_> = (0..500)
            .map(|n| row(&n.to_string(), String::new()))
            .collect();
        write_archive(&path, encode_pack(&meta(PACK_V2), &rows).unwrap().1).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let import = || {
            barrier.wait();
            import_pack(&db, &path, None).unwrap().added
        };
        let added = std::thread::scope(|scope| {
            let thread = scope.spawn(import);
            import() + thread.join().unwrap()
        });
        assert_eq!(added, rows.len());
    }

    #[test]
    fn simultaneous_pack_staging_isolated() {
        let dir = tempfile::tempdir().unwrap();
        let first = stage_pack(dir.path(), b"pack A").unwrap();
        let second = stage_pack(dir.path(), b"pack B").unwrap();
        assert_ne!(first.path(), second.path());
        assert_eq!(std::fs::read(first.path()).unwrap(), b"pack A");
        assert_eq!(std::fs::read(second.path()).unwrap(), b"pack B");
        let first_path = first.path().to_owned();
        drop(first);
        assert!(!first_path.exists());
        assert_eq!(std::fs::read(second.path()).unwrap(), b"pack B");
    }

    #[test]
    fn packs_round_trip_in_both_versions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.7z");
        let examples = [
            format!("https://cdn.donmai.us/original/ab/cd/{MD5}.png"),
            format!("https://static1.e621.net/files/{MD5}.webm"),
            format!("https://cdn.donmai.us/original/ab/cd/{MD5}.png"),
            format!("https://static1.e621.net/files/{MD5}.webm"),
            format!("https://cdn.donmai.us/{MD5}.jpg?key=opaque"),
            "https://cdn.donmai.us/opaque".into(),
            format!("https://cdn.donmai.us/lone/{MD5}.jpg"),
            format!("https://cdn.donmai.us/signed?path=/{MD5}.png"),
            format!("https://cdn.donmai.us:443@untrusted.invalid/{MD5}.png"),
            format!("https://untrusted.invalid/{MD5}.jpg"),
            format!("https://untrusted.invalid/{MD5}.jpg"),
            "@literal".into(),
            String::new(),
        ];
        let rows = examples
            .iter()
            .enumerate()
            .map(|(i, u)| row(&i.to_string(), u.clone()))
            .collect::<Vec<_>>();
        for version in [1, PACK_V2] {
            let mut m = meta(version);
            m.fill
                .push(("danbooru".into(), "".into(), Some("b9".into()), None));
            let (tags, entries) = encode_pack(&m, &rows).unwrap();
            assert_eq!(tags, 2);
            if version == PACK_V2 {
                let posts = std::str::from_utf8(&entries[2].1).unwrap();
                assert!(posts.contains("\t@0\t") && posts.contains("\t@1\t"));
                assert!(!posts.contains("static1.e621.net"));
            }
            write_archive(&path, entries).unwrap();
            let (unpacked, back) = read_pack(&path).unwrap();
            assert_eq!(unpacked.fill, m.fill);
            assert_eq!(back.len(), rows.len());
            for (i, (a, b)) in rows.iter().zip(back).enumerate() {
                let file_url = if version == 1 || i < 4 {
                    a.file_url.as_str()
                } else {
                    ""
                };
                assert_eq!(
                    (&a.id, &a.md5, file_url, a.width, a.height, &a.tags),
                    (
                        &b.id,
                        &b.md5,
                        b.file_url.as_str(),
                        b.width,
                        b.height,
                        &b.tags
                    )
                );
            }
        }
    }

    #[test]
    fn reader_still_accepts_historical_v2_literal_links() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.7z");
        let mut entries = encode_pack(
            &meta(1),
            &[
                row("10", "https://legacy.example/path?token=historical".into()),
                row("11", "@@historical".into()),
            ],
        )
        .unwrap()
        .1;
        entries[0].1 = serde_json::to_vec(&meta(PACK_V2)).unwrap();
        write_archive(&path, entries).unwrap();
        let rows = read_pack(&path).unwrap().1;
        assert_eq!(
            rows[0].file_url,
            "https://legacy.example/path?token=historical"
        );
        assert_eq!(rows[1].file_url, "@historical");
    }

    #[test]
    fn shared_packs_keep_missing_urls_null_without_overwriting_local_links() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lean.7z");
        let db = crate::db::Db::open(&dir.path().join("source.db")).unwrap();
        let local = format!("https://cdn.donmai.us/{MD5}.jpg?key=private");
        let rows = [row("10", local.clone()), row("11", local.clone())];
        write_archive(&path, encode_pack(&meta(1), &rows[..1]).unwrap().1).unwrap();
        import_pack(&db, &path, None).unwrap();
        write_archive(&path, encode_pack(&meta(PACK_V2), &rows).unwrap().1).unwrap();
        import_pack(&db, &path, None).unwrap();
        let conn = db.conn().unwrap();
        let read = |id: &str| -> Option<String> {
            conn.query_row(
                "SELECT file_url FROM booru_posts_read WHERE post_id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(read("10").as_deref(), Some(local.as_str()));
        assert_eq!(read("11"), None);
        for booru in ["sankaku", "idolcomplex"] {
            assert!(
                FilePattern::from_url(booru, &format!("https://cdn.donmai.us/{MD5}.jpg"), MD5)
                    .is_none()
            );
        }
    }

    #[test]
    fn stable_shards_reuse_only_intact_archives() {
        let dir = tempfile::tempdir().unwrap();
        let make_rows = |ext: &str| {
            ["10", "11"].map(|id| row(id, format!("https://cdn.donmai.us/{MD5}.{ext}")))
        };
        let rows = make_rows("jpg");
        let make = |rows: &[Row], previous: &HashMap<_, _>| {
            write_shards(
                dir.path(),
                "danbooru",
                &meta(PACK_V2),
                rows,
                previous,
                MAX_SHARD_BYTES,
                false,
            )
            .unwrap()
            .1
            .remove(0)
        };
        let first = make(&rows, &HashMap::new());
        let previous = HashMap::from([(first.content.clone().unwrap(), first.clone())]);
        let reused = make(&rows, &previous);
        assert_eq!(first.file, reused.file);
        let staging = tempfile::tempdir().unwrap();
        let retained = write_shards(staging.path(), "danbooru", &meta(PACK_V2), &rows, &previous, MAX_SHARD_BYTES, true).unwrap().1.remove(0);
        assert_eq!(retained.file, first.file);
        assert!(!staging.path().join(&retained.file).exists());
        let changed_stage = write_shards(staging.path(), "danbooru", &meta(PACK_V2), &make_rows("png"), &previous, MAX_SHARD_BYTES, true).unwrap().1.remove(0);
        assert!(staging.path().join(&changed_stage.file).is_file());
        let changed = make_rows("png");
        let second = make(&changed, &previous);
        assert_ne!(first.file, second.file);
        std::fs::write(dir.path().join(&first.file), b"not a valid archive").unwrap();
        let fixed = make(&rows, &previous);
        assert_eq!(fixed.sha256, sha256_file(&dir.path().join(&fixed.file)).unwrap());
        assert_eq!(
            read_pack(&dir.path().join(&fixed.file)).unwrap().1[0].file_url,
            rows[0].file_url
        );
    }

    #[test]
    fn large_archive_splits_without_losing_posts() {
        use sha2::Digest;
        let dir = tempfile::tempdir().unwrap();
        let rows: Vec<_> = (0..8)
            .map(|i| {
                let mut row = row(&i.to_string(), format!("https://cdn.donmai.us/{MD5}.jpg"));
                row.tags = (0..30)
                    .map(|j| hex::encode(sha2::Sha256::digest(format!("{i}-{j}"))))
                    .collect();
                row
            })
            .collect();
        let mut previous = HashMap::new();
        let full = write_shards(
            dir.path(),
            "danbooru",
            &meta(PACK_V2),
            &rows,
            &previous,
            MAX_SHARD_BYTES,
            false,
        )
        .unwrap()
        .1
        .remove(0);
        previous.insert(full.content.clone().unwrap(), full.clone());
        let single = write_shards(
            dir.path(),
            "danbooru",
            &meta(PACK_V2),
            &rows[..1],
            &previous,
            MAX_SHARD_BYTES,
            false,
        )
        .unwrap()
        .1
        .remove(0);
        let limit = (full.bytes + single.bytes) / 2;
        let parts = write_shards(dir.path(), "danbooru", &meta(PACK_V2), &rows, &previous, limit, false)
            .unwrap()
            .1;
        assert!(parts.len() > 1 && parts.iter().all(|f| f.bytes <= limit));
        let roundtrip = parts
            .iter()
            .flat_map(|f| read_pack(&dir.path().join(&f.file)).unwrap().1)
            .collect::<Vec<_>>();
        assert_eq!(
            roundtrip.iter().map(|r| &r.tags).collect::<Vec<_>>(),
            rows.iter().map(|r| &r.tags).collect::<Vec<_>>()
        );
    }
}
