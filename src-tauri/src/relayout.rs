//! Rearranging what's downloaded into a new folder pattern (the creator
//! folder, post folder and file name templates), so the pattern can be
//! changed after the fact.
//!
//! Post by post, every file the library and the queue know (with partial
//! downloads, extracted archive folders, `post.json` and the link files) is
//! moved to where the new pattern puts it, and the library and queue are
//! pointed at the new places. Anything else left in an old post folder moves
//! with it. Files are never overwritten: when the new place already has a
//! file, an identical one is dropped (the same post from two sites merging
//! into one folder) and a different one stays where it was, reported. Old
//! folders left empty are removed. The queue is held meanwhile, as for a
//! move to another download folder, and an update waits for it.
//!
//! The pattern being moved to is noted first: if the app closes or crashes
//! partway, the next start carries on (posts already moved are left as they
//! are), and only then is the new pattern saved.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};

use crate::core::Core;
use crate::error::{Error, Result};
use crate::paths;
use crate::relocate::{emit, hold_queue, move_tree, MoveProgress};
use crate::settings::Settings;
use crate::sites::{Post, SiteId};

/// The three templates of a folder pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    pub creator: String,
    pub post: String,
    pub file: String,
}

impl Pattern {
    fn of(s: &Settings) -> Self {
        Pattern {
            creator: s.creator_template.clone(),
            post: s.post_template.clone(),
            file: s.file_template.clone(),
        }
    }

    fn apply(&self, s: &mut Settings) {
        s.creator_template = self.creator.clone();
        s.post_template = self.post.clone();
        s.file_template = self.file.clone();
    }

    fn to_json(&self) -> String {
        serde_json::json!({"creator": self.creator, "post": self.post, "file": self.file}).to_string()
    }

    fn from_json(s: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(s).ok()?;
        Some(Pattern {
            creator: v.get("creator")?.as_str()?.to_string(),
            post: v.get("post")?.as_str()?.to_string(),
            file: v.get("file")?.as_str()?.to_string(),
        })
    }
}

/// Where an unfinished rearranging was going, noted before it starts.
const PENDING: &str = "relayout.pending";

/// Carry on with a rearranging the app was closed (or updated, or crashed)
/// in the middle of.
pub async fn resume_pending(core: Arc<Core>) {
    let Some(new) = core
        .db
        .get_setting(PENDING)
        .ok()
        .flatten()
        .and_then(|s| Pattern::from_json(&s))
    else {
        return;
    };
    log::info!("carrying on rearranging downloads into {}/{}/{}", new.creator, new.post, new.file);
    if let Err(e) = relayout(core, new).await {
        log::warn!("rearranging downloads: {e}");
    }
}

/// Move everything downloaded into `new`'s layout, then use `new` for new
/// downloads. Progress goes out as "move-progress" (`files` and
/// `total_bytes` count posts here).
pub async fn relayout(core: Arc<Core>, new: Pattern) -> Result<MoveProgress> {
    relayout_with(core, new, false).await
}

/// `relayout`; with `again`, also when the pattern hasn't changed: whatever
/// isn't where the pattern puts it (left behind by a rearranging that
/// stopped, or by an older version) is moved there.
pub async fn relayout_with(core: Arc<Core>, new: Pattern, again: bool) -> Result<MoveProgress> {
    let current = core.settings();
    if Pattern::of(&current) == new && !again {
        let _ = core.db.set_setting(PENDING, "");
        return Ok(MoveProgress {
            finished: true,
            ..Default::default()
        });
    }
    let mut old_s = current.clone();
    old_s.download_root = crate::storage::absolute_root(&core.dirs, &current.download_root)
        .to_string_lossy()
        .into_owned();
    let mut new_s = old_s.clone();
    new.apply(&mut new_s);

    let held = hold_queue(&core).await?;
    core.db.set_setting(PENDING, &new.to_json())?;
    let result = {
        let core2 = core.clone();
        tauri::async_runtime::spawn_blocking(move || rearrange(&core2, &old_s, &new_s))
            .await
            .map_err(|e| Error::other(e.to_string()))?
    };
    // Files already moved are in the new layout (and the library points at
    // them), so new downloads follow it even if the move stopped.
    let mut s = core.settings();
    new.apply(&mut s);
    let saved = core.update_settings(s);
    if saved.is_ok() {
        let _ = core.db.set_setting(PENDING, "");
    }
    drop(held);
    let mut p = result.unwrap_or_else(|e| MoveProgress {
        error: Some(e.to_string()),
        ..Default::default()
    });
    p.finished = true;
    emit(&core, &p);
    saved?;
    if let Some(e) = &p.error {
        return Err(Error::other(format!(
            "the rearranging stopped: {e}. Files already moved are in the new folders and the library points at them"
        )));
    }
    Ok(p)
}

