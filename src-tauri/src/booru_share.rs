//! Shared booru cache packs: one person's booru cache (posts, MD5s, file
//! links, tags, and how far each search was listed), exported to a folder
//! that's published in the repository (`booru-cache/`), and downloaded by
//! other clients so they don't have to page through every booru themselves.
//!
//! The folder holds `manifest.json` (what each pack holds, its size and
//! hash, small enough to read before downloading anything), one pack per
//! booru (`<booru>.7z`) and one with every booru (`all.7z`, tags shared).
//! Packs over `PART_POSTS` posts are split in parts (`<name>-2.7z`, …) so
//! no file reaches GitHub's 100 MB limit. File names never carry a date,
//! so a new export replaces the old files in place.
//!
//! A pack is 7z (LZMA2) holding `pack.json` (format, booru, export time,
//! the exporter's fill progress), `tags.txt` (one tag per line; its line
//! number is the id) and `posts.tsv`: booru, post id, md5, file link,
//! width, height, tag ids (comma-separated). Never exported: which files
//! the exporter downloaded (`sha256`), posts known only through their
//! Hydrus client, the creators they follow.
//!
//! Importing only fills in what's missing: a post known here keeps its
//! data (tags only where it has none), and a search's local fill progress
//! wins over the pack's.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::boorus::Booru;
use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};

pub const FORMAT: &str = "stashddl-booru-cache";
const MANIFEST: &str = "manifest.json";
/// Posts per pack file: about 60 MB at ~50 bytes a post (GitHub refuses
/// files over 100 MB).
const PART_POSTS: usize = 1_000_000;
/// Where the published packs are.
pub const BASE_URL: &str = "https://raw.githubusercontent.com/CuddleBear92/StashDDL/main/booru-cache/";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackFile {
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
    pub posts: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackInfo {
    /// The booru's key, or none for the pack of every booru.
    pub booru: Option<String>,
    pub label: String,
    pub posts: usize,
    pub tags: usize,
    pub files: Vec<PackFile>,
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
    fill: Vec<(String, String, Option<String>, Option<i64>)>,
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

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

fn sha256_file(path: &Path) -> Result<String> {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Write one pack file.
fn write_pack(path: &Path, meta: &PackMeta, rows: &[Row]) -> Result<usize> {
    let mut ids: HashMap<&str, usize> = HashMap::new();
    let mut tags: Vec<&str> = Vec::new();
    let mut posts = String::with_capacity(rows.len() * 120);
    posts.push_str("# booru\tpost\tmd5\tfile_url\twidth\theight\ttags\n");
    for r in rows {
        let t: Vec<String> = r
            .tags
            .iter()
            .map(|t| {
                let n = tags.len();
                (*ids.entry(t.as_str()).or_insert_with(|| {
                    tags.push(t.as_str());
                    n
                }))
                .to_string()
            })
            .collect();
        posts.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            r.booru,
            clean(&r.id),
            r.md5,
            clean(&r.file_url),
            r.width.map(|w| w.to_string()).unwrap_or_default(),
            r.height.map(|h| h.to_string()).unwrap_or_default(),
            t.join(",")
        ));
    }
    let tags_txt: String = tags.iter().map(|t| format!("{}\n", clean(t))).collect();
    let part = path.with_extension("7z.part");
    let written = (|| -> Result<()> {
        use sevenz_rust2::encoder_options::Lzma2Options;
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration};
        let mut w = ArchiveWriter::create(&part).map_err(|e| Error::other(e.to_string()))?;
        w.set_content_methods(vec![EncoderConfiguration::from(Lzma2Options::from_level_mt(9, std::thread::available_parallelism().map_or(2, |n| n.get() as u32), 8 << 20))]);
        let entries: [(&str, Vec<u8>); 3] = [
            ("pack.json", serde_json::to_vec(meta)?),
            ("tags.txt", tags_txt.into_bytes()),
            ("posts.tsv", posts.into_bytes()),
        ];
        for (name, data) in entries {
            let mut e = ArchiveEntry::new_file(name);
            e.size = data.len() as u64;
            w.push_archive_entry(e, Some(std::io::Cursor::new(data))).map_err(|e| Error::other(e.to_string()))?;
        }
        w.finish().map_err(|e| Error::other(e.to_string()))?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, path)?;
    Ok(tags.len())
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
    let meta: PackMeta = serde_json::from_slice(entries.get("pack.json").ok_or_else(|| Error::other("not a booru cache pack"))?)?;
    if meta.format != FORMAT {
        return Err(Error::other("not a booru cache pack"));
    }
    let tags_txt = String::from_utf8_lossy(entries.get("tags.txt").map(Vec::as_slice).unwrap_or_default()).into_owned();
    let tags: Vec<&str> = tags_txt.lines().collect();
    let posts = String::from_utf8_lossy(entries.get("posts.tsv").map(Vec::as_slice).unwrap_or_default()).into_owned();
    let rows = posts
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            if c.len() < 7 {
                return None;
            }
            Some(Row {
                booru: c[0].to_string(),
                id: c[1].to_string(),
                md5: c[2].to_string(),
                file_url: c[3].to_string(),
                width: c[4].parse().ok(),
                height: c[5].parse().ok(),
                tags: c[6]
                    .split(',')
                    .filter_map(|i| i.parse::<usize>().ok())
                    .filter_map(|i| tags.get(i).map(|t| t.to_string()))
                    .collect(),
            })
        })
        .collect();
    Ok((meta, rows))
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareStatus {
    /// The published manifest, when it could be read.
    pub manifest: Option<Manifest>,
    /// Pack files (by name) imported here, from their hash.
    pub installed: Vec<String>,
    /// Booru posts in the cache here, per booru.
    pub local: HashMap<String, i64>,
    pub error: Option<String>,
}

