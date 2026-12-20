//! Matching extracted archives to the creator's loose files.
//!
//! Creators often post images one by one and later release them all again in
//! a zip. When an archive is extracted, every file in it is hashed and kept in
//! `archive_files`; any library file of the same creator with the same sha256
//! is then known to be in that archive. Nothing is deleted or moved: the link
//! only lives in the database and is shown on the post pages.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::core::Core;
use crate::error::Result;

/// The archive (by library id), the post it is in, and the post's title.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveRef {
    pub archive_id: i64,
    pub name: String,
    pub post_id: String,
    pub post_title: Option<String>,
}

/// One post holding loose copies of files from an archive.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlapPost {
    pub post_id: String,
    pub post_title: Option<String>,
    pub files: i64,
}

/// What an archive of this post shares with the creator's other files.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveOverlap {
    pub archive_id: i64,
    /// Files in the archive (0 = not extracted yet).
    pub members: i64,
    /// How many of them are also loose files somewhere.
    pub matched: i64,
    pub posts: Vec<OverlapPost>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PostArchiveLinks {
    /// Library id of a file in this post -> archives that contain it.
    pub files: HashMap<i64, Vec<ArchiveRef>>,
    pub archives: Vec<ArchiveOverlap>,
}

/// A file in an archive's extracted folder.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedFile {
    /// Relative to the folder, with `/` between parts.
    pub rel_path: String,
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedListing {
    pub folder: String,
    pub files: Vec<ExtractedFile>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedDetails {
    path: String,
    size: u64,
    width: Option<u32>,
    height: Option<u32>,
    duration_ms: Option<i64>,
    sha256: Option<String>,
    md5: Option<String>,
    matching_files: Option<i64>,
}

/// Inspect one member on demand. Reuse the archive index; never reread the
/// whole member just to show its details or look up already-cached tags.
pub fn extracted_details(core: &Core, archive_id: i64, rel: &str) -> Result<ExtractedDetails> {
    let (path, resolved) = crate::media::extracted_file_paths(core, archive_id, rel)
        .ok_or(crate::error::Error::NotFound)?;
    let meta = std::fs::metadata(&resolved)?;
    let size = meta.len();
    let media = crate::fileinfo::media_info(&resolved).unwrap_or_default();
    let path = path.to_string_lossy().into_owned();
    let conn = core.db.conn()?;
    let sha256: Option<String> = conn.query_row(
        "SELECT sha256 FROM archive_files WHERE archive_id = ?1 AND rel_path = ?2 AND size = ?3 AND mtime_ns = ?4",
        params![archive_id, rel, size as i64, member_mtime(&meta)], |r| r.get(0),
    ).optional()?;
    let (md5, matching_files) = if let Some(sha) = sha256.as_deref() {
        let (md5, count): (Option<String>, i64) = conn.query_row(
            "SELECT CASE WHEN COUNT(DISTINCT lower(md5)) = 1 THEN MIN(lower(md5)) END, COUNT(DISTINCT dest) FROM library_files
             WHERE sha256 IN (?1, upper(?1)) AND missing_at IS NULL AND extracted_to IS NULL AND dest NOT IN (?2, ?3)",
            params![sha, path, resolved.to_string_lossy()], |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        (md5, Some(count))
    } else {
        (None, None)
    };
    Ok(ExtractedDetails { path, size, width: media.width, height: media.height,
        duration_ms: media.duration_ms, sha256, md5, matching_files })
}

/// The files an archive (library id) was extracted into, read from disk.
pub fn list_extracted(core: &Core, archive_id: i64) -> Result<ExtractedListing> {
    let folder =
        crate::media::extracted_folder_of(core, archive_id).ok_or(crate::error::Error::NotFound)?;
    let mut found = Vec::new();
    walk(&folder, &folder, &mut found);
    let files = found
        .into_iter()
        .map(|(rel, path)| ExtractedFile {
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            size: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
            rel_path: rel,
        })
        .collect();
    Ok(ExtractedListing {
        folder: folder.to_string_lossy().into_owned(),
        files,
    })
}

fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, base, out);
        } else if let Ok(rel) = p.strip_prefix(base) {
            out.push((rel.to_string_lossy().replace('\\', "/"), p));
        }
    }
}

/// Hash every file in `folder` (the extracted archive `archive_id`) and
/// record them, then hash the creator's files that could match. Blocking.
pub fn index(core: &Core, archive_id: i64, folder: &Path) -> Result<usize> {
    index_members(core, archive_id, folder, None)
}

fn index_members(
    core: &Core,
    archive_id: i64,
    folder: &Path,
    member_hashes: Option<crate::extract::MemberHashes>,
) -> Result<usize> {
    let mut files = Vec::new();
    walk(folder, folder, &mut files);
    // Compare paths, not bytes. If the filesystem normalized or aliased a
    // name, fall back to hashing the final files instead of guessing.
    let rows = matched_member_rows(&files, member_hashes).unwrap_or_else(|| {
        files.into_iter().filter_map(|(rel, path)| {
            let meta = std::fs::metadata(&path).ok()?;
            if meta.len() == 0 { return None; }
            Some((rel, meta.len() as i64, crate::download::sha256_of(&path).ok()?, member_mtime(&meta)))
        }).collect()
    });
    let mut conn = core.db.conn()?;
    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM archive_files WHERE archive_id = ?1",
        [archive_id],
    )?;
    {
        let mut st = tx.prepare(
            "INSERT OR REPLACE INTO archive_files (archive_id, rel_path, size, sha256, mtime_ns)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for (rel, size, sha, mtime) in &rows {
            st.execute(params![archive_id, rel, size, sha, mtime])?;
        }
    }
    tx.commit()?;
    drop(conn);
    hash_candidates(core, archive_id, None)?;
    Ok(rows.len())
}