/// Every post with files in the library or the queue.
fn posts_with_files(core: &Core) -> Result<Vec<(String, String, String, String)>> {
    let conn = core.db.conn()?;
    let mut st = conn.prepare(
        "SELECT site, service, creator_id, post_id FROM library_files
         UNION SELECT site, service, creator_id, post_id FROM downloads",
    )?;
    let rows = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

fn rearrange(core: &Core, old_s: &Settings, new_s: &Settings) -> Result<MoveProgress> {
    let posts = posts_with_files(core)?;
    let mut p = MoveProgress {
        posts_total: posts.len() as u64,
        ..Default::default()
    };
    emit(core, &p);
    // Old creator folders, to tidy up after (with the creator's link).
    let mut creator_dirs: HashMap<PathBuf, (PathBuf, String)> = HashMap::new();
    let mut old_dirs: HashSet<PathBuf> = HashSet::new();
    for (site, service, creator_id, post_id) in posts {
        p.posts_done += 1;
        let Ok(site) = SiteId::parse(&site) else {
            continue;
        };
        let Some(post) = stored_post(core, site, &service, &creator_id, &post_id)? else {
            // Not in the cache: no title or date to build its folder from.
            p.posts_skipped += 1;
            continue;
        };
        let name = creator_name(core, site, &service, &creator_id)?;
        let old_pp = paths::post_paths(old_s, &post, &name);
        let new_pp = paths::post_paths(new_s, &post, &name);
        let was = move_post(core, old_s, new_s, &post, &old_pp, &new_pp, &mut p)?;
        old_dirs.insert(was.post_dir.clone());
        // Also where the old pattern puts it: left empty by a rearranging
        // that stopped before tidying up.
        if has_post_folders(&old_pp) {
            old_dirs.insert(old_pp.post_dir.clone());
        }
        if was.creator_dir != new_pp.creator_dir {
            creator_dirs.insert(
                was.creator_dir.clone(),
                (
                    new_pp.creator_dir.clone(),
                    crate::deeplink::creator_link(site, &service, &creator_id),
                ),
            );
        }
        if p.posts_done % 10 == 0 {
            emit(core, &p);
        }
    }
    // Post folders the library has no files in (the media went to Hydrus,
    // was filtered out, or the folder holds only post.json and the link
    // file), found by what's in them.
    sweep(core, new_s, &mut p, &mut old_dirs, &mut creator_dirs)?;
    // The creators' link files go along to their new folders.
    for (old, (new, link)) in &creator_dirs {
        for e in std::fs::read_dir(old).into_iter().flatten().flatten() {
            let path = e.path();
            let is_link = path
                .extension()
                .is_some_and(|x| x == "url" || x == "webloc" || x == "desktop");
            if is_link
                && path.is_file()
                && std::fs::read_to_string(&path).is_ok_and(|t| t.contains(link.as_str()))
            {
                let to = new.join(e.file_name());
                if to.exists() {
                    let _ = std::fs::remove_file(&path);
                } else {
                    let _ = std::fs::create_dir_all(new);
                    let _ = std::fs::rename(&path, &to);
                }
            }
        }
        old_dirs.insert(old.clone());
    }
    let root = Path::new(&old_s.download_root);
    for d in old_dirs {
        remove_empty_up_to(&d, root);
    }
    Ok(p)
}

/// Every post folder under the download folder that isn't where the new
/// pattern puts its post, recognised by its post.json or its link file,
/// moved there whole. Folders holding another post's library files are
/// left alone.
fn sweep(
    core: &Core,
    new_s: &Settings,
    p: &mut MoveProgress,
    old_dirs: &mut HashSet<PathBuf>,
    creator_dirs: &mut HashMap<PathBuf, (PathBuf, String)>,
) -> Result<()> {
    let root = PathBuf::from(&new_s.download_root);
    // Without post folders there's nothing to recognise a post's folder by.
    if new_s.post_template.trim().is_empty() || !root.is_dir() {
        return Ok(());
    }
    let mut stack = vec![root.clone()];
    let mut found: Vec<(PathBuf, PostRef)> = Vec::new();
    while let Some(dir) = stack.pop() {
        let mut refs: Vec<PostRef> = Vec::new();
        let mut creator_folder = false;
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
            } else if dir != root {
                if let Some(r) = post_ref_of(&path) {
                    refs.push(r);
                } else if is_creator_link(&path) {
                    creator_folder = true;
                }
            }
        }
        // A post's own folder: one post's post.json or link file, and not a
        // creator's folder (posts without folders of their own keep their
        // link files there, and so does the creator).
        let one_post = refs
            .first()
            .is_some_and(|a| refs.iter().all(|b| (b.site, &b.post_id) == (a.site, &a.post_id)));
        if one_post && !creator_folder {
            // The post.json one first: it can place a post that isn't stored.
            refs.sort_by_key(|r| r.meta.is_none());
            found.push((dir, refs.swap_remove(0)));
        }
    }
    let mut seen = HashSet::new();
    for (dir, r) in found {
        if !dir.is_dir() || !seen.insert(dir.clone()) {
            continue;
        }
        let post = match stored_post(core, r.site, &r.service, &r.creator_id, &r.post_id)? {
            Some(post) => post,
            None => match r
                .meta
                .as_ref()
                .and_then(|m| post_from_meta(&r, m))
                .or(same_post_elsewhere(core, &r)?)
            {
                Some(post) => post,
                None => {
                    p.posts_skipped += 1;
                    continue;
                }
            },
        };
        let name = creator_name(core, r.site, &r.service, &r.creator_id)?;
        let new_pp = paths::post_paths(new_s, &post, &name);
        if dir == new_pp.post_dir || new_pp.post_dir.starts_with(&dir) || dir.starts_with(&new_pp.post_dir) {
            continue;
        }
        // Another post's library files in it: not this post's own folder.
        let prefix = format!("{}{}", dir.to_string_lossy(), std::path::MAIN_SEPARATOR);
        let others: i64 = core.db.conn()?.query_row(
            "SELECT COUNT(*) FROM library_files WHERE substr(dest, 1, length(?5)) = ?5
               AND NOT (site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4)",
            params![r.site.as_str(), r.service, r.creator_id, r.post_id, prefix],
            |row| row.get(0),
        )?;
        if others > 0 {
            continue;
        }
        std::fs::create_dir_all(&new_pp.post_dir)?;
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            move_file(core, &e.path(), &new_pp.post_dir.join(e.file_name()), p)?;
        }
        crate::relocate::repoint(core, &dir, &new_pp.post_dir)?;
        p.posts_swept += 1;
        if let Some(parent) = dir.parent() {
            if *parent != new_pp.creator_dir {
                creator_dirs.insert(
                    parent.to_path_buf(),
                    (
                        new_pp.creator_dir.clone(),
                        crate::deeplink::creator_link(r.site, &r.service, &r.creator_id),
                    ),
                );
            }
        }
        old_dirs.insert(dir);
        if p.posts_swept % 25 == 0 {
            emit(core, p);
        }
    }
    Ok(())
}