impl Core {
    /// Export the booru cache to `dir`: a pack per booru, one of every
    /// booru, and the manifest. Returns the manifest.
    pub fn export_booru_cache(&self, dir: &Path) -> Result<Manifest> {
        std::fs::create_dir_all(dir)?;
        let exported = now();
        let conn = self.db.conn()?;
        let mut by_booru: std::collections::BTreeMap<String, Vec<Row>> = Default::default();
        {
            let mut st = conn.prepare(
                "SELECT booru, post_id, COALESCE(md5, ''), COALESCE(file_url, ''), width, height, tags FROM booru_posts
                 WHERE via_hydrus = 0 ORDER BY booru, CAST(post_id AS INTEGER), post_id",
            )?;
            let rows = st.query_map([], |r| {
                let tags: String = r.get(6)?;
                Ok(Row {
                    booru: r.get(0)?,
                    id: r.get(1)?,
                    md5: r.get(2)?,
                    file_url: r.get(3)?,
                    width: r.get(4)?,
                    height: r.get(5)?,
                    tags: serde_json::from_str(&tags).unwrap_or_default(),
                })
            })?;
            for r in rows.flatten() {
                // Only boorus this version knows (not booru.org boards
                // someone else may not have added).
                if Booru::parse(&r.booru).is_some_and(|b| b.def().group.is_none()) {
                    by_booru.entry(r.booru.clone()).or_default().push(r);
                }
            }
        }
        let mut fill: Vec<(String, String, Option<String>, Option<i64>)> = {
            let mut st = conn.prepare("SELECT booru, search, cursor, done_at FROM booru_fill")?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.flatten().collect()
        };
        fill.retain(|f| by_booru.contains_key(&f.0));
        drop(conn);

        let write = |name: &str, booru: Option<&str>, rows: &[Row]| -> Result<PackInfo> {
            let meta = PackMeta {
                format: FORMAT.into(),
                version: 1,
                booru: booru.map(Into::into),
                exported,
                fill: fill.iter().filter(|f| booru.is_none_or(|b| f.0 == b)).cloned().collect(),
            };
            let mut files = Vec::new();
            let mut tags = 0;
            for (i, chunk) in rows.chunks(PART_POSTS).enumerate() {
                let file = if i == 0 { format!("{name}.7z") } else { format!("{name}-{}.7z", i + 1) };
                let path = dir.join(&file);
                tags += write_pack(&path, &meta, chunk)?;
                files.push(PackFile { bytes: std::fs::metadata(&path)?.len(), sha256: sha256_file(&path)?, posts: chunk.len(), file });
            }
            // Parts left over from a bigger export before.
            for i in files.len().max(1) + 1.. {
                let old = dir.join(format!("{name}-{i}.7z"));
                if std::fs::remove_file(&old).is_err() {
                    break;
                }
            }
            let label = booru.and_then(Booru::parse).map(|b| b.label().to_string()).unwrap_or_else(|| "Every booru".into());
            Ok(PackInfo { booru: booru.map(Into::into), label, posts: rows.len(), tags, files })
        };
        let mut packs = Vec::new();
        for (key, rows) in &by_booru {
            packs.push(write(key, Some(key), rows)?);
        }
        let all: Vec<Row> = by_booru.into_values().flatten().collect();
        packs.insert(0, write("all", None, &all)?);
        let manifest = Manifest { format: FORMAT.into(), version: 1, exported, packs };
        std::fs::write(dir.join(MANIFEST), serde_json::to_vec_pretty(&manifest)?)?;
        Ok(manifest)
    }

