//! "Import then clean up": deleting StashDDL's own copy of files that every
//! Hydrus client they go to has.
//!
//! A file is only deleted when
//! - it was sent to each of its target clients (the sync state is "done"),
//! - each of those clients says, when asked right now, that it has the
//!   file by its SHA-256 (not trashed, not deleted),
//! - the file on disk still hashes to that SHA-256, and
//! - it lies inside StashDDL's download folder (never in Hydrus's storage).
//!
//! The library keeps its record (post, file, hash), so the file still
//! counts as downloaded and plays from Hydrus's storage. Folders left with
//! nothing but link files and the post's .json are removed too.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use r2d2_sqlite::rusqlite::params;
use serde::Serialize;

use crate::core::Core;
use crate::error::Result;
use crate::hydrus::{Api, HydrusClient};

/// Files a folder may still hold and count as empty: link files StashDDL
/// writes, and the post's metadata.
const LEFTOVER_EXTS: &[&str] = &["url", "webloc", "desktop"];
/// Files per lookup.
const CHUNK: usize = 100;

#[derive(Debug, Clone)]
struct Candidate {
    dest: String,
    sha: String,
    size: i64,
    post_id: String,
    service: String,
    clients: Vec<String>,
}

/// id, site, service, creator id, post id, dest, sha256, size
type LibRow = (
    i64,
    String,
    String,
    String,
    String,
    String,
    String,
    Option<i64>,
);

/// What a clean-up would remove (the dry run).
#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupPlan {
    pub files: i64,
    pub bytes: i64,
    pub posts: i64,
    /// A few of the files, for the summary.
    pub sample: Vec<String>,
    /// Target clients that aren't online: their files wait.
    pub offline: Vec<String>,
}

/// What a clean-up did.
#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupResult {
    pub files: i64,
    pub bytes: i64,
    pub folders: i64,
    /// Not deleted: Hydrus didn't confirm it, or the file changed.
    pub kept: i64,
    pub failed: i64,
}