/// Which post a post folder's file belongs to.
struct PostRef {
    site: SiteId,
    service: String,
    creator_id: String,
    post_id: String,
    /// The post.json, when that's what said so.
    meta: Option<serde_json::Value>,
}

/// The post a post.json or a post link file (named by the post ID) is for.
fn post_ref_of(path: &Path) -> Option<PostRef> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    if name == "post.json" {
        let text = std::fs::read_to_string(path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        return Some(PostRef {
            site: SiteId::parse(v.get("site")?.as_str()?).ok()?,
            service: v.get("service")?.as_str()?.to_string(),
            creator_id: v.pointer("/creator/id")?.as_str()?.to_string(),
            post_id: v.get("id")?.as_str()?.to_string(),
            meta: Some(v),
        });
    }
    let (stem, ext) = name.rsplit_once('.')?;
    if !matches!(ext, "url" | "webloc" | "desktop") {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > 16 * 1024 {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let r = post_ref_in(&text)?;
    (paths::sanitize(&r.post_id) == stem).then_some(r)
}

/// Whether `path` is a creator's link file (`stashddl://creator/...`).
fn is_creator_link(path: &Path) -> bool {
    path.extension()
        .is_some_and(|x| x == "url" || x == "webloc" || x == "desktop")
        && std::fs::metadata(path).is_ok_and(|m| m.len() <= 16 * 1024)
        && std::fs::read_to_string(path)
            .is_ok_and(|t| t.contains("://creator/") || t.contains("/open/creator/"))
}

/// The post a StashDDL post link points at (`stashddl://post/...` or the
/// http stand-in `.../open/post/...`).
fn post_ref_in(text: &str) -> Option<PostRef> {
    let at = text
        .find("://post/")
        .map(|i| i + "://post/".len())
        .or_else(|| text.find("/open/post/").map(|i| i + "/open/post/".len()))?;
    let rest: String = text[at..]
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '<' && *c != '"')
        .collect();
    let mut parts = rest.split('/').map(|x| {
        urlencoding::decode(x)
            .map(|d| d.into_owned())
            .unwrap_or_else(|_| x.to_string())
    });
    Some(PostRef {
        site: SiteId::parse(&parts.next()?).ok()?,
        service: parts.next()?,
        creator_id: parts.next()?,
        post_id: parts.next()?.split(['?', '#']).next()?.to_string(),
        meta: None,
    })
}

/// The same post stored from another site (Kemono, Coomer and Pawchive
/// share the platform's post IDs), as this site's post.
fn same_post_elsewhere(core: &Core, r: &PostRef) -> Result<Option<Post>> {
    let data: Option<String> = core
        .db
        .conn()?
        .query_row(
            "SELECT data FROM posts WHERE service = ?1 AND creator_id = ?2 AND id = ?3 LIMIT 1",
            params![r.service, r.creator_id, r.post_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(data
        .and_then(|d| serde_json::from_str::<Post>(&d).ok())
        .map(|mut p| {
            p.site = r.site;
            p
        }))
}

/// A post rebuilt from its post.json (title and date are what the folder
/// pattern needs), for a post StashDDL no longer has stored.
fn post_from_meta(r: &PostRef, m: &serde_json::Value) -> Option<Post> {
    let published = m
        .get("published")
        .and_then(|v| v.as_str())
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|d| d.timestamp())
        .unwrap_or(0);
    serde_json::from_value(serde_json::json!({
        "site": r.site.as_str(), "service": r.service, "creatorId": r.creator_id,
        "creatorName": null, "id": r.post_id,
        "title": m.get("title").and_then(|t| t.as_str()).unwrap_or(""),
        "text": "", "published": published, "added": 0, "files": [], "tags": [],
        "html": null, "isDetail": false, "prevId": null, "nextId": null,
    }))
    .ok()
}

fn stored_post(
    core: &Core,
    site: SiteId,
    service: &str,
    creator_id: &str,
    post_id: &str,
) -> Result<Option<Post>> {
    let data: Option<String> = core
        .db
        .conn()?
        .query_row(
            "SELECT data FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND id = ?4",
            params![site.as_str(), service, creator_id, post_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(data.and_then(|d| serde_json::from_str(&d).ok()))
}

/// The creator name the post's folders were made with: the one its
/// downloads were queued under.
pub(crate) fn creator_name(core: &Core, site: SiteId, service: &str, creator_id: &str) -> Result<String> {
    let queued: Option<String> = core
        .db
        .conn()?
        .query_row(
            "SELECT creator_name FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3
             ORDER BY id DESC LIMIT 1",
            params![site.as_str(), service, creator_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(n) = queued.filter(|n| !n.is_empty()) {
        return Ok(n);
    }
    Ok(core
        .local_creator(site, service, creator_id)?
        .map(|c| c.display_name.unwrap_or(c.name))
        .unwrap_or_else(|| creator_id.to_string()))
}

/// Whether the pattern puts each post in a folder of its own.
fn has_post_folders(pp: &paths::PostPaths) -> bool {
    pp.post_dir != pp.creator_dir
}

#[allow(clippy::too_many_arguments)]
fn move_post(
    core: &Core,
    old_s: &Settings,
    new_s: &Settings,
    post: &Post,
    old_pp: &paths::PostPaths,
    new_pp: &paths::PostPaths,
    p: &mut MoveProgress,
) -> Result<Found> {
    let key = params![post.site.as_str(), post.service, post.creator_id, post.id];
    let conn = core.db.conn()?;
    let lib: Vec<(i64, String, String, Option<String>)> = conn
        .prepare_cached(
            "SELECT rowid, dest, url, extracted_to FROM library_files
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
        )?
        .query_map(key, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let queued: Vec<(i64, String, String)> = conn
        .prepare_cached(
            "SELECT id, dest, url FROM downloads
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
        )?
        .query_map(key, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<_, _>>()?;
    // Where the post's files are now, as the library knows it: not where
    // the old pattern would put them today (a post's title or the
    // creator's name may have changed since, or an earlier rearranging may
    // have stopped partway).
    let mut parents: HashMap<PathBuf, usize> = HashMap::new();
    for dest in lib.iter().map(|(_, d, _, _)| d).chain(queued.iter().map(|(_, d, _)| d)) {
        let d = Path::new(dest);
        if d.exists() {
            if let Some(parent) = d.parent() {
                *parents.entry(parent.to_path_buf()).or_default() += 1;
            }
        }
    }
    let here = parents
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(d, _)| d)
        .unwrap_or_else(|| old_pp.post_dir.clone());
    // Whether that's a folder of the post's own: no other post has files in it.
    let own_folder = {
        let prefix = format!("{}{}", here.to_string_lossy(), std::path::MAIN_SEPARATOR);
        let others: i64 = conn.query_row(
            "SELECT COUNT(*) FROM library_files WHERE substr(dest, 1, length(?5)) = ?5
               AND NOT (site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4)",
            params![post.site.as_str(), post.service, post.creator_id, post.id, prefix],
            |r| r.get(0),
        )?;
        others == 0 && here != Path::new(&old_s.download_root)
    };
    drop(conn);
    let count = post.files.len();
    let target = |dest: &str, url: &str| -> PathBuf {
        let d = Path::new(dest);
        let rel = match d.strip_prefix(&here) {
            Ok(r) if own_folder => r.to_path_buf(),
            _ => PathBuf::from(d.file_name().unwrap_or_default()),
        };
        // A post's own file gets the name the new file pattern gives it.
        if rel.components().count() == 1 {
            if let Some((i, f)) = post.files.iter().enumerate().find(|(_, f)| f.url == url) {
                return new_pp
                    .post_dir
                    .join(paths::file_name(new_s, post, f, i, count));
            }
        }
        new_pp.post_dir.join(rel)
    };
    // Files first, each with its partial download.
    let mut moved: HashMap<String, PathBuf> = HashMap::new();
    for (dest, url) in lib
        .iter()
        .map(|(_, d, u, _)| (d, u))
        .chain(queued.iter().map(|(_, d, u)| (d, u)))
    {
        if moved.contains_key(dest) {
            continue;
        }
        let to = target(dest, url);
        if to != Path::new(dest) {
            move_file(core, Path::new(dest), &to, p)?;
            let (pf, pt) = (
                crate::download::part_path(Path::new(dest)),
                crate::download::part_path(&to),
            );
            if pf.exists() {
                move_file(core, &pf, &pt, p)?;
            }
        }
        moved.insert(dest.clone(), to);
    }
    // Folders archives were extracted into.
    let mut extracted: HashMap<String, PathBuf> = HashMap::new();
    for (_, dest, url, to) in &lib {
        let Some(from) = to.as_ref().filter(|t| *t != dest) else {
            continue;
        };
        let new_to = target(from, url);
        if new_to != Path::new(from) && Path::new(from).exists() {
            if let Some(parent) = new_to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            move_tree(core, Path::new(from), &new_to, p)?;
        }
        extracted.insert(from.clone(), new_to);
    }
    // post.json (or "<post id>.json" without post folders) and the post's
    // link file, from where the post is.
    let id = paths::sanitize(&post.id);
    let meta_from = [
        here.join("post.json"),
        here.join(format!("{id}.json")),
        old_pp.metadata.clone(),
    ]
    .into_iter()
    .find(|m| m.is_file() && (own_folder || m.file_name() != Some("post.json".as_ref())));
    if let Some(from) = meta_from {
        if from != new_pp.metadata {
            move_file(core, &from, &new_pp.metadata, p)?;
        }
    }
    for ext in ["url", "webloc", "desktop"] {
        let name = format!("{id}.{ext}");
        let from = here.join(&name);
        if from.exists() && here != new_pp.post_dir {
            move_file(core, &from, &new_pp.post_dir.join(&name), p)?;
        }
    }
    // Anything else in the post's own folder goes along.
    if own_folder && has_post_folders(new_pp) && here != new_pp.post_dir {
        for e in std::fs::read_dir(&here).into_iter().flatten().flatten() {
            let from = e.path();
            if new_pp.post_dir.starts_with(&from) {
                continue; // This child contains the destination, not old content.
            }
            move_tree(core, &from, &new_pp.post_dir.join(e.file_name()), p)?;
        }
    }
    // Point the library and the queue at where the files are now (files
    // that couldn't move keep their old place).
    let now_at = |dest: &str, to: &PathBuf| -> String {
        if Path::new(dest).exists() {
            dest.to_string()
        } else {
            to.to_string_lossy().into_owned()
        }
    };
    let mut conn = core.db.conn()?;
    let tx = conn.transaction()?;
    for (rowid, dest, _, ext_to) in &lib {
        let new_dest = now_at(dest, &moved[dest]);
        let new_ext = ext_to.as_ref().map(|t| match extracted.get(t) {
            Some(n) => now_at(t, n),
            None if t == dest => new_dest.clone(),
            None => t.clone(),
        });
        tx.execute(
            "UPDATE library_files SET dest = ?2, extracted_to = ?3 WHERE rowid = ?1",
            params![rowid, new_dest, new_ext],
        )?;
    }
    for (id, dest, _) in &queued {
        tx.execute(
            "UPDATE OR IGNORE downloads SET dest = ?2 WHERE id = ?1",
            params![id, now_at(dest, &moved[dest])],
        )?;
    }
    tx.commit()?;
    let creator_dir = if own_folder {
        here.parent().map(Path::to_path_buf).unwrap_or_else(|| here.clone())
    } else {
        here.clone()
    };
    Ok(Found {
        post_dir: here,
        creator_dir,
    })
}

/// Where a post's files were before they were moved.
struct Found {
    post_dir: PathBuf,
    creator_dir: PathBuf,
}

/// Move one file, never overwriting: an identical file already there wins
/// (this one is dropped); a different one leaves this one in place.
fn move_file(core: &Core, from: &Path, to: &Path, p: &mut MoveProgress) -> Result<()> {
    let Ok(m) = std::fs::metadata(from) else {
        return Ok(()); // not on disk (queued, or deleted by hand)
    };
    if m.is_dir() {
        return move_tree(core, from, to, p);
    }
    if let Ok(there) = std::fs::metadata(to) {
        let same = there.len() == m.len()
            && matches!(
                (crate::download::sha256_of(from), crate::download::sha256_of(to)),
                (Ok(a), Ok(b)) if a == b
            );
        // StashDDL's own post.json and link files: the same post's copy
        // from another site (merging into one folder) says the same.
        let own = from.file_name() == to.file_name()
            && from.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                n == "post.json" || n.ends_with(".url") || n.ends_with(".webloc") || n.ends_with(".desktop")
            });
        if same || own {
            std::fs::remove_file(from)?;
            p.files += 1;
        } else {
            p.conflicts.push(from.to_string_lossy().into_owned());
        }
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    move_tree(core, from, to, p)
}

/// Remove `dir` and its parents while they're empty, stopping at `root`.
fn remove_empty_up_to(dir: &Path, root: &Path) {
    let mut d = dir.to_path_buf();
    while d.starts_with(root) && d != root {
        if std::fs::remove_dir(&d).is_err() {
            break;
        }
        match d.parent() {
            Some(parent) => d = parent.to_path_buf(),
            None => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sites::{MediaFile, MediaKind};

    fn post(id: &str, published: i64, files: &[&str]) -> Post {
        let mut p: Post = serde_json::from_value(serde_json::json!({
            "site": "kemono", "service": "patreon", "creatorId": "42", "creatorName": null,
            "id": id, "title": "Hello", "text": "", "published": published, "added": 0,
            "files": [], "tags": [], "html": null, "isDetail": true, "prevId": null, "nextId": null,
        }))
        .unwrap();
        p.files = files
            .iter()
            .map(|n| MediaFile {
                url: format!("https://kemono.cr/data/{n}"),
                preview_only: false,
                alternates: vec![],
                name: n.to_string(),
                kind: MediaKind::Image,
                thumb_url: None,
                thumbhash: None,
                sha256: None,
                md5: None,
                uploaded: None,
                size: None,
                width: None,
                height: None,
                duration_ms: None,
            })
            .collect();
        p
    }

    fn test_core(tmp: &Path, app: &tauri::App<crate::core::Rt>) -> (Core, Settings) {
        let db = crate::db::Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let old_s = Settings {
            download_root: tmp.join("dl").to_string_lossy().into_owned(),
            creator_template: "{site}/{service}/{creator}".into(),
            ..Default::default()
        };
        let core = Core::new(
            app.handle().clone(),
            db,
            http,
            old_s.clone(),
            crate::storage::Dirs::for_test(tmp),
        );
        (core, old_s)
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn move_file_only_discards_verified_duplicates_or_own_sidecars() {
        let workspace = tempfile::tempdir().unwrap();
        let tmp = workspace.path();
        let app = tauri::test::mock_app();
        let (core, _) = test_core(tmp, &app);
        let source = tmp.join("source");
        let target = tmp.join("target");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&target).unwrap();

        for (label, name, contents, unreadable, remove) in [
            ("identical", "asset.bin", b"same".as_slice(), [false, false], true),
            ("different bytes", "asset.bin", b"diff", [false, false], false),
            ("different size", "asset.bin", b"longer", [false, false], false),
            ("cannot read source", "asset.bin", b"same", [true, false], false),
            ("cannot read destination", "asset.bin", b"same", [false, true], false),
            ("cannot read either", "asset.bin", b"same", [true, true], false),
            ("generated sidecar", "post.json", b"diff", [false, false], true),
        ] {
            let from = source.join(name);
            let to = target.join(name);
            std::fs::write(&from, b"same").unwrap();
            std::fs::write(&to, contents).unwrap();
            let locked: Vec<_> = [&from, &to].into_iter().zip(unreadable)
                .filter_map(|(path, lock)| lock.then_some(path)).collect();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for path in &locked {
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0)).unwrap();
                }
            }
            #[cfg(windows)]
            let handles: Vec<_> = {
                use std::os::windows::fs::OpenOptionsExt;
                locked.iter().map(|path| std::fs::OpenOptions::new().read(true).share_mode(0)
                    .open(path).unwrap()).collect()
            };

            // Exercise content-read errors, not the early "missing source" path.
            assert_eq!(std::fs::metadata(&from).unwrap().len(), 4, "{label}");
            assert_eq!(std::fs::metadata(&to).unwrap().len(), contents.len() as u64, "{label}");
            for (path, lock) in [&from, &to].into_iter().zip(unreadable) {
                assert_eq!(std::fs::File::open(path).is_err(), lock, "{label}");
            }
            let mut progress = MoveProgress::default();
            let result = move_file(&core, &from, &to, &mut progress);
            #[cfg(windows)]
            drop(handles);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for path in locked.into_iter().filter(|path| path.exists()) {
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
                }
            }
            result.unwrap();
            assert_eq!(std::fs::read(&to).unwrap(), contents, "{label}");
            assert_eq!(progress.files, u64::from(remove), "{label}");
            if remove {
                assert!(!from.exists(), "{label}");
                assert!(progress.conflicts.is_empty(), "{label}");
            } else {
                assert_eq!(std::fs::read(&from).unwrap(), b"same", "{label}");
                assert_eq!(progress.conflicts, [from.to_string_lossy().into_owned()], "{label}");
            }
        }
    }

    #[test]
    fn rearranges_files_folders_and_the_library() {
        let workspace = tempfile::tempdir().unwrap();
        let tmp = workspace.path();
        let app = tauri::test::mock_app();
        let (core, old_s) = test_core(tmp, &app);

        let a = post("1", 1_767_744_000, &["a.png", "b.png"]);
        let pp = paths::post_paths(&old_s, &a, "Artist");
        std::fs::create_dir_all(&pp.post_dir).unwrap();
        std::fs::write(&pp.metadata, b"{}").unwrap();
        std::fs::write(pp.post_dir.join("notes.txt"), b"mine").unwrap();
        let conn = core.db.conn().unwrap();
        conn.execute(
            "INSERT INTO posts (site, service, creator_id, id, title, published, has_detail, data, fetched_at)
             VALUES ('kemono', 'patreon', '42', '1', 'Hello', ?1, 1, ?2, 0)",
            params![a.published, serde_json::to_string(&a).unwrap()],
        )
        .unwrap();
        for (i, f) in a.files.iter().enumerate() {
            let dest = pp.post_dir.join(paths::file_name(&old_s, &a, f, i, 2));
            std::fs::write(&dest, f.name.as_bytes()).unwrap();
            conn.execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, size, completed_at)
                 VALUES ('kemono', 'patreon', '42', '1', ?1, ?2, ?3, 5, 0)",
                params![f.url, dest.to_string_lossy(), f.name],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO downloads (site, service, creator_id, creator_name, post_id, url, dest, name, status, created_at, updated_at)
                 VALUES ('kemono', 'patreon', '42', 'Artist', '1', ?1, ?2, ?3, 'done', 0, 0)",
                params![f.url, dest.to_string_lossy(), f.name],
            )
            .unwrap();
        }
        drop(conn);

        let mut new_s = old_s.clone();
        new_s.creator_template = "{service}/{creator}".into();
        new_s.file_template = "{filename}".into();
        let p = rearrange(&core, &old_s, &new_s).unwrap();
        assert!(p.conflicts.is_empty(), "{:?}", p.conflicts);

        let npp = paths::post_paths(&new_s, &a, "Artist");
        assert!(npp
            .post_dir
            .starts_with(tmp.join("dl").join("patreon").join("Artist")));
        assert!(npp.post_dir.join("a.png").is_file());
        assert!(npp.post_dir.join("b.png").is_file());
        assert!(npp.metadata.is_file());
        assert!(npp.post_dir.join("notes.txt").is_file());
        // The old site folder is gone.
        assert!(!tmp.join("dl").join("kemono").exists());
        let conn = core.db.conn().unwrap();
        let dests: Vec<String> = conn
            .prepare("SELECT dest FROM library_files ORDER BY dest")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(
            dests,
            vec![
                npp.post_dir.join("a.png").to_string_lossy().into_owned(),
                npp.post_dir.join("b.png").to_string_lossy().into_owned()
            ]
        );
        let queued: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM downloads WHERE dest LIKE ?1",
                params![format!("{}%", npp.post_dir.to_string_lossy())],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(queued, 2);
        drop(conn);

        let mut nested = new_s.clone();
        nested.post_template = format!("{}/{{date}}", new_s.post_template);
        let nested_pp = paths::post_paths(&nested, &a, "Artist");
        assert!(nested_pp.post_dir.starts_with(&npp.post_dir));
        assert_ne!(nested_pp.post_dir, npp.post_dir);
        let progress = rearrange(&core, &new_s, &nested).unwrap();
        assert!(progress.conflicts.is_empty());
        assert!(nested_pp.post_dir.join("a.png").is_file());
        assert!(nested_pp.post_dir.join("notes.txt").is_file());
        let dest: String = core.db.conn().unwrap().query_row(
            "SELECT dest FROM library_files WHERE name='a.png'", [], |r| r.get(0)
        ).unwrap();
        assert_eq!(dest, nested_pp.post_dir.join("a.png").to_string_lossy());
    }

    /// A rearranging stopped partway (one post moved, one caught between a
    /// file being moved and the library being told) carries on from the
    /// noted pattern, counts posts (not bytes), and then saves the pattern.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_interrupted_rearranging_carries_on() {
        let workspace = tempfile::tempdir().unwrap();
        let tmp = workspace.path();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let old_s = Settings {
            download_root: tmp.join("dl").to_string_lossy().into_owned(),
            creator_template: "{site}/{service}/{creator}".into(),
            ..Default::default()
        };
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            old_s.clone(),
            crate::storage::Dirs::for_test(tmp),
        ));
        let mut new_s = old_s.clone();
        new_s.creator_template = "{service}/{creator}".into();

        let posts = [
            post("1", 1_767_744_000, &["a.png", "b.png"]),
            post("2", 1_767_830_400, &["c.png", "d.png"]),
        ];
        let conn = core.db.conn().unwrap();
        for p in &posts {
            let pp = paths::post_paths(&old_s, p, "42");
            std::fs::create_dir_all(&pp.post_dir).unwrap();
            conn.execute(
                "INSERT INTO posts (site, service, creator_id, id, title, published, has_detail, data, fetched_at)
                 VALUES ('kemono', 'patreon', '42', ?1, 'Hello', ?2, 1, ?3, 0)",
                params![p.id, p.published, serde_json::to_string(p).unwrap()],
            )
            .unwrap();
            for (i, f) in p.files.iter().enumerate() {
                let dest = pp.post_dir.join(paths::file_name(&old_s, p, f, i, 2));
                std::fs::write(&dest, vec![7u8; 1000]).unwrap();
                conn.execute(
                    "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, size, completed_at)
                     VALUES ('kemono', 'patreon', '42', ?1, ?2, ?3, ?4, 1000, 0)",
                    params![p.id, f.url, dest.to_string_lossy(), f.name],
                )
                .unwrap();
            }
        }
        drop(conn);
        // Post 1 moved completely; post 2's first file moved, the library
        // not told yet (closed right then).
        let (o1, n1) = (
            paths::post_paths(&old_s, &posts[0], "42"),
            paths::post_paths(&new_s, &posts[0], "42"),
        );
        let mut p = MoveProgress::default();
        move_post(&core, &old_s, &new_s, &posts[0], &o1, &n1, &mut p).unwrap();
        let (o2, n2) = (
            paths::post_paths(&old_s, &posts[1], "42"),
            paths::post_paths(&new_s, &posts[1], "42"),
        );
        let f = &posts[1].files[0];
        let name = paths::file_name(&old_s, &posts[1], f, 0, 2);
        std::fs::create_dir_all(&n2.post_dir).unwrap();
        std::fs::rename(o2.post_dir.join(&name), n2.post_dir.join(&name)).unwrap();
        let new = Pattern::of(&new_s);
        core.db.set_setting(PENDING, &new.to_json()).unwrap();
        assert_eq!(core.settings().creator_template, "{site}/{service}/{creator}");

        // The next start.
        resume_pending(core.clone()).await;

        assert_eq!(core.settings().creator_template, "{service}/{creator}");
        assert_eq!(core.db.get_setting(PENDING).unwrap().as_deref(), Some(""));
        let dests: Vec<String> = core
            .db
            .conn()
            .unwrap()
            .prepare("SELECT dest FROM library_files ORDER BY dest")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(dests.len(), 4);
        for d in &dests {
            assert!(Path::new(d).is_file(), "missing {d}");
            assert!(
                Path::new(d).starts_with(tmp.join("dl").join("patreon")),
                "not moved: {d}"
            );
        }
        assert!(!tmp.join("dl").join("kemono").exists());

        // Progress counts posts; bytes are counted apart.
        let mut s = core.settings();
        Pattern::of(&old_s).apply(&mut s);
        let back = relayout(core.clone(), Pattern::of(&old_s)).await.unwrap();
        assert_eq!((back.posts_done, back.posts_total), (2, 2));
        assert_eq!(back.done_bytes, 4000);
    }

    /// Post folders the library has no files in (only post.json and the
    /// link file, or a file it doesn't track) are found by what's in them
    /// and moved, also when the pattern didn't change ("Rearrange now");
    /// the same post from two sites merges into one folder.
    #[tokio::test(flavor = "multi_thread")]
    async fn post_folders_without_library_files_move_too() {
        let workspace = tempfile::tempdir().unwrap();
        let tmp = workspace.path();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let s = Settings {
            download_root: tmp.join("dl").to_string_lossy().into_owned(),
            creator_template: "{service}/{creator}".into(),
            ..Default::default()
        };
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            s.clone(),
            crate::storage::Dirs::for_test(tmp),
        ));
        let dl = tmp.join("dl");
        let mut old = s.clone();
        old.creator_template = "{site}/{service}/{creator}".into();

        // cum.st post: only post.json (no stored post: rebuilt from it).
        let mut a = post("7", 1_767_744_000, &[]);
        a.site = SiteId::Cumst;
        a.service = "onlyfans".into();
        a.creator_id = "yuwki".into();
        a.title = "Selfies".into();
        let a_dir = paths::post_paths(&old, &a, "yuwki").post_dir;
        std::fs::create_dir_all(&a_dir).unwrap();
        std::fs::write(
            a_dir.join("post.json"),
            serde_json::json!({"site": "cumst", "service": "onlyfans", "creator": {"id": "yuwki", "name": "yuwki"},
                "id": "7", "title": "Selfies", "published": "2026-01-07T00:00:00+00:00"}).to_string(),
        )
        .unwrap();
        // The same Patreon post from Kemono and Pawchive: link files (and
        // an untracked video in one), the post stored.
        let b = post("9", 1_767_830_400, &[]);
        let conn = core.db.conn().unwrap();
        conn.execute(
            "INSERT INTO posts (site, service, creator_id, id, title, published, has_detail, data, fetched_at)
             VALUES ('kemono', 'patreon', '42', '9', 'Hello', ?1, 1, ?2, 0)",
            params![b.published, serde_json::to_string(&b).unwrap()],
        )
        .unwrap();
        drop(conn);
        for site in [SiteId::Kemono, SiteId::Pawchive] {
            let mut bb = b.clone();
            bb.site = site;
            let dir = paths::post_paths(&old, &bb, "42").post_dir;
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("9.url"),
                format!("[InternetShortcut]\r\nURL={}\r\n", crate::deeplink::post_link(site, "patreon", "42", "9")),
            )
            .unwrap();
            if site == SiteId::Pawchive {
                std::fs::write(dir.join("clip.mp4"), vec![1u8; 500]).unwrap();
            }
        }

        let p = relayout_with(core.clone(), Pattern::of(&s), true).await.unwrap();
        assert_eq!(p.posts_swept, 3, "{p:?}");
        assert!(p.conflicts.is_empty(), "{:?}", p.conflicts);
        let a_new = paths::post_paths(&s, &a, "yuwki").post_dir;
        assert!(a_new.join("post.json").is_file(), "{a_new:?}");
        let b_new = paths::post_paths(&s, &b, "42").post_dir;
        assert!(b_new.join("9.url").is_file());
        assert!(b_new.join("clip.mp4").is_file());
        for site in ["cumst", "kemono", "pawchive"] {
            assert!(!dl.join(site).exists(), "{site} folder left");
        }
    }

    /// Without post folders, a creator's folder holds every post's link
    /// file (and the creator's): it's never taken for a post's folder.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_creator_folder_is_not_taken_for_a_post_folder() {
        let workspace = tempfile::tempdir().unwrap();
        let tmp = workspace.path();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let s = Settings {
            download_root: tmp.join("dl").to_string_lossy().into_owned(),
            ..Default::default()
        };
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            s.clone(),
            crate::storage::Dirs::for_test(tmp),
        ));
        let b = post("9", 1_767_830_400, &[]);
        core.db
            .conn()
            .unwrap()
            .execute(
                "INSERT INTO posts (site, service, creator_id, id, title, published, has_detail, data, fetched_at)
                 VALUES ('kemono', 'patreon', '42', '9', 'Hello', ?1, 1, ?2, 0)",
                params![b.published, serde_json::to_string(&b).unwrap()],
            )
            .unwrap();
        let creator = tmp.join("dl").join("flat").join("42");
        std::fs::create_dir_all(&creator).unwrap();
        let link = |kind: &str, path: &str| format!("[InternetShortcut]\r\nURL=stashddl://{kind}/{path}\r\n");
        std::fs::write(creator.join("9.url"), link("post", "kemono/patreon/42/9")).unwrap();
        std::fs::write(creator.join("Artist.url"), link("creator", "kemono/patreon/42")).unwrap();
        std::fs::write(creator.join("other.png"), b"x").unwrap();
        let p = relayout_with(core.clone(), Pattern::of(&s), true).await.unwrap();
        assert_eq!(p.posts_swept, 0);
        assert!(creator.join("other.png").is_file() && creator.join("9.url").is_file());
    }
}