    /// Add a pack file's posts to the cache; returns the posts added.
    pub fn import_booru_pack(&self, path: &Path) -> Result<usize> {
        let (meta, rows) = read_pack(path)?;
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let mut added = 0;
        {
            let mut ins = tx.prepare(
                "INSERT INTO booru_posts (booru, post_id, md5, url, tags, sources, file_url, width, height, via_hydrus, fetched_at)
                 VALUES (?1, ?2, NULLIF(?3, ''), ?4, ?5, '[]', NULLIF(?6, ''), ?7, ?8, 0, ?9)
                 ON CONFLICT(booru, post_id) DO UPDATE SET
                   md5 = COALESCE(md5, excluded.md5),
                   file_url = COALESCE(file_url, excluded.file_url),
                   width = COALESCE(width, excluded.width), height = COALESCE(height, excluded.height),
                   tags = CASE WHEN tags = '[]' THEN excluded.tags ELSE tags END",
            )?;
            let mut known = tx.prepare("SELECT 1 FROM booru_posts WHERE booru = ?1 AND post_id = ?2")?;
            for r in &rows {
                let Some(b) = Booru::parse(&r.booru) else { continue };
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
                    meta.exported,
                ])?;
            }
            // The exporter's fill progress, where there's none here.
            let mut fill = tx.prepare(
                "INSERT OR IGNORE INTO booru_fill (booru, search, cursor, done_at, pages, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5)",
            )?;
            for (b, s, c, d) in &meta.fill {
                fill.execute(params![b, s, c, d, now()])?;
            }
        }
        tx.commit()?;
        Ok(added)
    }

    /// The published manifest, what's imported here, and the local cache.
    pub async fn booru_share_status(self: &Arc<Self>) -> Result<ShareStatus> {
        let mut out = ShareStatus::default();
        match self.fetch_manifest().await {
            Ok(m) => out.manifest = Some(m),
            Err(e) => out.error = Some(e.to_string()),
        }
        let core = self.clone();
        // The local count scans the cache index. Don't block the async
        // runtime or ask the pool for a second connection while holding one.
        tauri::async_runtime::spawn_blocking(move || {
            let conn = core.db.conn()?;
            let mut counts = conn.prepare("SELECT booru, COUNT(*) FROM booru_posts GROUP BY booru")?;
            out.local = counts
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            if let Some(m) = &out.manifest {
                let mut installed = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
                for f in m.packs.iter().flat_map(|p| &p.files) {
                    let sha: Option<String> = installed
                        .query_row([format!("booru_pack:{}", f.file)], |r| r.get(0))
                        .optional()?;
                    if sha.as_deref() == Some(f.sha256.as_str()) {
                        out.installed.push(f.file.clone());
                    }
                }
            }
            Ok(out)
        })
        .await
        .map_err(|e| Error::other(e.to_string()))?
    }

    async fn fetch_manifest(&self) -> Result<Manifest> {
        let r = self.http.client().get(format!("{BASE_URL}{MANIFEST}")).send().await.map_err(|e| Error::other(e.to_string()))?;
        if r.status().as_u16() == 404 {
            return Err(Error::other("no shared booru cache is published yet"));
        }
        let r = r.error_for_status().map_err(|e| Error::other(e.to_string()))?;
        let m: Manifest = r.json().await.map_err(|e| Error::other(e.to_string()))?;
        if m.format != FORMAT {
            return Err(Error::other("the published booru cache is in a format this version doesn't read"));
        }
        Ok(m)
    }

    /// Download and import a published pack (by its booru key, or none for
    /// every booru), skipping files already imported. Returns posts added.
    pub async fn download_booru_pack(&self, booru: Option<String>) -> Result<usize> {
        let m = self.fetch_manifest().await?;
        let pack = m
            .packs
            .into_iter()
            .find(|p| p.booru == booru)
            .ok_or_else(|| Error::other("that pack isn't published"))?;
        let tmp: PathBuf = self.dirs.data.join("booru-cache-download");
        std::fs::create_dir_all(&tmp)?;
        let mut added = 0;
        for f in &pack.files {
            let key = format!("booru_pack:{}", f.file);
            if self.db.get_setting(&key)?.as_deref() == Some(f.sha256.as_str()) {
                continue;
            }
            if f.file.contains(['/', '\\']) || f.file.starts_with('.') {
                return Err(Error::other("bad file name in the manifest"));
            }
            let bytes = self
                .http
                .client()
                .get(format!("{BASE_URL}{}", f.file))
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(|e| Error::other(e.to_string()))?
                .bytes()
                .await
                .map_err(|e| Error::other(e.to_string()))?;
            let path = tmp.join(&f.file);
            std::fs::write(&path, &bytes)?;
            let ok = sha256_file(&path)? == f.sha256;
            let r = if ok { self.import_booru_pack(&path) } else { Err(Error::other(format!("{} didn't download whole (hash differs)", f.file))) };
            let _ = std::fs::remove_file(&path);
            added += r?;
            self.db.set_setting(&key, &f.sha256)?;
            log::info!("booru cache pack {}: {} posts", f.file, f.posts);
        }
        let _ = std::fs::remove_dir(&tmp);
        Ok(added)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_round_trip() {
        let dir = std::env::temp_dir().join(format!("stashddl-pack-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.7z");
        let meta = PackMeta { format: FORMAT.into(), version: 1, booru: Some("danbooru".into()), exported: 5, fill: vec![("danbooru".into(), "".into(), Some("b9".into()), None)] };
        let rows = vec![
            Row { booru: "danbooru".into(), id: "10".into(), md5: "ab".into(), file_url: "https://x/a.png".into(), width: Some(3), height: None, tags: vec!["a".into(), "artist:b".into()] },
            Row { booru: "danbooru".into(), id: "9".into(), md5: "".into(), file_url: "".into(), width: None, height: None, tags: vec!["a".into()] },
        ];
        assert_eq!(write_pack(&path, &meta, &rows).unwrap(), 2);
        let (m, back) = read_pack(&path).unwrap();
        assert_eq!(m.fill.len(), 1);
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].tags, vec!["a".to_string(), "artist:b".to_string()]);
        assert_eq!((back[0].width, back[0].height), (Some(3), None));
        assert_eq!(back[1].tags, vec!["a".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
