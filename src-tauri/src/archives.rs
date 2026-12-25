//! Matching extracted archives to the creator's loose files.
//!
//! Creators often post images one by one and later release them all again in
//! a zip. When an archive is extracted, every file in it is hashed and kept in
//! `archive_files`; any library file of the same creator with the same sha256
//! is then known to be in that archive. Fresh extractions may store matching
//! bytes using independent hard-linked paths; merely indexing old folders is read-only.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::core::Core;
use crate::error::{Error, Result};

// Serialise index replacement and individual member removal. No lock is held
// while the archive is unpacking.
static MEMBER_INDEX: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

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
    let hashes: Option<(String, Option<String>)> = conn.query_row(
        "SELECT sha256, md5 FROM archive_files WHERE archive_id = ?1 AND rel_path = ?2 AND size = ?3 AND mtime_ns = ?4",
        params![archive_id, rel, size as i64, member_mtime(&meta)], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?;
    let (sha256, member_md5) = hashes.map_or((None, None), |(sha, md5)| (Some(sha), md5));
    let (md5, matching_files) = if let Some(sha) = sha256.as_deref() {
        let (md5, count): (Option<String>, i64) = conn.query_row(
            "SELECT CASE WHEN COUNT(DISTINCT lower(md5)) = 1 THEN MIN(lower(md5)) END, COUNT(DISTINCT dest) FROM library_files
             WHERE sha256 IN (?1, upper(?1)) AND missing_at IS NULL AND extracted_to IS NULL AND dest NOT IN (?2, ?3)",
            params![sha, path, resolved.to_string_lossy()], |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        (member_md5.or(md5), Some(count))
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
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            walk(&p, base, out);
        } else if kind.is_file() {
            if let Ok(rel) = p.strip_prefix(base) {
                out.push((rel.to_string_lossy().replace('\\', "/"), p));
            }
        }
    }
}

/// Mutation targets must be real members, not an absolute path, traversal or
/// a symbolic link to another file (even within the archive).
fn member_for_removal(folder: &Path, rel: &str) -> Result<PathBuf> {
    let relative = Path::new(rel);
    if relative.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return Err(Error::NotFound);
    }
    let (path, resolved) = crate::media::checked_member_paths(folder, rel).ok_or(Error::NotFound)?;
    let mut cursor = folder.to_path_buf();
    for component in relative.components() {
        cursor.push(component);
        if std::fs::symlink_metadata(&cursor)?.file_type().is_symlink() {
            return Err(Error::NotFound);
        }
    }
    if resolved != folder.canonicalize()?.join(relative) || !std::fs::symlink_metadata(&path)?.is_file() {
        return Err(Error::NotFound);
    }
    Ok(resolved)
}

pub fn remove_member(core: &Core, id: i64, rel: &str, blacklist: bool) -> Result<()> {
    let _index = MEMBER_INDEX.lock();
    if crate::activity::archive_busy(id) {
        return Err(Error::other("Wait for the archive extraction to finish"));
    }
    let folder = crate::media::extracted_folder_of(core, id).ok_or(Error::NotFound)?;
    let path = member_for_removal(&folder, rel)?;
    let meta = std::fs::metadata(&path)?;
    let mut conn = core.db.conn()?;
    let hashes = if blacklist {
        let cached: Option<(String, String)> = conn.query_row(
            "SELECT sha256, md5 FROM archive_files WHERE archive_id=?1 AND rel_path=?2
             AND size=?3 AND mtime_ns=?4 AND md5 IS NOT NULL",
            params![id, rel, meta.len() as i64, member_mtime(&meta)], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        Some(match cached {
            Some(h) => h,
            None => crate::download::hashes_of(&path)?,
        })
    } else { None };
    // Reject a member that changed during hashing, and never delete the archive
    // or use its download URL as the member's blacklist identity.
    let current = std::fs::metadata(&path)?;
    if current.len() != meta.len() || current.modified()? != meta.modified()? {
        return Err(Error::other("The extracted file changed; reopen it and try again"));
    }
    let tx = conn.write_transaction()?;
    if !tx.query_row("SELECT EXISTS(SELECT 1 FROM library_files WHERE id=?1 AND extracted_to=?2)",
        params![id, folder.to_string_lossy()], |r| r.get::<_, bool>(0))? {
        return Err(Error::other("The archive folder changed; reopen it and try again"));
    }
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM library_files WHERE dest=?1 COLLATE NOCASE AND id<>?2)",
        params![folder.join(rel).to_string_lossy(), id], |r| r.get::<_, bool>(0))? {
        return Err(Error::other("This member is also a saved library file; remove that copy from the library instead"));
    }
    if let Some((sha, md5)) = hashes {
        tx.execute(
            "INSERT INTO blocked_files(sha256, name, site, service, creator_id, post_id, source, added_at, md5)
             SELECT ?2, ?3, site, service, creator_id, post_id, 'you', ?4, ?5 FROM library_files WHERE id=?1
             ON CONFLICT(sha256) DO UPDATE SET source='you', md5=excluded.md5",
            params![id, sha, rel, crate::db::now(), md5],
        )?;
        tx.execute("DELETE FROM downloads WHERE status IN ('queued','failed','paused')
                    AND (sha256=?1 COLLATE NOCASE OR md5=?2 COLLATE NOCASE)", params![sha, md5])?;
    }
    std::fs::remove_file(member_for_removal(&folder, rel)?)?;
    tx.execute("DELETE FROM archive_files WHERE rel_path=?2 AND (archive_id=?1
                 OR archive_id IN (SELECT id FROM library_files WHERE extracted_to=?3))",
        params![id, rel, folder.to_string_lossy()])?;
    tx.commit()?;
    drop(conn);
    use tauri::Emitter;
    let _ = core.app.emit("downloads-changed", ());
    Ok(())
}