pub(crate) fn member_mtime(meta: &std::fs::Metadata) -> Option<i64> {
    i64::try_from(meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos()).ok()
}

fn matched_member_rows(
    files: &[(String, std::path::PathBuf)],
    member_hashes: Option<crate::extract::MemberHashes>,
) -> Option<Vec<(String, i64, String, Option<i64>)>> {
    let mut hashes = member_hashes?;
    if files.len() != hashes.len() { return None; }
    let mut rows = Vec::with_capacity(files.len());
    for (rel, path) in files {
        let (size, sha) = hashes.remove(rel)?;
        let meta = std::fs::metadata(path).ok()?;
        if size != meta.len() { return None; }
        if size > 0 { rows.push((rel.clone(), size as i64, sha, member_mtime(&meta))); }
    }
    Some(rows)
}

/// Library files of the archive's creator (or only of `post_id`) have no
/// hash when the site gave none: fill in the hash of those whose size matches
/// a file in any of the creator's archives, so they can be matched.
fn hash_candidates(core: &Core, archive_id: i64, post_id: Option<&str>) -> Result<()> {
    let conn = core.db.conn()?;
    let key: Option<(String, String, String)> = conn
        .query_row(
            "SELECT site, service, creator_id FROM library_files WHERE id = ?1",
            [archive_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((site, service, creator_id)) = key else {
        return Ok(());
    };
    let sizes: HashSet<i64> = conn
        .prepare(
            "SELECT DISTINCT af.size FROM archive_files af JOIN library_files a ON a.id = af.archive_id
             WHERE a.site = ?1 AND a.service = ?2 AND a.creator_id = ?3",
        )?
        .query_map(params![site, service, creator_id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    if sizes.is_empty() {
        return Ok(());
    }
    let todo: Vec<(i64, String, String, Option<i64>)> = conn
        .prepare(
            "SELECT id, url, dest, size FROM library_files
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND sha256 IS NULL
               AND (?4 IS NULL OR post_id = ?4)",
        )?
        .query_map(params![site, service, creator_id, post_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<std::result::Result<_, _>>()?;
    drop(conn);
    for (id, url, dest, size) in todo {
        let size = size.or_else(|| std::fs::metadata(&dest).ok().map(|m| m.len() as i64));
        if !size.is_some_and(|s| sizes.contains(&s)) {
            continue;
        }
        let sha = crate::download::sha_in_path(&url)
            .or_else(|| crate::download::sha256_of(Path::new(&dest)).ok());
        if let Some(sha) = sha {
            core.db.conn()?.execute(
                "UPDATE library_files SET sha256 = ?2 WHERE id = ?1",
                params![id, sha.to_ascii_lowercase()],
            )?;
        }
    }
    Ok(())
}

/// Archive links for one post: which of its files are in an archive, and
/// what its archives share with other posts. Archives extracted before
/// matching existed are indexed here the first time. Blocking.
pub fn post_links(
    core: &Core,
    site: &str,
    service: &str,
    creator_id: &str,
    post_id: &str,
) -> Result<PostArchiveLinks> {
    let conn = core.db.conn()?;
    // (id, name, dest): archives are known by name, as `dest` is their
    // folder once deleted after extracting.
    let post_files: Vec<(i64, String, String)> = conn
        .prepare(
            "SELECT id, name, dest FROM library_files
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
        )?
        .query_map(params![site, service, creator_id, post_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let archives: Vec<(i64, String)> = post_files
        .iter()
        .filter(|(_, n, _)| crate::extract::is_archive(Path::new(n)))
        .map(|(id, _, d)| (*id, d.clone()))
        .collect();
    drop(conn);
    for (id, dest) in &archives {
        let indexed = core
            .db
            .conn()?
            .prepare_cached("SELECT 1 FROM archive_files WHERE archive_id = ?1 LIMIT 1")?
            .exists([id])?;
        if !indexed {
            let folder = if Path::new(dest).is_dir() {
                Some(PathBuf::from(dest))
            } else {
                crate::extract::extracted_folder(Path::new(dest))
            };
            if let Some(folder) = folder {
                index(core, *id, &folder)?;
            }
        }
    }
    // Files of this post downloaded after an archive was indexed.
    if let Some(any) = archives
        .first()
        .map(|a| a.0)
        .or(post_files.first().map(|f| f.0))
    {
        hash_candidates(core, any, Some(post_id))?;
    }

    let conn = core.db.conn()?;
    let mut out = PostArchiveLinks::default();
    let mut st = conn.prepare(
        "SELECT DISTINCT lf.id, a.id, a.name, a.post_id, p.title
         FROM library_files lf
         JOIN archive_files af ON af.sha256 = lower(lf.sha256)
         JOIN library_files a ON a.id = af.archive_id
              AND a.site = lf.site AND a.service = lf.service AND a.creator_id = lf.creator_id
         LEFT JOIN posts p ON p.site = a.site AND p.service = a.service
              AND p.creator_id = a.creator_id AND p.id = a.post_id
         WHERE lf.site = ?1 AND lf.service = ?2 AND lf.creator_id = ?3 AND lf.post_id = ?4
           AND lf.id != a.id",
    )?;
    let rows = st.query_map(params![site, service, creator_id, post_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            ArchiveRef {
                archive_id: r.get(1)?,
                name: r.get(2)?,
                post_id: r.get(3)?,
                post_title: r.get(4)?,
            },
        ))
    })?;
    for row in rows {
        let (id, a) = row?;
        out.files.entry(id).or_default().push(a);
    }

    for (id, _) in &archives {
        let members: i64 = conn.query_row(
            "SELECT COUNT(*) FROM archive_files WHERE archive_id = ?1",
            [id],
            |r| r.get(0),
        )?;
        let matched: i64 = conn.query_row(
            "SELECT COUNT(DISTINCT af.rel_path) FROM archive_files af
             JOIN library_files a ON a.id = af.archive_id
             JOIN library_files lf ON lower(lf.sha256) = af.sha256 AND lf.id != a.id
                  AND lf.site = a.site AND lf.service = a.service AND lf.creator_id = a.creator_id
             WHERE af.archive_id = ?1",
            [id],
            |r| r.get(0),
        )?;
        let posts = conn
            .prepare(
                "SELECT lf.post_id, p.title, COUNT(DISTINCT af.rel_path) AS n
                 FROM archive_files af
                 JOIN library_files a ON a.id = af.archive_id
                 JOIN library_files lf ON lower(lf.sha256) = af.sha256 AND lf.id != a.id
                      AND lf.site = a.site AND lf.service = a.service AND lf.creator_id = a.creator_id
                 LEFT JOIN posts p ON p.site = lf.site AND p.service = lf.service
                      AND p.creator_id = lf.creator_id AND p.id = lf.post_id
                 WHERE af.archive_id = ?1
                 GROUP BY lf.post_id ORDER BY n DESC, lf.post_id",
            )?
            .query_map([id], |r| {
                Ok(OverlapPost {
                    post_id: r.get(0)?,
                    post_title: r.get(1)?,
                    files: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        out.archives.push(ArchiveOverlap {
            archive_id: *id,
            members,
            matched,
            posts,
        });
    }
    Ok(out)
}

static EXTRACT_QUEUE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn extract_and_index(
    core: &Core,
    id: i64,
    path: &Path,
    passwords: &[String],
    job: &crate::activity::Running,
    name: &str,
    automatic: bool,
    require_index: bool,
) -> Result<crate::extract::Outcome> {
    job.archive_phase(name, "Unpacking");
    let mut reported_at = std::time::Instant::now();
    let mut reported_bytes = 0;
    let mut speed = 0f64;
    let mut outcome = crate::extract::extract_with_progress(path, passwords, automatic, |done, total| {
        if done == 0 {
            reported_at = std::time::Instant::now();
            reported_bytes = 0;
            speed = 0.0;
        } else {
            let elapsed = reported_at.elapsed();
            if elapsed < std::time::Duration::from_millis(200) && (total == 0 || done < total) {
                return;
            }
            if elapsed.as_secs_f64() >= 0.2 {
                let rate = done.saturating_sub(reported_bytes) as f64 / elapsed.as_secs_f64();
                speed = if speed == 0.0 { rate } else { speed * 0.75 + rate * 0.25 };
            }
            reported_at = std::time::Instant::now();
            reported_bytes = done;
        }
        job.archive_bytes(done, total, speed as u64);
    })?;
    // Match loose copies using the hashes the ZIP writer already computed.
    if let crate::extract::Outcome::Done { dest, member_hashes, .. } = &mut outcome {
        job.archive_phase(name, "Indexing");
        match index_members(core, id, Path::new(dest), member_hashes.take()) {
            Ok(0) if require_index => {
                return Err(crate::error::Error::other("No extracted files were indexed; kept the archive"));
            }
            Ok(_) => {}
            Err(e) if require_index => return Err(e),
            Err(e) => log::warn!("indexing extracted archive {id}: {e}"),
        }
    }
    Ok(outcome)
}

/// Extract an archive (library id) next to itself, trying the given
/// password, the post's and the site's. Indexes what came out, keeps the
/// password that worked and (Settings, or `delete`) deletes the archive.
pub async fn extract_file(
    core: &std::sync::Arc<Core>,
    id: i64,
    password: Option<String>,
    delete: Option<bool>,
) -> Result<crate::extract::Outcome> {
    extract_file_mode(core, id, password, delete, None).await
}

struct VerifiedArchive {
    download_id: i64,
    staging: String,
    resumed: bool,
    dest: String,
    sha256: String,
}

// Claim just the verified input, never manual extraction's split volumes. Verify
// the bytes *after* moving the pathname into a private directory: a file
// that replaced it cannot be unlinked between a hash check and removal.
fn finish_automatic_extract(core: &Core, id: i64, folder: &str, expected: &VerifiedArchive) -> Result<bool> {
    // Recheck the row after the disk work. Do not hold SQLite's writer
    // lock while hashing a potentially multi-GB archive.
    let record = |remove: bool| -> Result<bool> {
        let mut conn = core.db.conn()?;
        let tx = conn.write_transaction()?;
        let shared: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM library_files WHERE dest = ?1 COLLATE NOCASE AND id <> ?2)",
            params![expected.dest, id], |r| r.get(0),
        )?;
        let remove = remove && !shared;
        let updated = tx.execute(
            "UPDATE library_files SET extracted_to = ?4, extracted_missing_at = NULL,
                dest = CASE WHEN ?5 THEN ?4 ELSE dest END,
                size = CASE WHEN ?5 THEN NULL ELSE size END
             WHERE id = ?1 AND dest = ?2 AND sha256 = ?3 COLLATE NOCASE
               AND missing_at IS NULL AND extracted_to IS NULL",
            params![id, expected.dest, expected.sha256, folder, remove],
        )?;
        tx.commit()?;
        Ok(updated == 1 && remove)
    };
    let source = Path::new(&expected.dest);
    let can_claim: bool = core.db.conn()?.query_row(
        "SELECT EXISTS(SELECT 1 FROM library_files WHERE id = ?1 AND dest = ?2
            AND sha256 = ?3 COLLATE NOCASE AND missing_at IS NULL AND extracted_to IS NULL)
          AND NOT EXISTS(SELECT 1 FROM library_files WHERE dest = ?2 COLLATE NOCASE AND id <> ?1)",
        params![id, expected.dest, expected.sha256], |r| r.get(0),
    )?;
    if !can_claim { return record(false); }
    let Some((parent, name)) = source.parent().zip(source.file_name()) else {
        return record(false);
    };
    if !Path::new(folder).is_dir() || !crate::extract::automatic_archive(&expected.dest)
        || !std::fs::symlink_metadata(source).is_ok_and(|m| m.is_file()) {
        return record(false);
    }
    let holding = match tempfile::Builder::new().prefix(".stashddl-archive-").tempdir_in(parent) {
        Ok(dir) => dir,
        Err(e) => {
            log::warn!("could not stage cleanup of {}: {e}", source.display());
            return record(false);
        }
    };
    let held = holding.path().join(name);
    // Keep before moving anything into this directory, including on panic.
    let holding = holding.keep();
    if let Err(e) = std::fs::rename(source, &held) {
        let _ = std::fs::remove_dir(&holding);
        log::warn!("could not claim extracted archive {}: {e}", source.display());
        return record(false);
    }
    let verified = std::fs::symlink_metadata(&held).is_ok_and(|m| m.is_file())
        && crate::download::sha256_of(&held).is_ok_and(|sha| expected.sha256.eq_ignore_ascii_case(&sha));
    let commit = if verified {
        record(true).and_then(|remove| {
            if remove { std::fs::remove_file(&held)?; }
            Ok(remove)
        })
    } else {
        Err(crate::error::Error::other("The archive changed on disk; kept it without recording extraction"))
    };
    if !matches!(&commit, Ok(true)) {
        // Filesystems without hardlinks, or a new file at source, leave the
        // held archive untouched at this logged recovery path.
        if std::fs::symlink_metadata(&held).is_ok_and(|m| m.is_file())
            && std::fs::hard_link(&held, source).is_ok() {
            let _ = std::fs::remove_file(&held);
        }
        if std::fs::symlink_metadata(&held).is_ok() {
            log::warn!("kept extracted archive at {}", held.display());
        }
    }
    let _ = std::fs::remove_dir(&holding);
    commit
}

async fn extract_file_mode(
    core: &std::sync::Arc<Core>, id: i64, password: Option<String>, delete: Option<bool>, automatic: Option<VerifiedArchive>,
) -> Result<crate::extract::Outcome> {
    let dest = crate::media::dest_for_id(core, id).ok_or(crate::error::Error::NotFound)?;
    let name = std::path::Path::new(&dest)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let job = crate::activity::start_archive(id, &name)
        .ok_or_else(|| crate::error::Error::other("This archive is already queued or extracting"))?;
    let owner = core.clone();
    // Own the reservation and queue turn even if the invoking view disappears.
    tauri::async_runtime::spawn(async move {
        extract_queued(&owner, id, password, delete, job, name, automatic).await
    }).await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

pub fn after_archive_download(core: &std::sync::Arc<Core>, download_id: i64) -> Result<()> {
    queue_archive_download(core, download_id, false)
}

/// A completed transfer can outlive its in-memory extraction reservation.
pub fn resume_archive_downloads(core: &std::sync::Arc<Core>) -> Result<()> {
    let conn = core.db.conn()?;
    let done: Vec<i64> = conn.prepare(
        "SELECT request.download_id FROM archive_download_requests request
         JOIN downloads d ON d.id = request.download_id
         WHERE d.status = 'done' ORDER BY d.updated_at, d.id",
    )?.query_map([], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
    drop(conn);
    for id in done {
        if let Err(e) = queue_archive_download(core, id, true) {
            log::warn!("download {id}: could not resume extraction: {e}");
        }
    }
    Ok(())
}

fn queue_archive_download(core: &std::sync::Arc<Core>, download_id: i64, resumed: bool) -> Result<()> {
    let conn = core.db.conn()?;
    let library: Option<(i64, VerifiedArchive)> = conn.query_row(
        "SELECT l.id, l.dest, l.sha256, request.staging FROM archive_download_requests request
         JOIN downloads d ON d.id = request.download_id
         JOIN library_files l ON l.site = d.site AND l.service = d.service AND l.creator_id = d.creator_id
           AND l.post_id = d.post_id AND l.url = d.url AND l.dest = d.dest
         WHERE d.id = ?1 AND d.status = 'done' AND d.preserve_existing = 1 AND request.staging IS NOT NULL
           AND d.quality IS NULL AND d.revision IS NULL
           AND l.quality IS NULL AND l.revision IS NULL AND l.missing_at IS NULL AND l.extracted_to IS NULL
           AND length(l.sha256) = 64 AND l.sha256 = d.sha256 COLLATE NOCASE",
        [download_id], |r| Ok((r.get(0)?, VerifiedArchive {
            download_id, resumed, dest: r.get(1)?, sha256: r.get(2)?, staging: r.get(3)?,
        })),
    ).optional()?;
    drop(conn);
    if let Some((id, archive)) = library.filter(|(_, a)| crate::extract::automatic_archive(&a.dest)) {
        let owner = core.clone();
        tauri::async_runtime::spawn(async move {
            // Failure to reserve an already-queued archive leaves the request
            // untouched; only the reserved job can consume it.
            if let Err(e) = extract_file_mode(&owner, id, None, None, Some(archive)).await {
                log::warn!("could not automatically extract archive {id}: {e}");
            }
        });
    }
    Ok(())
}

async fn extract_queued(
    core: &std::sync::Arc<Core>,
    id: i64, password: Option<String>, delete: Option<bool>,
    job: crate::activity::Running, name: String, automatic: Option<VerifiedArchive>,
) -> Result<crate::extract::Outcome> {
    let _turn = EXTRACT_QUEUE.lock().await;
    let request = automatic.as_ref().map(|a| (a.download_id, a.staging.clone()));
    let job = std::sync::Arc::new(job);
    let result = extract_inner(core, id, password, delete, job.clone(), &name, automatic).await;
    if let Some((download_id, staging)) = request {
        // A normal attempt has an outcome (including failure/needs password).
        // Keep the reservation until the request is consumed. Closing before
        // that point leaves a pending row for the next launch.
        if let Err(e) = core.db.conn().and_then(|conn| {
            // Clearing a download can free its integer id for a new job.
            // The unique staging directory also has to identify this attempt.
            conn.execute(
                "DELETE FROM archive_download_requests WHERE download_id = ?1 AND staging = ?2",
                params![download_id, staging],
            )?;
            Ok(())
        }) {
            log::warn!("download {download_id}: could not finish extraction request: {e}");
        }
    }
    let msg = match &result {
        Ok(crate::extract::Outcome::Done { files, archive_deleted, .. }) => {
            if *archive_deleted { format!("Extracted {files} files from {name} and deleted it") }
            else { format!("Extracted {files} files from {name}") }
        }
        Ok(crate::extract::Outcome::NeedsPassword { .. }) => format!("{name} needs a password"),
        Err(e) => format!("Couldn't extract {name}: {e}"),
    };
    core.emit_job("extract", format!("extract:{id}"), msg, true);
    if matches!(result, Ok(crate::extract::Outcome::Done { .. })) {
        crate::hydrus_push::archive_changed(core, id);
    }
    result
}

async fn extract_inner(
    core: &std::sync::Arc<Core>,
    id: i64, password: Option<String>, delete: Option<bool>,
    job: std::sync::Arc<crate::activity::Running>, name: &str, automatic: Option<VerifiedArchive>,
) -> Result<crate::extract::Outcome> {
    job.archive_phase(name, "Preparing");
    let dest = crate::media::dest_for_id(core, id).ok_or(crate::error::Error::NotFound)?;
    if let Some(expected) = &automatic {
        let conn = core.db.conn()?;
        let (sha, md5, filename, site, service, creator): (String, Option<String>, String, String, String, String) =
            conn.query_row("SELECT sha256, md5, name, site, service, creator_id FROM library_files
                WHERE id = ?1 AND extracted_to IS NULL AND missing_at IS NULL AND quality IS NULL AND revision IS NULL
                  AND EXISTS(SELECT 1 FROM archive_download_requests WHERE download_id = ?2 AND staging = ?3)",
                params![id, expected.download_id, expected.staging],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?;
        drop(conn);
        if expected.dest != dest || !expected.sha256.eq_ignore_ascii_case(&sha) {
            return Err(crate::error::Error::other("The library archive changed after downloading"));
        }
        if core.blocked_download(Some(&sha), md5.as_deref(), &filename, (&site, &service, &creator)).is_some() {
            return Err(crate::error::Error::other("The archive is blocked"));
        }
    }
    let automatic_output = automatic.is_some();
    let automatic_delete = automatic_output && core.settings().delete_archives_after_extract;
    if let Some(expected) = automatic.as_ref().filter(|a| a.resumed || automatic_delete) {
        let expected_dest = PathBuf::from(&expected.dest);
        let expected_sha = expected.sha256.clone();
        let exact = tokio::task::spawn_blocking(move || {
            std::fs::symlink_metadata(&expected_dest).is_ok_and(|m| m.is_file())
                && crate::download::sha256_of(&expected_dest)
                    .is_ok_and(|sha| expected_sha.eq_ignore_ascii_case(&sha))
        }).await.map_err(|e| crate::error::Error::other(e.to_string()))?;
        if !exact {
            return Err(crate::error::Error::other("The archive changed on disk after downloading"));
        }
    }
    let mut passwords: Vec<String> = password
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    let from_text = core.post_passwords_for_file(id)?;
    // The password the site keeps for this very archive (Kemono/Coomer's
    // file API, or what users entered on Pawchive) costs a request: asked
    // first only when the post's text has no password, else only when the
    // text's passwords don't open it (a wrong one fails within a moment,
    // and one password often opens all of a post's archives).
    let ask_site_first = from_text.is_empty();
    if ask_site_first {
        if let Some(p) = core.site_archive_password(id).await {
            if !passwords.contains(&p) {
                passwords.push(p);
            }
        }
    }
    for p in from_text {
        if !passwords.contains(&p) {
            passwords.push(p);
        }
    }
    let path = std::path::PathBuf::from(&dest);
    let core2 = core.clone();
    let tries = passwords.clone();
    let work = job.clone();
    let title = name.to_owned();
    let result = tokio::task::spawn_blocking(move || extract_and_index(&core2, id, &path, &tries, &work, &title, automatic_output, automatic_delete))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?;
    let result = match result {
        Ok(crate::extract::Outcome::NeedsPassword { tried }) if !ask_site_first => {
            job.archive_phase(name, "Preparing");
            match core.site_archive_password(id).await {
                Some(p) if !passwords.contains(&p) => {
                    let path = std::path::PathBuf::from(&dest);
                    let core2 = core.clone();
                    let work = job.clone();
                    let title = name.to_owned();
                    tokio::task::spawn_blocking(move || {
                        extract_and_index(&core2, id, &path, &[p], &work, &title, automatic_output, automatic_delete).map(|o| match o {
                            crate::extract::Outcome::NeedsPassword { tried: t } => {
                                crate::extract::Outcome::NeedsPassword { tried: tried + t }
                            }
                            done => done,
                        })
                    })
                    .await
                    .map_err(|e| crate::error::Error::other(e.to_string()))?
                }
                _ => Ok(crate::extract::Outcome::NeedsPassword { tried }),
            }
        }
        r => r,
    };
    // Where it went, and (Settings) delete the archive now that it's out.
    let result = match result {
        Ok(crate::extract::Outcome::Done {
            dest,
            files,
            password,
            ..
        }) => {
            let delete = delete.unwrap_or_else(|| core.settings().delete_archives_after_extract);
            let archive_deleted = if let Some(expected) = automatic.filter(|_| automatic_delete) {
                let owner = core.clone();
                let folder = dest.clone();
                tokio::task::spawn_blocking(move || finish_automatic_extract(&owner, id, &folder, &expected))
                    .await
                    .map_err(|e| crate::error::Error::other(e.to_string()))?
            } else {
                core.after_extract(id, &dest, delete && !automatic_output)
            }.unwrap_or_else(|e| {
                log::warn!("after extracting archive {id}: {e}");
                false
            });
            if core.settings().warm_extracted_thumbnails {
                job.archive_phase(name, "Generating thumbnails");
                crate::media::warm_extracted_thumbnails(core, id, Path::new(&dest), &job).await;
            }
            Ok(crate::extract::Outcome::Done {
                dest,
                files,
                password,
                archive_deleted,
                member_hashes: None,
            })
        }
        r => r,
    };
    // Keep the password that worked, wherever it came from.
    if let Ok(crate::extract::Outcome::Done {
        password: Some(p), ..
    }) = &result
    {
        if let Err(e) = core.remember_archive_password(id, p) {
            log::warn!("saving the password of archive {id}: {e}");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use r2d2_sqlite::rusqlite::params;

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;

    #[test]
    fn loose_files_link_to_the_archive_that_bundles_them() {
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        );
        // Two posts with loose images, a third with the bundle, extracted
        // earlier (folder named after the zip, next to it).
        let files = [
            ("p1", "a.png", b"image A".as_slice()),
            ("p2", "b.png", b"image B".as_slice()),
            ("p2", "c.png", b"not in the zip".as_slice()),
            ("p3", "Pack.zip", b"zip bytes".as_slice()),
        ];
        let conn = db.conn().unwrap();
        for (i, (post, name, bytes)) in files.iter().enumerate() {
            let dir = tmp.join(post);
            std::fs::create_dir_all(&dir).unwrap();
            let dest = dir.join(name);
            std::fs::write(&dest, bytes).unwrap();
            conn.execute(
                "INSERT INTO library_files (id, site, service, creator_id, post_id, url, dest, name, size, completed_at)
                 VALUES (?1, 'pawchive', 'patreon', 'c', ?2, ?3, ?4, ?5, ?6, 0)",
                params![i as i64 + 1, post, format!("https://x/{name}"), dest.to_string_lossy(), name, bytes.len() as i64],
            )
            .unwrap();
        }
        drop(conn);
        let pack = tmp.join("p3/Pack");
        std::fs::create_dir_all(pack.join("sub")).unwrap();
        std::fs::write(pack.join("a.png"), b"image A").unwrap();
        std::fs::write(pack.join("sub/b.png"), b"image B").unwrap();
        std::fs::write(pack.join("extra.png"), b"only in the zip").unwrap();

        // Opening the archive's post indexes the earlier extraction.
        let l = super::post_links(&core, "pawchive", "patreon", "c", "p3").unwrap();
        assert_eq!(l.archives.len(), 1);
        let a = &l.archives[0];
        assert_eq!((a.archive_id, a.members, a.matched), (4, 3, 2));

        // Legacy cross-links can be indexed from a sibling folder, but
        // the viewer serves members only after the extraction is recorded.
        assert!(super::extracted_details(&core, a.archive_id, "sub/b.png").is_err());
        assert!(!core.after_extract(a.archive_id, &pack.to_string_lossy(), false).unwrap());
        let member = super::extracted_details(&core, 4, "sub/b.png").unwrap();
        assert_eq!(member.size, 7);
        assert_eq!(member.matching_files, Some(1));
        assert_eq!(member.sha256, Some(crate::download::sha256_of(&pack.join("sub/b.png")).unwrap()));
        let unmatched = super::extracted_details(&core, 4, "extra.png").unwrap();
        assert_eq!(unmatched.matching_files, Some(0));
        let mut posts: Vec<_> = a
            .posts
            .iter()
            .map(|p| (p.post_id.as_str(), p.files))
            .collect();
        posts.sort();
        assert_eq!(posts, vec![("p1", 1), ("p2", 1)]);

        let l = super::post_links(&core, "pawchive", "patreon", "c", "p2").unwrap();
        assert_eq!(l.files.len(), 1, "only b.png is in the zip");
        let refs = &l.files[&2];
        assert_eq!(
            (
                refs[0].archive_id,
                refs[0].name.as_str(),
                refs[0].post_id.as_str()
            ),
            (4, "Pack.zip", "p3")
        );
        assert!(tmp.join("p2/b.png").exists(), "nothing is deleted");

        // A same-length external edit must not keep the old cached matches.
        let changed_path = pack.join("sub/b.png");
        let before = std::fs::metadata(&changed_path).unwrap().modified().unwrap();
        std::fs::write(&changed_path, b"not PNG").unwrap();
        std::fs::File::options().write(true).open(&changed_path).unwrap().set_times(
            std::fs::FileTimes::new().set_modified(before - std::time::Duration::from_secs(60)),
        ).unwrap();
        let changed = super::extracted_details(&core, 4, "sub/b.png").unwrap();
        assert_eq!(changed.size, member.size);
        assert_eq!((changed.sha256, changed.md5, changed.matching_files), (None, None, None));
    }

    #[test]
    fn the_password_that_worked_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        std::fs::create_dir_all(tmp.join("post")).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        );
        let zip = tmp.join("post/Bonus.zip");
        std::fs::write(&zip, b"zip").unwrap();
        std::fs::write(
            tmp.join("post/post.json"),
            br#"{"id":"p1","passwords":["fromtext"]}"#,
        )
        .unwrap();
        db.conn()
            .unwrap()
            .execute(
                "INSERT INTO library_files (id, site, service, creator_id, post_id, url, dest, name, size, completed_at)
                 VALUES (7, 'pawchive', 'patreon', 'c', 'p1', 'https://x/Bonus.zip', ?1, 'Bonus.zip', 3, 0)",
                [zip.to_string_lossy()],
            )
            .unwrap();
        core.remember_archive_password(7, "fromsite").unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(tmp.join("post/post.json")).unwrap()).unwrap();
        assert_eq!(v["passwords"], serde_json::json!(["fromtext", "fromsite"]));
        assert_eq!(v["archivePasswords"]["Bonus.zip"], "fromsite");
        // Other archives of the post try it too.
        assert!(core
            .post_passwords_for_file(7)
            .unwrap()
            .contains(&"fromsite".to_string()));
    }

    #[test]
    fn automatic_extract_honors_delete_and_preserves_failed_or_changed_input() {
        use std::io::Write;
        let app = tauri::test::mock_app();
        for (delete, payload, changed, removed, resumed) in [
            (true, true, false, true, false), (false, true, false, false, false),
            (true, false, false, false, false), (true, true, true, false, false),
            (false, true, false, false, true), (false, true, true, false, true),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let tmp = temp.path();
            let db = Db::open(&tmp.join("t.db")).unwrap();
            let core = Arc::new(Core::new(
                app.handle().clone(), db.clone(), Arc::new(Http::new(db.clone()).unwrap()),
                Settings { delete_archives_after_extract: delete, ..Settings::default() },
                crate::storage::Dirs::for_test(tmp),
            ));
            let zip = tmp.join("archive.zip");
            if payload {
                let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
                writer.start_file("hello.txt", zip::write::SimpleFileOptions::default()).unwrap();
                writer.write_all(b"synthetic example").unwrap();
                writer.finish().unwrap();
            } else {
                std::fs::write(&zip, b"invalid zip").unwrap();
            }
            let sha = if changed { "a".repeat(64) } else { crate::download::sha256_of(&zip).unwrap() };
            let original = std::fs::read(&zip).unwrap();
            let conn = db.conn().unwrap();
            conn.execute(
                "INSERT INTO library_files (id,site,service,creator_id,post_id,url,dest,name,completed_at,sha256)
                 VALUES (1,'cumst','patreon','c','p','https://example.invalid/archive.zip',?1,'archive.zip',0,?2)",
                params![zip.to_string_lossy(), sha],
            ).unwrap();
            // This is the library identity and successful download row
            // handed off by the Download and extract button's completion.
            conn.execute(
                "INSERT INTO downloads (id,site,service,creator_id,creator_name,post_id,url,dest,name,status,created_at,updated_at,sha256,preserve_existing)
                 VALUES (1,'cumst','patreon','c','C','p','https://example.invalid/archive.zip',?1,'archive.zip','done',0,0,?2,1)",
                params![zip.to_string_lossy(), sha],
            ).unwrap();
            conn.execute("INSERT INTO archive_download_requests (download_id, staging) VALUES (1, 'fixture-staging')", []).unwrap();
            drop(conn);
            if resumed {
                let reservation = crate::activity::start_archive(1, "archive.zip").unwrap();
                super::after_archive_download(&core, 1).unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while Arc::strong_count(&core) > 1 {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(db.conn().unwrap().query_row(
                    "SELECT EXISTS(SELECT 1 FROM archive_download_requests WHERE download_id = 1)",
                    [], |r| r.get::<_, bool>(0),
                ).unwrap(), "a refused reservation cannot consume the request");
                drop(reservation);
                super::resume_archive_downloads(&core).unwrap();
            } else {
                super::after_archive_download(&core, 1).unwrap();
            }
            // The queued job owns an extra Core reference until completion,
            // including failure where no extracted_to write is expected.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while Arc::strong_count(&core) > 1 {
                assert!(std::time::Instant::now() < deadline, "extraction did not finish");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let (dest, folder): (String, Option<String>) = db.conn().unwrap().query_row(
                "SELECT dest, extracted_to FROM library_files WHERE id = 1", [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ).unwrap();
            assert_eq!(folder.is_some(), payload && !changed);
            assert!(!db.conn().unwrap().query_row(
                "SELECT EXISTS(SELECT 1 FROM archive_download_requests WHERE download_id = 1)",
                [], |r| r.get::<_, bool>(0),
            ).unwrap(), "a finished attempt consumes the request");
            if let Some(folder) = &folder {
                // Simulate an exit after the result reached the library but
                // before the corresponding request could be consumed.
                db.conn().unwrap().execute(
                    "INSERT INTO archive_download_requests (download_id, staging) VALUES (1, 'fixture-staging')", [],
                ).unwrap();
                super::resume_archive_downloads(&core).unwrap();
                assert_eq!(Arc::strong_count(&core), 1, "a recorded extraction must not be repeated");
                assert_eq!(std::fs::read(std::path::Path::new(folder).join("hello.txt")).unwrap(), b"synthetic example");
            }
            if removed {
                assert!(!zip.exists());
                assert_eq!(Some(&dest), folder.as_ref());
            } else {
                assert_eq!(std::fs::read(&zip).unwrap(), original);
                assert_eq!(dest, zip.to_string_lossy());
            }
        }
    }

    #[test]
    fn archive_deleted_after_extracting_still_counts_as_downloaded() {
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        std::fs::create_dir_all(tmp.join("post/Set")).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        );
        let conn = db.conn().unwrap();
        for (id, name) in [(1, "Set.part1.rar"), (2, "Set.part2.rar"), (3, "keep.jpg")] {
            let dest = tmp.join("post").join(name);
            std::fs::write(&dest, b"data").unwrap();
            conn.execute(
                "INSERT INTO library_files (id, site, service, creator_id, post_id, url, dest, name, size, completed_at)
                 VALUES (?1, 'pawchive', 'patreon', 'c', 'p', ?2, ?3, ?2, 4, 0)",
                params![id, name, dest.to_string_lossy()],
            )
            .unwrap();
        }
        drop(conn);
        let folder = tmp.join("post/Set").to_string_lossy().into_owned();
        assert!(core.after_extract(1, &folder, true).unwrap());
        assert!(
            !tmp.join("post/Set.part1.rar").exists() && !tmp.join("post/Set.part2.rar").exists()
        );
        assert!(tmp.join("post/keep.jpg").exists());
        let local = core
            .local_files(crate::sites::SiteId::Pawchive, "patreon", "c", "p")
            .unwrap();
        assert_eq!(local.len(), 3, "both volumes still count as downloaded");
        let rar = local.iter().find(|f| f.id == 1).unwrap();
        assert_eq!(
            (rar.dest.as_str(), rar.extracted_to.as_deref()),
            (folder.as_str(), Some(folder.as_str()))
        );
        // Not served as a file.
        assert!(crate::media::dest_for_id(&core, 1).is_none());
    }
}
