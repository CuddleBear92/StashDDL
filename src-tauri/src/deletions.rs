//! Deleting downloaded content from inside the app: a post's files (from
//! its page or a right-click on its card), everything of a creator, or the
//! files of a creator that the skip rules now leave out.
//!
//! Only what's in the download folder goes: files, extracted archives,
//! post.json and link files. The stored post (title, text, files, history)
//! stays, so it still shows, searches and archives as before.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use r2d2_sqlite::rusqlite::params;
use serde::Serialize;

use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};
use crate::sites::SiteId;

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResult {
    pub files: i64,
    pub bytes: i64,
    pub posts: i64,
}

/// A library file to delete.
struct Doomed {
    id: i64,
    site: String,
    creator_id: String,
    post_id: String,
    url: String,
    dest: String,
    name: String,
    sha256: Option<String>,
    size: Option<i64>,
    extracted_to: Option<String>,
    on_disk: bool,
}

impl Core {
    fn library_rows(&self, sql_where: &str, args: &[&dyn r2d2_sqlite::rusqlite::ToSql]) -> Result<Vec<Doomed>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare(&format!(
            "SELECT id, site, creator_id, post_id, COALESCE(original_url, url), dest, name, sha256, size,
               extracted_to, missing_at IS NULL
             FROM library_files WHERE {sql_where}"
        ))?;
        let rows = st
            .query_map(args, |r| {
                Ok(Doomed {
                    id: r.get(0)?,
                    site: r.get(1)?,
                    creator_id: r.get(2)?,
                    post_id: r.get(3)?,
                    url: r.get(4)?,
                    dest: r.get(5)?,
                    name: r.get(6)?,
                    sha256: r.get(7)?,
                    size: r.get(8)?,
                    extracted_to: r.get(9)?,
                    on_disk: r.get(10)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    }

    /// Delete the library's copies of these files (deleted in Hydrus) and
    /// remember them as deleted.
    pub(crate) fn delete_library_by_hashes(&self, hashes: &[String]) -> Result<DeleteResult> {
        let mut out = DeleteResult::default();
        for h in hashes {
            let services: Vec<String> = {
                let conn = self.db.conn()?;
                let mut st = conn.prepare_cached(
                    "SELECT DISTINCT service FROM library_files WHERE sha256 = ?1 COLLATE NOCASE",
                )?;
                let v = st.query_map([h], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
                v
            };
            for service in services {
                let rows = self.library_rows(
                    "sha256 = ?1 COLLATE NOCASE AND service = ?2",
                    &[h as &dyn r2d2_sqlite::rusqlite::ToSql, &service],
                )?;
                let r = self.delete_library_rows(&service, rows, true)?;
                out.files += r.files;
                out.bytes += r.bytes;
                out.posts += r.posts;
            }
        }
        Ok(out)
    }

    /// Delete these library files from disk and the library. With
    /// `remember`, they're also listed as deleted, so neither a post nor a
    /// bulk download fetches them again ("Allow download again" undoes it).
    fn delete_library_rows(&self, service: &str, rows: Vec<Doomed>, remember: bool) -> Result<DeleteResult> {
        let root = self.download_root();
        let inside = |p: &Path| p.starts_with(&root) && p != root;
        let mut out = DeleteResult::default();
        let mut posts = HashSet::new();
        let mut dirs = HashSet::new();
        let mut conn = self.db.conn()?;
        for d in rows {
            let tx = conn.write_transaction()?;
            // A kept reference from another post, including a Booru, owns
            // the path just as much as this row does. Evaluate inside the
            // write transaction so a concurrently linked copy is protected.
            let shared: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM library_files WHERE dest=?1 AND id<>?2)",
                params![d.dest, d.id], |r| r.get(0),
            )?;
            let path = PathBuf::from(&d.dest);
            if d.on_disk && !shared {
                let removed = if path.is_dir() {
                    // An archive deleted after extracting: its folder.
                    if inside(&path) {
                        std::fs::remove_dir_all(&path)
                    } else {
                        Ok(())
                    }
                } else {
                    std::fs::remove_file(&path)
                };
                match removed {
                    Ok(()) => {
                        out.files += 1;
                        out.bytes += d.size.unwrap_or(0).max(0);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        log::warn!("could not delete {}: {e}", d.dest);
                        continue;
                    }
                }
                if let Some(x) = d.extracted_to.as_deref().map(Path::new) {
                    let folder_shared: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM library_files WHERE id<>?1 AND (dest=?2 OR extracted_to=?2))",
                        params![d.id, x.to_string_lossy()], |r| r.get(0),
                    )?;
                    if !folder_shared && x != path && x.is_dir() && inside(x) {
                        let _ = std::fs::remove_dir_all(x);
                    }
                }
                if let Some(parent) = path.parent() {
                    dirs.insert(parent.to_path_buf());
                }
            }
            let mut trash = None;
            if remember {
                let sha = d.sha256.clone().or_else(|| crate::download::sha_in_path(&d.url));
                // Trash only when no remaining library reference needs this hash.
                trash = if let Some(h) = &sha {
                    let retained: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM library_files WHERE id<>?1 AND sha256 IN (lower(?2),upper(?2)))",
                        params![d.id,h], |r| r.get(0),
                    )?;
                    (!retained).then_some(h.clone())
                } else { None };
                tx.execute(
                    "INSERT OR REPLACE INTO deleted_files
                       (site, service, creator_id, post_id, url, name, sha256, deleted_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![d.site, service, d.creator_id, d.post_id, d.url, d.name, sha, now()],
                )?;
                // The post is complete with one file fewer (as when one
                // file is deleted).
                tx.execute(
                    "UPDATE library_posts SET file_count = MAX(0, file_count - 1)
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                    params![d.site, service, d.creator_id, d.post_id],
                )?;
            }
            tx.execute(
                "DELETE FROM downloads WHERE status='done' AND EXISTS (SELECT 1 FROM library_files l
                    WHERE l.id=?1 AND l.site=downloads.site AND l.service=downloads.service
                      AND l.creator_id=downloads.creator_id AND l.post_id=downloads.post_id AND l.url=downloads.url)",
                [d.id],
            )?;
            tx.execute("DELETE FROM library_files WHERE id = ?1", [d.id])?;
            tx.commit()?;
            if let Some(h) = trash { self.queue_hydrus_trash(std::slice::from_ref(&h)); }
            posts.insert((d.site, d.creator_id, d.post_id));
        }
        drop(conn);
        out.posts = posts.len() as i64;
        for d in dirs {
            remove_empty_dirs(&d, &root);
        }
        let _ = tauri::Emitter::emit(&self.app, "downloads-changed", ());
        Ok(out)
    }

    /// Stop and drop the queued or running downloads of a post.
    fn drop_post_downloads(&self, site: &str, service: &str, creator_id: &str, post_id: &str) -> Result<()> {
        let conn = self.db.conn()?;
        let ids: Vec<i64> = conn
            .prepare(
                "SELECT id FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
            )?
            .query_map(params![site, service, creator_id, post_id], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        {
            let active = self.active.lock();
            for id in &ids {
                if let Some(c) = active.get(id) {
                    c.store(true, Ordering::SeqCst);
                }
            }
        }
        conn.execute(
            "DELETE FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
            params![site, service, creator_id, post_id],
        )?;
        Ok(())
    }

    /// Delete what's downloaded of these posts (by the platform's post ID,
    /// on every linked site of the creator): files, extracted archives,
    /// post.json and link files. The stored posts stay. The files are
    /// remembered as deleted so they aren't downloaded again.
    pub fn delete_posts_content(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_ids: &[String],
    ) -> Result<DeleteResult> {
        let group = self.creator_group(site, service, creator_id)?;
        let mut rows = Vec::new();
        let mut where_ = Vec::new();
        for pid in post_ids {
            for (s, cid) in &group {
                rows.extend(self.library_rows(
                    "site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                    &[&s.as_str(), &service, cid, pid],
                )?);
                self.drop_post_downloads(s.as_str(), service, cid, pid)?;
                where_.push((s.as_str().to_string(), cid.clone(), pid.clone()));
            }
        }
        let mut out = self.delete_library_rows(service, rows, true)?;
        // The post's own files around them: post.json and link files.
        let root = self.download_root();
        let mut posts = HashSet::new();
        for (s, cid, pid) in where_ {
            if let Some(pp) = self.post_paths_of(&s, service, &cid, &pid)? {
                let mut gone = false;
                for f in [
                    pp.metadata.clone(),
                    pp.post_dir.join(format!("{}.url", crate::paths::sanitize(&pid))),
                    pp.post_dir.join(format!("{}.webloc", crate::paths::sanitize(&pid))),
                    pp.post_dir.join(format!("{}.desktop", crate::paths::sanitize(&pid))),
                ] {
                    gone |= std::fs::remove_file(&f).is_ok();
                }
                if gone {
                    posts.insert(pid.clone());
                }
                remove_empty_dirs(&pp.post_dir, &root);
            }
        }
        out.posts = out.posts.max(posts.len() as i64);
        log::info!(
            "deleted {} file(s) ({} bytes) of {} post(s) of {creator_id}",
            out.files,
            out.bytes,
            out.posts
        );
        Ok(out)
    }

    /// Everything downloaded of a creator (on every linked site).
    pub fn delete_creator_content(&self, site: SiteId, service: &str, creator_id: &str) -> Result<DeleteResult> {
        let group = self.creator_group(site, service, creator_id)?;
        let mut ids = Vec::new();
        {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT DISTINCT post_id FROM library_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                 UNION SELECT DISTINCT post_id FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            )?;
            let mut seen = HashSet::new();
            for (s, cid) in &group {
                for id in st.query_map(params![s.as_str(), service, cid], |r| r.get::<_, String>(0))? {
                    let id = id?;
                    if seen.insert(id.clone()) {
                        ids.push(id);
                    }
                }
            }
        }
        let creator_dirs: HashSet<PathBuf> = ids
            .iter()
            .take(5)
            .flat_map(|pid| {
                group
                    .iter()
                    .filter_map(|(s, cid)| self.post_paths_of(s.as_str(), service, cid, pid).ok().flatten())
                    .map(|pp| pp.creator_dir)
                    .collect::<Vec<_>>()
            })
            .collect();
        let out = self.delete_posts_content(site, service, creator_id, &ids)?;
        // The creator folder too, once only its link file is left.
        let root = self.download_root();
        for d in creator_dirs {
            if d == root || !d.starts_with(&root) {
                continue;
            }
            if let Ok(entries) = std::fs::read_dir(&d) {
                let names: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                let link = |p: &PathBuf| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| matches!(e, "url" | "webloc" | "desktop"))
                };
                if names.iter().all(link) {
                    for p in &names {
                        let _ = std::fs::remove_file(p);
                    }
                    let _ = std::fs::remove_dir(&d);
                }
            }
        }
        Ok(out)
    }

    /// Downloaded files of a creator that the skip rules now leave out
    /// (file filter, lower versions, lower resolutions, preview GIFs,
    /// RedGifs copies). Not files of a source switched off. A lower
    /// resolution or version only when the better one is on disk. With
    /// `dry_run`, only counts them. They aren't listed as deleted: the rules
    /// keep them out, and changing the rules lets them download again.
    pub fn delete_skipped_files(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        dry_run: bool,
    ) -> Result<DeleteResult> {
        let group = self.creator_group(site, service, creator_id)?;
        let posts = self.group_posts(&group, service)?;
        let mut by_post: HashMap<(String, String), Vec<Doomed>> = HashMap::new();
        for (s, cid) in &group {
            for d in self.library_rows(
                "site = ?1 AND service = ?2 AND creator_id = ?3 AND missing_at IS NULL",
                &[&s.as_str(), &service, cid],
            )? {
                by_post.entry((d.site.clone(), d.post_id.clone())).or_default().push(d);
            }
        }
        let mut doomed = Vec::new();
        for p in &posts {
            let Some(files) = by_post.remove(&(p.site.as_str().to_string(), p.id.clone())) else {
                continue;
            };
            let skip: HashMap<String, String> = self
                .skip_list(p)
                .into_iter()
                .filter(|x| x.reason != crate::sources::SOURCE_OFF)
                .map(|x| (x.url, x.reason))
                .collect();
            if skip.is_empty() {
                continue;
            }
            let kept_on_disk = files.iter().any(|f| !skip.contains_key(&f.url));
            let better_on_disk = || {
                self.better_version(p).is_some_and(|(better, _)| {
                    self.db
                        .conn()
                        .ok()
                        .and_then(|c| {
                            c.query_row(
                                "SELECT 1 FROM library_files WHERE post_id = ?1 AND service = ?2 AND missing_at IS NULL LIMIT 1",
                                params![better, service],
                                |_| Ok(()),
                            )
                            .ok()
                        })
                        .is_some()
                })
            };
            for f in files {
                let Some(reason) = skip.get(&f.url) else { continue };
                let ok = if reason.starts_with("Lower resolution") {
                    kept_on_disk
                } else if reason.starts_with(crate::versions::LOWER_VERSION) {
                    better_on_disk()
                } else {
                    true
                };
                if ok {
                    doomed.push(f);
                }
            }
        }
        if dry_run {
            let posts: HashSet<&str> = doomed.iter().map(|d| d.post_id.as_str()).collect();
            return Ok(DeleteResult {
                files: doomed.len() as i64,
                bytes: doomed.iter().map(|d| d.size.unwrap_or(0).max(0)).sum(),
                posts: posts.len() as i64,
            });
        }
        self.delete_library_rows(service, doomed, false)
    }

    /// Allow every file deleted from a post (on the creator's linked sites)
    /// to be downloaded again. Returns how many.
    pub fn undelete_post(&self, site: SiteId, service: &str, creator_id: &str, post_id: &str) -> Result<usize> {
        let group = self.creator_group(site, service, creator_id)?;
        let mut n = 0;
        for (s, cid) in &group {
            let urls: Vec<String> = self
                .db
                .conn()?
                .prepare(
                    "SELECT url FROM deleted_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                )?
                .query_map(params![s.as_str(), service, cid, post_id], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            for url in urls {
                self.undelete_file(*s, service, cid, post_id, &url)?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// How many files of the creator are listed as deleted.
    pub fn deleted_count(&self, site: SiteId, service: &str, creator_id: &str) -> Result<i64> {
        let group = self.creator_group(site, service, creator_id)?;
        let conn = self.db.conn()?;
        let mut n = 0;
        for (s, cid) in &group {
            n += conn.query_row(
                "SELECT COUNT(*) FROM deleted_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![s.as_str(), service, cid],
                |r| r.get::<_, i64>(0),
            )?;
        }
        Ok(n)
    }

    /// Allow every file deleted from a creator to be downloaded again.
    pub fn undelete_creator(&self, site: SiteId, service: &str, creator_id: &str) -> Result<usize> {
        let group = self.creator_group(site, service, creator_id)?;
        let mut posts = Vec::new();
        {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT DISTINCT post_id FROM deleted_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            )?;
            for (s, cid) in &group {
                for p in st.query_map(params![s.as_str(), service, cid], |r| r.get::<_, String>(0))? {
                    posts.push(p?);
                }
            }
        }
        posts.sort();
        posts.dedup();
        let mut n = 0;
        for p in posts {
            n += self.undelete_post(site, service, creator_id, &p)?;
        }
        if n == 0 {
            return Err(Error::other("nothing of this creator is listed as deleted"));
        }
        Ok(n)
    }
}

/// Remove `dir` and its empty subfolders if nothing else is in them, then
/// its parents while empty, up to (not including) `root`.
fn remove_empty_dirs(dir: &Path, root: &Path) {
    fn prune(d: &Path) -> bool {
        let Ok(entries) = std::fs::read_dir(d) else {
            return false;
        };
        let mut empty = true;
        for e in entries.flatten() {
            let p = e.path();
            if !(p.is_dir() && prune(&p)) {
                empty = false;
            }
        }
        empty && std::fs::remove_dir(d).is_ok()
    }
    if !dir.starts_with(root) || dir == root {
        return;
    }
    if !prune(dir) {
        return;
    }
    let mut cur = dir.parent();
    while let Some(d) = cur {
        if d == root || !d.starts_with(root) || std::fs::remove_dir(d).is_err() {
            break;
        }
        cur = d.parent();
    }
}