/// Hash every file in `folder` (the extracted archive `archive_id`) and
/// record them, then hash the creator's files that could match. Blocking.
pub fn index(core: &Core, archive_id: i64, folder: &Path) -> Result<usize> {
    index_members(core, archive_id, folder, None, false).map(|(kept, _)| kept)
}

/// A reachable indexed archive member can supply the same bytes for a
/// future download. The stored hash selects candidates; verify full bytes.
pub(crate) fn verified_member_copy(core: &Core, sha: &str, except: Option<&Path>) -> Result<Option<PathBuf>> {
    let conn = core.db.conn()?;
    let rows: Vec<(String, String)> = conn.prepare_cached(
        "SELECT a.extracted_to,m.rel_path FROM archive_files m JOIN library_files a ON a.id=m.archive_id
         WHERE m.sha256 IN (lower(?1),upper(?1)) AND a.extracted_to IS NOT NULL AND a.extracted_missing_at IS NULL",
    )?.query_map([sha], |r| Ok((r.get(0)?,r.get(1)?)))?
      .collect::<r2d2_sqlite::rusqlite::Result<_>>()?;
    drop(conn);
    let root = core.download_root();
    Ok(rows.into_iter().find_map(|(folder,rel)| {
        let path = member_for_removal(Path::new(&folder),&rel).ok()?;
        (except != Some(path.as_path())
            && crate::download::managed_file(&root,&path)
            && crate::download::sha256_of(&path).is_ok_and(|h|h.eq_ignore_ascii_case(sha)))
            .then_some(path)
    }))
}

/// Preserve a fresh member's own pathname and independently removable link.
/// Unsupported volumes, changed bytes or failed promotion leave the member
/// intact. Never do this while indexing a previously extracted folder.
fn link_member(core: &Core, source: &Path, destination: &Path, sha: &str, size: i64, mtime: Option<i64>) -> Option<Option<i64>> {
    let root = core.download_root();
    if !crate::download::managed_file(&root,destination) || !crate::download::managed_file(&root,source) {
        return None;
    }
    let hold = tempfile::Builder::new().prefix(".argonaut-member-").tempdir_in(destination.parent()?).ok()?;
    let link = hold.path().join("member");
    std::fs::hard_link(source,&link).ok()?;
    let meta = std::fs::symlink_metadata(destination).ok()?;
    if !meta.is_file() || meta.len() as i64 != size || member_mtime(&meta) != mtime
        || !crate::download::sha256_of(destination).is_ok_and(|h|h==sha)
        || !crate::download::sha256_of(&link).is_ok_and(|h|h==sha) { return None; }
    let linked_meta = std::fs::metadata(&link).ok()?;
    std::fs::rename(&link,destination).ok()?;
    Some(member_mtime(&linked_meta))
}

