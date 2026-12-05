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
use crate::relocate::{emit, hold_queue, move_tree, release_queue, MoveProgress};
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
    let current = core.settings();
    if Pattern::of(&current) == new {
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

    core.db.set_setting(PENDING, &new.to_json())?;
    let paused = hold_queue(&core).await?;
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
    release_queue(&core, &paused);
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
            continue;
        };
        let name = creator_name(core, site, &service, &creator_id)?;
        let old_pp = paths::post_paths(old_s, &post, &name);
        let new_pp = paths::post_paths(new_s, &post, &name);
        move_post(core, old_s, new_s, &post, &old_pp, &new_pp, &mut p)?;
        old_dirs.insert(old_pp.post_dir.clone());
        if old_pp.creator_dir != new_pp.creator_dir {
            creator_dirs.insert(
                old_pp.creator_dir.clone(),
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
fn creator_name(core: &Core, site: SiteId, service: &str, creator_id: &str) -> Result<String> {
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
) -> Result<()> {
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
    drop(conn);
    let count = post.files.len();
    let target = |dest: &str, url: &str| -> PathBuf {
        let d = Path::new(dest);
        let rel = match d.strip_prefix(&old_pp.post_dir) {
            Ok(r) if has_post_folders(old_pp) => r.to_path_buf(),
            _ => PathBuf::from(d.file_name().unwrap_or_default()),
        };
        // A file named by the old file pattern gets the new one's name.
        if rel.components().count() == 1 {
            if let Some((i, f)) = post.files.iter().enumerate().find(|(_, f)| f.url == url) {
                let old_name = paths::file_name(old_s, post, f, i, count);
                if rel.as_os_str() == old_name.as_str() {
                    return new_pp
                        .post_dir
                        .join(paths::file_name(new_s, post, f, i, count));
                }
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
    // post.json and the post's link file.
    if old_pp.metadata != new_pp.metadata && old_pp.metadata.exists() {
        move_file(core, &old_pp.metadata, &new_pp.metadata, p)?;
    }
    for ext in ["url", "webloc", "desktop"] {
        let name = format!("{}.{ext}", paths::sanitize(&post.id));
        let from = old_pp.post_dir.join(&name);
        if from.exists() && old_pp.post_dir != new_pp.post_dir {
            move_file(core, &from, &new_pp.post_dir.join(&name), p)?;
        }
    }
    // Anything else in the post's own folder goes along.
    if has_post_folders(old_pp) && has_post_folders(new_pp) && old_pp.post_dir != new_pp.post_dir {
        for e in std::fs::read_dir(&old_pp.post_dir)
            .into_iter()
            .flatten()
            .flatten()
        {
            move_tree(core, &e.path(), &new_pp.post_dir.join(e.file_name()), p)?;
        }
    }
    // Point the library and the queue at where the files are now (files
    // that couldn't move keep their old place).
    let now_at = |dest: &str, to: &PathBuf| -> String {
        if Path::new(dest).exists() && !to.exists() {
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
    Ok(())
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
            && crate::download::sha256_of(from).ok() == crate::download::sha256_of(to).ok();
        if same {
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

    #[test]
    fn rearranges_files_folders_and_the_library() {
        let tmp = std::env::temp_dir().join(format!("stashddl-relayout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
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
            crate::storage::Dirs::for_test(&tmp),
        ));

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
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A rearranging stopped partway (one post moved, one caught between a
    /// file being moved and the library being told) carries on from the
    /// noted pattern, counts posts (not bytes), and then saves the pattern.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_interrupted_rearranging_carries_on() {
        let tmp = std::env::temp_dir().join(format!("stashddl-relayout2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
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
            crate::storage::Dirs::for_test(&tmp),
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
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