fn ext_of(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Files that are sent and known to be in every target client, by what
/// StashDDL recorded (no Hydrus calls).
fn candidates(core: &Core) -> Result<Vec<Candidate>> {
    let root = core.download_root();
    let clients = core.settings().hydrus.clients;
    // Never touch Hydrus's storage, wherever the download folder is.
    let mut hydrus_dirs: Vec<PathBuf> = Vec::new();
    for c in &clients {
        if let Ok(map) = crate::hydrus_store::folder_map(core, &c.id) {
            hydrus_dirs.extend(map.into_values().map(PathBuf::from));
        }
        hydrus_dirs.extend(c.storage_roots.iter().map(PathBuf::from));
    }
    let resolver = crate::hydrus_push::Targets::load(core);
    let conn = core.db.conn()?;
    let rows: Vec<LibRow> = {
        let mut st = conn.prepare(
            "SELECT id, site, service, creator_id, post_id, dest, sha256, size FROM library_files
             WHERE quality IS NULL AND sha256 IS NOT NULL AND length(sha256) = 64",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?
            .collect::<std::result::Result<_, _>>()?;
        rows
    };
    let mut synced = conn.prepare_cached(
        "SELECT 1 FROM hydrus_sync s JOIN hydrus_files f ON f.client_id = s.client_id
         WHERE s.client_id = ?1 AND s.library_id = ?2 AND s.state = 'done'
           AND f.sha256 = ?3 AND f.state = 'present'",
    )?;
    let mut out = Vec::new();
    for (id, site, service, creator_id, post_id, dest, sha, size) in rows {
        let sha = sha.to_ascii_lowercase();
        if crate::hydrus_push::is_archive(&dest) {
            continue;
        }
        let path = Path::new(&dest);
        if !path.starts_with(&root) || hydrus_dirs.iter().any(|d| path.starts_with(d)) {
            continue;
        }
        let targets = resolver.clients(&site, &service, &creator_id, &post_id);
        if targets.is_empty() {
            continue;
        }
        let all = targets
            .iter()
            .all(|c| synced.exists(params![c.id, id, sha]).unwrap_or(false));
        if !all {
            continue;
        }
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        out.push(Candidate {
            dest,
            sha,
            size: size.unwrap_or(meta.len() as i64),
            post_id,
            service,
            clients: targets.into_iter().map(|c| c.id).collect(),
        });
    }
    Ok(out)
}

fn clients_by_id(core: &Core) -> HashMap<String, HydrusClient> {
    core.settings()
        .hydrus
        .clients
        .into_iter()
        .map(|c| (c.id.clone(), c))
        .collect()
}

/// The dry run: what a clean-up would remove now.
pub fn preview(core: &Core) -> Result<CleanupPlan> {
    let cands = candidates(core)?;
    let by_id = clients_by_id(core);
    let mut plan = CleanupPlan::default();
    let mut posts = HashSet::new();
    let mut offline = BTreeSet::new();
    for c in &cands {
        plan.files += 1;
        plan.bytes += c.size;
        if let Some(dir) = Path::new(&c.dest).parent() {
            posts.insert(dir.to_path_buf());
        }
        if plan.sample.len() < 8 {
            plan.sample.push(c.dest.clone());
        }
        for id in &c.clients {
            if !core.hydrus.is_online(id) {
                if let Some(cl) = by_id.get(id) {
                    offline.insert(cl.name.clone());
                }
            }
        }
    }
    plan.posts = posts.len() as i64;
    plan.offline = offline.into_iter().collect();
    Ok(plan)
}

/// Delete StashDDL's copies Hydrus has, after confirming each one with
/// every target client and re-hashing it. Files of clients that are
/// offline wait for the next run.
pub async fn run(core: &Arc<Core>) -> Result<CleanupResult> {
    let c2 = core.clone();
    let cands = tokio::task::spawn_blocking(move || candidates(&c2))
        .await
        .map_err(|e| crate::error::Error::Other(e.to_string()))??;
    let mut out = CleanupResult::default();
    if cands.is_empty() {
        return Ok(out);
    }
    let by_id = clients_by_id(core);

    // Ask each client about its files right now.
    let mut per_client: HashMap<String, Vec<String>> = HashMap::new();
    for c in &cands {
        for id in &c.clients {
            per_client
                .entry(id.clone())
                .or_default()
                .push(c.sha.clone());
        }
    }
    let mut confirmed: HashMap<String, HashSet<String>> = HashMap::new();
    for (id, hashes) in per_client {
        let Some(client) = by_id.get(&id) else {
            continue;
        };
        if !core.hydrus.is_online(&id) {
            continue;
        }
        let Ok(api) = Api::for_core(core, client) else { continue };
        let set = confirmed.entry(id.clone()).or_default();
        for chunk in hashes.chunks(CHUNK) {
            match api.file_states(chunk).await {
                Ok(states) => {
                    let _ = crate::hydrus_push::record_states(core, &id, &states);
                    set.extend(
                        states
                            .into_iter()
                            .filter(|s| s.state == "present")
                            .map(|s| s.hash),
                    );
                }
                Err(e) => {
                    log::warn!("hydrus {}: clean-up lookup failed: {e}", client.name);
                    break;
                }
            }
        }
    }

    let root = core.download_root();
    let mut dirs: HashMap<PathBuf, BTreeSet<(String, String)>> = HashMap::new();
    for c in cands {
        let ok = c
            .clients
            .iter()
            .all(|id| confirmed.get(id).is_some_and(|s| s.contains(&c.sha)));
        if !ok {
            out.kept += 1;
            continue;
        }
        // The file on disk must still be the one Hydrus has.
        let dest = c.dest.clone();
        let same = tokio::task::spawn_blocking(move || crate::download::sha256_of(Path::new(&dest)))
            .await
            .ok()
            .and_then(|r| r.ok())
            .is_some_and(|h| h == c.sha);
        if !same {
            log::warn!("clean-up: {} changed since it was sent, kept", c.dest);
            out.kept += 1;
            continue;
        }
        let removed = std::fs::remove_file(&c.dest);
        if removed
            .as_ref()
            .map_or_else(|e| e.kind() == std::io::ErrorKind::NotFound, |_| true)
        {
            // Not in the download folder any more: the library counts it
            // from Hydrus.
            if let Ok(conn) = core.db.conn() {
                let _ = conn.execute(
                    "UPDATE library_files SET missing_at = ?2, checked_at = ?2 WHERE dest = ?1",
                    r2d2_sqlite::rusqlite::params![c.dest, crate::db::now()],
                );
            }
        }
        match removed {
            Ok(()) => {
                out.files += 1;
                out.bytes += c.size;
                if let Some(dir) = Path::new(&c.dest).parent() {
                    dirs.entry(dir.to_path_buf()).or_default().insert((c.service, c.post_id));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                log::warn!("clean-up: could not delete {}: {e}", c.dest);
                out.failed += 1;
            }
        }
    }
    if !dirs.is_empty() {
        // Read after Hydrus requests and file checks, not from the earlier
        // candidate snapshot. If the queue cannot be read, keep metadata.
        let pending = core.db.conn().and_then(|conn| Pending::load(&conn, &root));
        match pending {
            Ok(pending) => for (dir, posts) in dirs {
                if posts.is_disjoint(&pending.posts) {
                    let post_ids = posts.into_iter().map(|(_, id)| id).collect();
                    out.folders += tidy(&dir, &root, &post_ids, &pending.folders);
                }
            },
            Err(e) => log::warn!("clean-up: kept post metadata because the queue could not be read: {e}"),
        }
    }
    if out.files > 0 {
        log::info!(
            "clean-up: deleted {} files ({} bytes) Hydrus has, {} folders",
            out.files,
            out.bytes,
            out.folders
        );
    }
    Ok(out)
}

/// Whether a folder holds nothing but link files and post metadata.
fn only_leftovers(dir: &Path, post_ids: &BTreeSet<String>) -> Option<Vec<PathBuf>> {
    let mut files = Vec::new();
    for e in std::fs::read_dir(dir).ok()? {
        let e = e.ok()?;
        let p = e.path();
        if !e.file_type().ok()?.is_file() {
            return None;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let leftover = LEFTOVER_EXTS.contains(&ext_of(&name).as_str())
            || name == "post.json"
            || post_ids
                .iter()
                .any(|id| name == format!("{}.json", crate::paths::sanitize(id)));
        if !leftover {
            return None;
        }
        files.push(p);
    }
    Some(files)
}

#[derive(Default)]
struct Pending {
    posts: BTreeSet<(String, String)>,
    folders: HashSet<PathBuf>,
}

impl Pending {
    fn load(conn: &r2d2_sqlite::rusqlite::Connection, root: &Path) -> Result<Self> {
        let mut pending = Self::default();
        let mut stmt = conn.prepare("SELECT service, post_id, dest FROM downloads WHERE status != 'done'")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            pending.posts.insert((row.get(0)?, row.get(1)?));
            let dest: String = row.get(2)?;
            // A custom path template can put different posts in the same
            // folder. Keep that folder and any parent containing its queue.
            let path = Path::new(&dest);
            for dir in path.ancestors().skip(1).take_while(|d| d.starts_with(root) && *d != root) {
                pending.folders.insert(dir.to_owned());
            }
        }
        Ok(pending)
    }
}

/// Remove `dir` and the folders above it (up to `root`) when only link
/// files and post metadata are left. Returns folders removed.
fn tidy(dir: &Path, root: &Path, post_ids: &BTreeSet<String>, pending: &HashSet<PathBuf>) -> i64 {
    let mut removed = 0;
    let mut d = dir.to_path_buf();
    let mut ids = post_ids.clone();
    while d.starts_with(root) && d != root && !pending.contains(&d) {
        let Some(files) = only_leftovers(&d, &ids) else {
            break;
        };
        for f in files {
            let _ = std::fs::remove_file(f);
        }
        if std::fs::remove_dir(&d).is_err() {
            break;
        }
        removed += 1;
        // Above the post folder only link files count as leftovers.
        ids.clear();
        match d.parent() {
            Some(p) => d = p.to_path_buf(),
            None => break,
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidies_only_leftover_folders() {
        let tmp = std::env::temp_dir().join(format!("stashddl-tidy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let creator = tmp.join("creator");
        let post = creator.join("post");
        let other = creator.join("other");
        std::fs::create_dir_all(&post).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(post.join("123.desktop"), "x").unwrap();
        std::fs::write(post.join("post.json"), "{}").unwrap();
        std::fs::write(other.join("keep.png"), "x").unwrap();
        std::fs::write(creator.join("Name.url"), "x").unwrap();
        let ids: BTreeSet<String> = ["123".to_string()].into();
        // The post folder goes; the creator folder stays (another post is in it).
        assert_eq!(tidy(&post, &tmp, &ids, &HashSet::new()), 1);
        assert!(!post.exists());
        assert!(creator.join("Name.url").exists());
        // Once the other post is gone too, the creator folder goes, but never the root.
        std::fs::remove_file(other.join("keep.png")).unwrap();
        assert_eq!(tidy(&other, &tmp, &BTreeSet::new(), &HashSet::new()), 2);
        assert!(!creator.exists());
        assert!(tmp.exists());
        // A folder with other files stays.
        let p2 = tmp.join("p2");
        std::fs::create_dir_all(&p2).unwrap();
        std::fs::write(p2.join("notes.txt"), "x").unwrap();
        assert_eq!(tidy(&p2, &tmp, &BTreeSet::new(), &HashSet::new()), 0);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn keeps_metadata_until_the_last_queued_file_finishes() {
        let tmp = std::env::temp_dir().join(format!("stashddl-pending-tidy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let post = tmp.join("creator").join("post");
        std::fs::create_dir_all(&post).unwrap();
        std::fs::write(post.join("post.json"), r#"{"password":"fixture"}"#).unwrap();
        std::fs::write(post.join("123.url"), "fixture link").unwrap();
        let db = r2d2_sqlite::rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute(
            "INSERT INTO downloads (site, service, creator_id, creator_name, post_id, url,
                                    dest, name, created_at, updated_at)
             VALUES ('cumst', 'patreon', 'creator', 'Creator', '123', 'file', ?1, 'later.mp4', 0, 0)",
            [post.join("later.mp4").to_string_lossy().as_ref()],
        ).unwrap();
        let ids = ["123".to_string()].into();
        let pending = Pending::load(&db, &tmp).unwrap();
        assert!(pending.posts.contains(&("patreon".into(), "123".into())));
        assert_eq!(tidy(&post, &tmp, &ids, &pending.folders), 0);
        assert!(post.join("post.json").exists());
        assert!(post.join("123.url").exists());
        db.execute("UPDATE downloads SET status = 'done'", []).unwrap();
        let pending = Pending::load(&db, &tmp).unwrap();
        assert!(pending.posts.is_empty());
        assert_eq!(tidy(&post, &tmp, &ids, &pending.folders), 2);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