fn index_members(
    core: &Core,
    archive_id: i64,
    folder: &Path,
    member_hashes: Option<crate::extract::MemberHashes>,
    fresh: bool,
) -> Result<(usize, usize)> {
    let _index = MEMBER_INDEX.lock();
    let mut files = Vec::new();
    walk(folder, folder, &mut files);
    // Reuse hashes calculated while ZIP members were written. Other formats
    // need the existing indexing read; calculate both hashes in that pass.
    let mut rows = if let Some(rows) = matched_member_rows(&files, member_hashes) {
        rows
    } else {
        let mut rows = Vec::with_capacity(files.len());
        for (rel, path) in files {
            let row = (|| -> Result<_> {
                let meta = std::fs::metadata(&path)?;
                let (sha, md5) = crate::download::hashes_of(&path)?;
                Ok((rel, meta.len() as i64, sha, md5, member_mtime(&meta)))
            })();
            match row {
                Ok(row) => rows.push(row),
                Err(e) if fresh => return Err(e),
                Err(_) => {}
            }
        }
        rows
    };
    // Hash independent files before taking the commit lock.
    let _save = fresh.then(|| core.content_commit.blocking_lock());
    let mut conn = core.db.conn()?;
    let mut blocked = 0;
    if fresh {
        let (site, service, creator): (String, String, String) = conn.query_row(
            "SELECT site, service, creator_id FROM library_files WHERE id=?1",
            [archive_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        // Only prune a newly extracted, app-owned folder. Merely opening an
        // old archive to build its index must never delete existing files.
        let mut kept = Vec::with_capacity(rows.len());
        for row in rows {
            let (rel, size, sha, md5, mtime) = &row;
            if core.blocked_download_on(&conn, Some(sha), Some(md5), rel, (&site, &service, &creator)).is_some() {
                let path = member_for_removal(folder, rel)?;
                let meta = std::fs::metadata(&path)?;
                if meta.len() as i64 != *size || member_mtime(&meta) != *mtime {
                    return Err(Error::other("An extracted member changed during indexing; kept the archive"));
                }
                std::fs::remove_file(path)?;
                blocked += 1;
            } else {
                kept.push(row);
            }
        }
        rows = kept;
        // Fresh archive output is eligible for hard links to a verified
        // loose file, earlier extraction, or earlier member. The library
        // retains the full relative path and no existing file is moved.
        drop(conn);
        let mut local: HashMap<String,PathBuf> = HashMap::new();
        for (rel,size,sha,md5,mtime) in &mut rows {
            let Ok(path) = member_for_removal(folder,rel) else { continue };
            let matched = local.get(sha).cloned()
                .or_else(|| crate::download::verified_library_copy(core,Some(sha),Some(md5),Some(&path))
                    .ok().flatten().map(|(d,_,_)|PathBuf::from(d)))
                .or_else(|| verified_member_copy(core,sha,Some(&path)).ok().flatten());
            if let Some(source) = matched {
                if let Some(new_mtime) = link_member(core,&source,&path,sha,*size,*mtime) { *mtime = new_mtime; }
            }
            local.entry(sha.clone()).or_insert(path);
        }
        conn = core.db.conn()?;
    }
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM archive_files WHERE archive_id = ?1", [archive_id])?;
    {
        let mut st = tx.prepare(
            "INSERT OR REPLACE INTO archive_files (archive_id, rel_path, size, sha256, md5, mtime_ns)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for (rel, size, sha, md5, mtime) in &rows {
            if *size > 0 { st.execute(params![archive_id, rel, size, sha, md5, mtime])?; }
        }
    }
    let indexed = rows.iter().filter(|r| r.1 > 0).count();
    tx.commit()?;
    drop(conn);
    drop(_save);
    hash_candidates(core, archive_id, None)?;
    Ok((indexed, blocked))
}

pub(crate) fn member_mtime(meta: &std::fs::Metadata) -> Option<i64> {
    i64::try_from(meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos()).ok()
}

fn matched_member_rows(
    files: &[(String, std::path::PathBuf)],
    member_hashes: Option<crate::extract::MemberHashes>,
) -> Option<Vec<(String, i64, String, String, Option<i64>)>> {
    let mut hashes = member_hashes?;
    if files.len() != hashes.len() { return None; }
    let mut rows = Vec::with_capacity(files.len());
    for (rel, path) in files {
        let (size, sha, md5) = hashes.remove(rel)?;
        let meta = std::fs::metadata(path).ok()?;
        if size != meta.len() { return None; }
        rows.push((rel.clone(), size as i64, sha, md5, member_mtime(&meta)));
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
        .filter(|(_, n, _)| crate::extract::is_archive(Path::new(n))
            && !crate::extract::split_part(n).is_some_and(|(_, _, part)| part > 1))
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

#[derive(Clone)]
struct SplitVolume {
    id: i64,
    number: u32,
    name: String,
    dest: PathBuf,
    sha: Option<String>,
}

/// Split parts are identified by the *original* attachment name and exact
/// post/revision, never by a numeric prefix invented by the download template.
fn split_members(core: &Core, id: i64) -> Result<Option<(String, &'static str, Vec<SplitVolume>, u32)>> {
    let conn = core.db.conn()?;
    let (name, site, service, creator, post, revision, quality): (String, String, String, String, String, Option<String>, Option<String>) =
        conn.query_row("SELECT name,site,service,creator_id,post_id,revision,quality FROM library_files WHERE id=?1",
            [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)))?;
    let split_zip_notice = || Error::other("This is a disk-spanned ZIP (.z01 + .zip). Its volumes are grouped, but extraction requires a multi-disk ZIP reader.");
    if crate::extract::spanned_zip_part(&name).is_some() { return Err(split_zip_notice()); }
    if let Some(stem) = crate::extract::spanned_zip_stem(&name) {
        let mut query = conn.prepare("SELECT name FROM library_files WHERE site=?1 AND service=?2 AND creator_id=?3 AND post_id=?4 AND revision IS ?5")?;
        let rows = query.query_map(params![site,service,creator,post,revision], |r| r.get::<_,String>(0))?;
        for row in rows {
            if crate::extract::spanned_zip_part(&row?).is_some_and(|(base,_)| base.eq_ignore_ascii_case(stem)) { return Err(split_zip_notice()); }
        }
        if revision.is_none() {
            if let Ok(site) = crate::sites::SiteId::parse(&site) {
                if let Some(p) = Core::cached_post_on(&conn, site, &service, &creator, &post)? {
                    if p.files.iter().any(|f| crate::extract::spanned_zip_part(&f.name).is_some_and(|(base,_)| base.eq_ignore_ascii_case(stem))) {
                        return Err(split_zip_notice());
                    }
                }
            }
        }
    }
    let Some((stem, ext, _)) = crate::extract::split_part(&name) else { return Ok(None) };
    let mut st = conn.prepare("SELECT id,name,dest,sha256 FROM library_files
       WHERE site=?1 AND service=?2 AND creator_id=?3 AND post_id=?4 AND revision IS ?5 AND quality IS ?6")?;
    let rows = st.query_map(params![site,service,creator,post,revision,quality], |r|
        Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<String>>(3)?)))?;
    let mut members = Vec::new();
    for row in rows {
        let (id, name, dest, sha) = row?;
        if let Some((base, format, number)) = crate::extract::split_part(&name) {
            if format == ext && base.eq_ignore_ascii_case(stem) {
                members.push(SplitVolume { id, number, name, dest: PathBuf::from(dest), sha });
            }
        }
    }
    members.sort_by_key(|m| m.number);
    let mut expected = members.last().map_or(1, |m| m.number);
    if revision.is_none() {
        if let Ok(site) = crate::sites::SiteId::parse(&site) {
            if let Some(p) = Core::cached_post_on(&conn, site, &service, &creator, &post)? {
                for f in p.files {
                    if let Some((base, format, n)) = crate::extract::split_part(&f.name) {
                        if format == ext && base.eq_ignore_ascii_case(stem) { expected = expected.max(n); }
                    }
                }
            }
        }
    }
    Ok(Some((stem.to_owned(), ext, members, expected)))
}

/// Reserve one job for the first part. A missing or duplicate number must
/// not result in either a partial extraction or a spurious password prompt.
fn complete_split_members(core: &Core, id: i64) -> Result<Option<(String, &'static str, Vec<SplitVolume>)>> {
    let Some((stem, ext, members, expected)) = split_members(core, id)? else { return Ok(None) };
    if members.len() != expected as usize || members.iter().enumerate().any(|(i,m)| m.number as usize != i+1) {
        return Err(Error::other(format!("Incomplete or ambiguous archive set ({}/{} parts); download every part first", members.len(), expected)));
    }
    Ok(Some((stem, ext, members)))
}

pub(crate) fn split_leader(core: &Core, id: i64) -> Option<i64> {
    let (_, _, members, _) = split_members(core, id).ok()??;
    members.first().map(|m| m.id)
}

struct SplitInput {
    // Temporary, correctly named links to the original downloads. Dropping
    // this directory removes links only; the saved files are never renamed.
    _stage: tempfile::TempDir,
    path: PathBuf,
    output: PathBuf,
    members: Vec<(SplitVolume, PathBuf, std::fs::Metadata)>,
}

fn prepare_split(stem: &str, ext: &str, members: Vec<SplitVolume>) -> Result<SplitInput> {
    let parent = members[0].dest.parent().ok_or(Error::NotFound)?.to_path_buf();
    let base = crate::paths::sanitize(stem);
    let physical_stem = members[0].dest.file_name().and_then(|n| n.to_str())
        .and_then(crate::extract::split_part).map(|(s,_,_)| s.to_owned());
    let stage = tempfile::Builder::new().prefix(".archive-volumes-").tempdir_in(&parent)?;
    let mut resolved = Vec::with_capacity(members.len());
    let joined_path = stage.path().join(format!("set.{ext}"));
    let mut joined = if ext == "rar" { None } else { Some(std::fs::File::create(&joined_path)?) };
    for m in members {
        let mut path = m.dest.clone();
        if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
            // Recover a manually corrected filename only if its contents
            // match the recorded hash; never borrow an unrelated file.
            let candidates = [parent.join(crate::extract::volume_name(&base, ext, m.number)),
                parent.join(crate::extract::volume_name(physical_stem.as_deref().unwrap_or(&base), ext, m.number))];
            path = candidates.into_iter().find(|p| {
                std::fs::symlink_metadata(p).is_ok_and(|meta| meta.is_file()) &&
                m.sha.as_deref().is_some_and(|h| crate::download::sha256_of(p).is_ok_and(|actual| actual.eq_ignore_ascii_case(h)))
            }).ok_or_else(|| Error::other(format!("Missing archive volume {}: {}", m.number, m.name)))?;
        }
        if path.parent() != Some(parent.as_path()) {
            return Err(Error::other("Archive volumes are not in the same download folder"));
        }
        let meta = std::fs::symlink_metadata(&path)?;
        if let Some(out) = joined.as_mut() {
            // Numbered ZIP and 7z volumes are byte slices of one archive.
            std::io::copy(&mut std::fs::File::open(&path)?, out)?;
        } else {
            let staged = stage.path().join(crate::extract::volume_name("set", ext, m.number));
            if std::fs::hard_link(&path, &staged).is_err() {
                // Some network filesystems do not support hard links.
                std::fs::copy(&path, &staged)?;
            }
        }
        resolved.push((m, path, meta));
    }
    drop(joined);
    Ok(SplitInput { path: if ext == "rar" { stage.path().join("set.part1.rar") } else { joined_path }, output: parent.join(format!("{base}.{ext}")),
        _stage: stage, members: resolved })
}

fn finish_split(core: &Core, input: &SplitInput, folder: &str, delete: bool) -> Result<bool> {
    let mut conn = core.db.conn()?;
    let tx = conn.write_transaction()?;
    // Only the tracked, unchanged volumes may be removed. In particular do
    // not delete a different copy from another post by matching its name.
    let mut remove = delete && Path::new(folder).is_dir();
    for (m, path, meta) in &input.members {
        if !tx.query_row("SELECT EXISTS(SELECT 1 FROM library_files WHERE id=?1 AND dest=?2)",
            params![m.id,m.dest.to_string_lossy()], |r| r.get::<_,bool>(0))? {
            return Err(Error::other("The archive library changed during extraction; kept the volumes"));
        }
        let shared = tx.query_row("SELECT EXISTS(SELECT 1 FROM library_files WHERE dest=?1 COLLATE NOCASE AND id<>?2)",
            params![path.to_string_lossy(),m.id], |r| r.get::<_,bool>(0))?;
        remove &= !shared && std::fs::symlink_metadata(path).is_ok_and(|now|
            now.is_file() && now.len()==meta.len() && now.modified().ok()==meta.modified().ok());
    }
    let mut all_removed = remove;
    for (m, path, _) in &input.members {
        let removed = remove && std::fs::remove_file(path).is_ok();
        all_removed &= removed;
        tx.execute("UPDATE library_files SET extracted_to=?2, extracted_missing_at=NULL, missing_at=NULL,
            dest=?3, size=CASE WHEN ?4 THEN NULL ELSE size END WHERE id=?1",
            params![m.id,folder,if removed { folder.into() } else { path.to_string_lossy() },removed])?;
        if !removed && path != &m.dest {
            tx.execute("UPDATE downloads SET dest=?2 WHERE dest=?1 AND status='done' AND url=(SELECT url FROM library_files WHERE id=?3)",
                params![m.dest.to_string_lossy(),path.to_string_lossy(),m.id])?;
        }
    }
    tx.commit()?;
    Ok(all_removed)
}

fn extract_and_index(
    core: &Core,
    id: i64,
    path: &Path,
    output: &Path,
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
    let mut outcome = crate::extract::extract_with_progress_at(path, output, passwords, automatic, |done, total| {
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
    if let crate::extract::Outcome::Done { dest, member_hashes, files, .. } = &mut outcome {
        job.archive_phase(name, "Indexing");
        match index_members(core, id, Path::new(dest), member_hashes.take(), true) {
            Ok((0, 0)) if require_index => {
                return Err(crate::error::Error::other("No extracted files were indexed; kept the archive"));
            }
            Ok((_, blocked)) => {
                *files = files.saturating_sub(blocked);
                if blocked > 0 { log::info!("Skipped {blocked} blacklisted members in archive {id}"); }
            }
            Err(e) => return Err(e),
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
    let group = complete_split_members(core, id)?;
    let id = group.as_ref().map_or(id, |(_, _, members)| members[0].id);
    let dest = crate::media::dest_for_id(core, id).ok_or(crate::error::Error::NotFound)?;
    let name = std::path::Path::new(&dest)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = group.as_ref().map_or(name, |(stem, ext, _)| format!("{stem}.{ext}"));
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
    let rar = if let Some((stem, ext, members)) = complete_split_members(core, id)? {
        Some(tokio::task::spawn_blocking(move || prepare_split(&stem, ext, members)).await
            .map_err(|e| Error::other(e.to_string()))??)
    } else { None };
    let input = rar.as_ref().map_or_else(|| PathBuf::from(&dest), |r| r.path.clone());
    let output = rar.as_ref().map_or_else(|| PathBuf::from(&dest), |r| r.output.clone());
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
    let path = input.clone();
    let target = output.clone();
    let core2 = core.clone();
    let tries = passwords.clone();
    let work = job.clone();
    let title = name.to_owned();
    let result = tokio::task::spawn_blocking(move || extract_and_index(&core2, id, &path, &target, &tries, &work, &title, automatic_output, automatic_delete))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?;
    let result = match result {
        Ok(crate::extract::Outcome::NeedsPassword { tried }) if !ask_site_first => {
            job.archive_phase(name, "Preparing");
            match core.site_archive_password(id).await {
                Some(p) if !passwords.contains(&p) => {
                    let path = input.clone();
                    let target = output.clone();
                    let core2 = core.clone();
                    let work = job.clone();
                    let title = name.to_owned();
                    tokio::task::spawn_blocking(move || {
                        extract_and_index(&core2, id, &path, &target, &[p], &work, &title, automatic_output, automatic_delete).map(|o| match o {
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
            } else if let Some(input) = rar.as_ref() {
                Ok(finish_split(core, input, &dest, delete)?)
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
    fn split_names_and_temporary_input_preserve_originals() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for ext in ["rar", "zip", "7z"] {
            let members: Vec<_> = (1..=2).map(|n| {
                let name = crate::extract::volume_name("03 MARCH", ext, n);
                let dest = root.join(format!("0{n} {name}"));
                std::fs::write(&dest, [n as u8; 5]).unwrap();
                super::SplitVolume { id: n as i64, number: n, name, dest, sha: None }
            }).collect();
            let input = super::prepare_split("03 MARCH", ext, members.clone()).unwrap();
            assert_eq!(input.output, root.join(format!("03 MARCH.{ext}")));
            if ext == "rar" {
                assert_eq!(std::fs::read(&input.path).unwrap(), [1; 5]);
                assert_eq!(std::fs::read(input.path.with_file_name("set.part2.rar")).unwrap(), [2; 5]);
            } else {
                assert_eq!(std::fs::read(&input.path).unwrap(), [1,1,1,1,1,2,2,2,2,2]);
            }
            drop(input);
            assert!(members.iter().all(|m| m.dest.is_file()));
        }
    }

    #[test]
    fn fresh_archive_members_share_exact_bytes_but_old_indexing_is_read_only() {
        use std::path::Path;
        use r2d2_sqlite::rusqlite::params;
        const ARCHIVE: i64 = 996_418;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("dl");
        std::fs::create_dir_all(&root).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.path().join("test.db")).unwrap();
        let settings = Settings { download_root: root.to_string_lossy().into_owned(), ..Default::default() };
        let core = Core::new(app.handle().clone(),db.clone(),Arc::new(Http::new(db.clone()).unwrap()),settings,
            crate::storage::Dirs::for_test(tmp.path()));
        let loose = root.join("loose.bin");
        let stale = root.join("stale.bin");
        std::fs::write(&loose,b"same bytes").unwrap();
        std::fs::write(&stale,b"other data").unwrap();
        let (sha,md5) = crate::download::hashes_of(&loose).unwrap();
        let zip = root.join("pack.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        use std::io::Write;
        for (name,bytes) in [("sub/a.bin",b"same bytes".as_slice()),("b.bin",b"same bytes".as_slice()),("other.bin",b"other bytes".as_slice())] {
            writer.start_file(name,zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
        let conn = db.conn().unwrap();
        conn.execute("INSERT INTO library_files(id,site,service,creator_id,post_id,url,dest,name,completed_at)
                      VALUES(?1,'pawchive','patreon','c','archive','fixture/archive',?2,'pack.zip',0)",
                      params![ARCHIVE,zip.to_string_lossy()]).unwrap();
        for (i,path) in [stale.clone(),loose.clone()].iter().enumerate() {
            conn.execute("INSERT INTO library_files(site,service,creator_id,post_id,url,dest,name,sha256,md5,completed_at)
                VALUES('pawchive','patreon','c',?1,?1,?2,'loose.bin',?3,?4,0)",
                params![format!("loose{i}"),path.to_string_lossy(),sha,md5]).unwrap();
        }
        drop(conn);
        let crate::extract::Outcome::Done { dest, member_hashes, .. } = crate::extract::extract(&zip,&[]).unwrap() else { panic!() };
        let folder = Path::new(&dest);
        assert_eq!(super::index_members(&core,ARCHIVE,folder,member_hashes,true).unwrap(),(3,0));
        core.after_extract(ARCHIVE,&dest,false).unwrap();
        let member = folder.join("sub/a.bin");
        assert_eq!(std::fs::read(&member).unwrap(),b"same bytes");
        assert_eq!(std::fs::read(folder.join("other.bin")).unwrap(),b"other bytes");
        assert_eq!(std::fs::read(&stale).unwrap(),b"other data");
        #[cfg(unix)] {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(std::fs::metadata(&loose).unwrap().ino(),std::fs::metadata(&member).unwrap().ino());
            assert_eq!(std::fs::metadata(&loose).unwrap().ino(),std::fs::metadata(folder.join("b.bin")).unwrap().ino());
            assert_ne!(std::fs::metadata(&loose).unwrap().ino(),std::fs::metadata(folder.join("other.bin")).unwrap().ino());
        }
        let report = serde_json::to_value(crate::library_verify::preview_duplicates(&core).unwrap()).unwrap();
        assert_eq!(report["verifiedGroups"],1);
        assert_eq!(report["verifiedPaths"],3);
        assert_eq!(report["additionalPaths"],2);
        assert_eq!(report["unavailableOrChanged"],1);
        assert_eq!(report["potentialBytes"],20);
        let src = super::verified_member_copy(&core,&sha,None).unwrap().unwrap();
        assert_eq!(std::fs::read(src).unwrap(),b"same bytes");
        // Unlinking one member doesn't touch either the loose file or the sibling.
        super::remove_member(&core,ARCHIVE,"sub/a.bin",false).unwrap();
        assert!(!member.exists());
        assert_eq!(std::fs::read(&loose).unwrap(),b"same bytes");
        assert_eq!(std::fs::read(folder.join("b.bin")).unwrap(),b"same bytes");
        let old = root.join("old");
        std::fs::create_dir(&old).unwrap();
        let old_member = old.join("old.bin");
        std::fs::write(&old_member,b"same bytes").unwrap();
        super::index(&core,ARCHIVE,&old).unwrap();
        #[cfg(unix)] {
            use std::os::unix::fs::MetadataExt;
            assert_ne!(std::fs::metadata(&old_member).unwrap().ino(),std::fs::metadata(&loose).unwrap().ino());
        }
    }

    #[test]
    fn selected_members_can_be_removed_and_future_extractions_respect_hash_blocks() {
        // The job registry is process-global: other parallel archive tests use ID 1.
        const ARCHIVE_ID: i64 = 996_417;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = tauri::test::mock_app();
        let db = Db::open(&root.join("t.db")).unwrap();
        let core = Core::new(app.handle().clone(), db.clone(),
            Arc::new(Http::new(db.clone()).unwrap()), Settings::default(),
            crate::storage::Dirs::for_test(root));
        let zip = root.join("pack.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        use std::io::Write;
        for (name, bytes) in [("sub/a.txt", b"blocked".as_slice()), ("b.txt", b"keep".as_slice()), ("c.txt", b"booru-blocked".as_slice())] {
            writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
        let conn = db.conn().unwrap();
        conn.execute("INSERT INTO library_files (id, site, service, creator_id, post_id, url, dest, name, completed_at)
             VALUES (?1,'pawchive','patreon','c','p','https://example.invalid/archive',?2,'pack.zip',0)", r2d2_sqlite::rusqlite::params![ARCHIVE_ID, zip.to_string_lossy()]).unwrap();
        drop(conn);
        let crate::extract::Outcome::Done { dest, member_hashes, .. } = crate::extract::extract(&zip, &[]).unwrap() else { panic!() };
        let folder = std::path::Path::new(&dest);
        assert_eq!(super::index_members(&core, ARCHIVE_ID, folder, member_hashes, true).unwrap(), (3, 0));
        core.after_extract(ARCHIVE_ID, &dest, false).unwrap();
        let (sha, md5) = crate::download::hashes_of(&folder.join("sub/a.txt")).unwrap();
        let (_, other_md5) = crate::download::hashes_of(&folder.join("c.txt")).unwrap();
        let loose = root.join("loose-copy.txt");
        std::fs::copy(folder.join("sub/a.txt"), &loose).unwrap();
        assert!(super::remove_member(&core, ARCHIVE_ID, "../loose-copy.txt", true).is_err());
        #[cfg(unix)] {
            std::os::unix::fs::symlink(&loose, folder.join("link.txt")).unwrap();
            assert!(super::remove_member(&core, ARCHIVE_ID, "link.txt", true).is_err());
        }
        super::remove_member(&core, ARCHIVE_ID, "sub/a.txt", true).unwrap();
        assert!(!folder.join("sub/a.txt").exists());
        assert!(zip.exists() && loose.exists() && folder.join("b.txt").exists());
        super::remove_member(&core, ARCHIVE_ID, "b.txt", false).unwrap();
        let conn = db.conn().unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM archive_files WHERE archive_id=?1", [ARCHIVE_ID], |r| r.get::<_,i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT md5 FROM blocked_files WHERE sha256=?1 AND url IS NULL AND source='you'", [&sha], |r| r.get::<_,String>(0)).unwrap(), md5);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM blocked_files", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
        conn.execute("INSERT INTO booru_blocked(booru,post_id,blocked_at,md5) VALUES ('danbooru','1',0,?1)", [&other_md5]).unwrap();
        drop(conn);
        let crate::extract::Outcome::Done { dest: next, member_hashes, .. } = crate::extract::extract(&zip, &[]).unwrap() else { panic!() };
        let next = std::path::Path::new(&next);
        assert_eq!(super::index_members(&core, ARCHIVE_ID, next, member_hashes, true).unwrap(), (1, 2));
        assert!(!next.join("sub/a.txt").exists() && !next.join("c.txt").exists());
        assert!(next.join("b.txt").exists() && folder.join("c.txt").exists());
        // Unblocking allows the exact member to be extracted again.
        core.unblock_file(&sha).unwrap();
        let crate::extract::Outcome::Done { dest: third, member_hashes, .. } = crate::extract::extract(&zip, &[]).unwrap() else { panic!() };
        let third = std::path::Path::new(&third);
        assert_eq!(super::index_members(&core, ARCHIVE_ID, third, member_hashes, true).unwrap(), (2, 1));
        assert!(third.join("sub/a.txt").exists());
        assert!(zip.exists() && loose.exists());
    }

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
