//! The download folder's drive (how full it is) and moving every download
//! to a new folder.
//!
//! A move holds the queue and pauses running downloads, moves the folder's
//! contents (a rename on the same drive; copy, then delete, across drives),
//! points the library and the queue at the new paths, saves the setting and
//! resumes what it paused. Files that already exist at the destination are
//! left where they are and reported.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use r2d2_sqlite::rusqlite::params;
use serde::Serialize;
use tauri::Emitter;

use crate::core::Core;
use crate::error::{Error, Result};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskUsage {
    /// The download folder (absolute).
    pub root: String,
    /// The drive's size and free space; None when it can't be read.
    pub total: Option<u64>,
    pub free: Option<u64>,
    /// What the library holds in the folder (from the library, not a scan).
    pub library_bytes: u64,
    pub library_files: u64,
}

/// The nearest existing folder at or above `p` (a new download folder may
/// not exist yet; its drive is what counts).
fn existing_ancestor(p: &Path) -> Option<&Path> {
    p.ancestors().find(|a| a.exists())
}

/// Capacity and space available to the app on the volume containing `root`.
pub(crate) fn drive_space(root: &Path) -> (Option<u64>, Option<u64>) {
    let stats = existing_ancestor(root).and_then(|a| fs4::statvfs(a).ok());
    (stats.as_ref().map(|s| s.total_space()), stats.as_ref().map(|s| s.available_space()))
}

/// How full the drive of `root` is.
pub fn disk_usage(core: &Core, root: &Path) -> Result<DiskUsage> {
    let (total, free) = drive_space(root);
    let prefix = with_sep(root);
    let (files, bytes): (i64, Option<i64>) = core.db.conn()?.query_row(
        "SELECT COUNT(*), SUM(size) FROM library_files WHERE substr(dest, 1, ?2) = ?1",
        params![prefix, prefix.chars().count() as i64],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(DiskUsage {
        root: root.to_string_lossy().into_owned(),
        total,
        free,
        library_bytes: bytes.unwrap_or(0).max(0) as u64,
        library_files: files.max(0) as u64,
    })
}

/// `path` with a trailing separator, for prefix matches that don't catch
/// `/Downloads2` when looking for `/Downloads`.
fn with_sep(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if s.ends_with(std::path::MAIN_SEPARATOR) {
        s
    } else {
        format!("{s}{}", std::path::MAIN_SEPARATOR)
    }
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MoveProgress {
    pub done_bytes: u64,
    pub total_bytes: u64,
    /// Rearranging into a new folder pattern: posts done, and of how many.
    pub posts_done: u64,
    pub posts_total: u64,
    /// Posts left where they are: StashDDL has no details stored for them
    /// (title, date), so the pattern can't place them.
    pub posts_skipped: u64,
    /// Post folders without library files (only post.json and the link
    /// file, say) moved to where the pattern puts them.
    pub posts_swept: u64,
    pub files: u64,
    /// Files left in the old folder because the new one already had a file
    /// by that name.
    pub conflicts: Vec<String>,
    pub finished: bool,
    pub error: Option<String>,
}

pub(crate) fn emit(core: &Core, p: &MoveProgress) {
    let _ = core.app.emit("move-progress", p.clone());
}

/// Size of everything under `p`.
fn tree_bytes(p: &Path) -> u64 {
    let Ok(m) = std::fs::symlink_metadata(p) else {
        return 0;
    };
    if m.is_dir() {
        std::fs::read_dir(p)
            .map(|rd| rd.flatten().map(|e| tree_bytes(&e.path())).sum())
            .unwrap_or(0)
    } else {
        m.len()
    }
}

/// Move `from` to `to`: folders are merged into existing ones, files are
/// renamed (or copied and deleted across drives). Existing files at `to`
/// are never overwritten.
pub(crate) fn move_tree(core: &Core, from: &Path, to: &Path, p: &mut MoveProgress) -> Result<()> {
    let m = std::fs::symlink_metadata(from)?;
    if m.is_dir() {
        if !to.exists() && std::fs::rename(from, to).is_ok() {
            // Same drive: the whole folder in one go.
            p.done_bytes += tree_bytes(to);
            p.files += 1;
            emit(core, p);
            return Ok(());
        }
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)?.flatten() {
            move_tree(core, &e.path(), &to.join(e.file_name()), p)?;
        }
        // Gone if everything moved; kept (with the conflicts) otherwise.
        let _ = std::fs::remove_dir(from);
        return Ok(());
    }
    if to.exists() {
        p.conflicts.push(from.to_string_lossy().into_owned());
        return Ok(());
    }
    if std::fs::rename(from, to).is_err() {
        // Another drive: copy, check, then delete the original.
        let tmp = to.with_extension(format!(
            "{}.moving",
            to.extension()
                .map(|e| e.to_string_lossy().into_owned())
                .unwrap_or_default()
        ));
        let copied = std::fs::copy(from, &tmp)?;
        if copied != m.len() {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::other(format!(
                "copying {} was incomplete",
                from.display()
            )));
        }
        std::fs::rename(&tmp, to)?;
        std::fs::remove_file(from)?;
    }
    p.done_bytes += m.len();
    p.files += 1;
    if p.files % 25 == 0 {
        emit(core, p);
    }
    Ok(())
}

/// Point library and queue entries under `old` at `new`, for files that
/// are now there.
pub(crate) fn repoint(core: &Core, old: &Path, new: &Path) -> Result<()> {
    let prefix = with_sep(old);
    let n = prefix.chars().count() as i64;
    let mut conn = core.db.conn()?;
    let tx = conn.transaction()?;
    for table in ["library_files", "downloads"] {
        let rows: Vec<(i64, String)> = tx
            .prepare(&format!(
                "SELECT rowid, dest FROM {table} WHERE substr(dest, 1, ?2) = ?1"
            ))?
            .query_map(params![prefix, n], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        for (id, dest) in rows {
            let rel = &dest[prefix.len()..];
            let moved = new.join(rel);
            // Still in the old place (a conflict): leave it pointing there.
            if Path::new(&dest).exists() {
                continue;
            }
            tx.execute(
                &format!("UPDATE OR IGNORE {table} SET dest = ?2 WHERE rowid = ?1"),
                params![id, moved.to_string_lossy()],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Use `new_root` as the download folder; with `move_files`, move what's in
/// the current one there first.
pub async fn change_root(
    core: Arc<Core>,
    new_root: String,
    move_files: bool,
) -> Result<MoveProgress> {
    let mut s = core.settings();
    let old = crate::storage::absolute_root(&core.dirs, &s.download_root);
    let new = crate::storage::absolute_root(&core.dirs, new_root.trim());
    if new_root.trim().is_empty() {
        return Err(Error::other("choose a folder"));
    }
    if new == old {
        return Ok(MoveProgress {
            finished: true,
            ..Default::default()
        });
    }
    if move_files && (new.starts_with(&old) || old.starts_with(&new)) {
        return Err(Error::other(
            "the new folder can't be inside the current one (or the other way round)",
        ));
    }
    std::fs::create_dir_all(&new)
        .map_err(|e| Error::other(format!("can't use {}: {e}", new.display())))?;
    if move_files && old.exists() {
        let entries = owned_entries(&core, &old)?;
        let need: u64 = entries.iter().map(|e| tree_bytes(&old.join(e))).sum();
        let free = fs4::statvfs(&new).ok().map(|s| s.available_space());
        let same_drive = same_device(&old, &new);
        if let Some(free) = free.filter(|f| !same_drive && *f < need) {
            return Err(Error::other(format!(
                "not enough free space there: {} needed, {} free",
                human(need),
                human(free)
            )));
        }
        let held = hold_queue(&core).await?;
        let result = {
            let core2 = core.clone();
            let (old2, new2) = (old.clone(), new.clone());
            tauri::async_runtime::spawn_blocking(move || -> Result<MoveProgress> {
                let mut p = MoveProgress {
                    total_bytes: need,
                    ..Default::default()
                };
                emit(&core2, &p);
                for e in &entries {
                    move_tree(&core2, &old2.join(e), &new2.join(e), &mut p)?;
                }
                repoint(&core2, &old2, &new2)?;
                Ok(p)
            })
            .await
            .map_err(|e| Error::other(e.to_string()))?
        };
        // Whatever happened, the library points at where files are now.
        let _ = repoint(&core, &old, &new);
        let ok = result.is_ok();
        if ok {
            // Do not overwrite preferences changed during a long move.
            s = core.settings();
            s.download_root = new.to_string_lossy().into_owned();
            core.update_settings(s)?;
            // Only if nothing else is in it.
            let _ = std::fs::remove_dir(&old);
        }
        drop(held);
        let mut p = result.unwrap_or_else(|e| MoveProgress {
            error: Some(e.to_string()),
            ..Default::default()
        });
        p.finished = true;
        emit(&core, &p);
        if let Some(e) = &p.error {
            return Err(Error::other(format!(
                "the move stopped: {e}. Files already moved are in the new folder and the library points at them; the setting still names the old folder"
            )));
        }
        return Ok(p);
    }
    s.download_root = new.to_string_lossy().into_owned();
    core.update_settings(s)?;
    Ok(MoveProgress {
        finished: true,
        ..Default::default()
    })
}

#[cfg(unix)]
fn same_device(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_device(a: &Path, b: &Path) -> bool {
    let root = |p: &Path| {
        p.components()
            .next()
            .map(|c| c.as_os_str().to_ascii_lowercase())
    };
    root(a) == root(b)
}

/// Stop new downloads and pause the running ones (their partial files move
/// with the rest). Release the queue on every exit, including settings errors.
pub(crate) struct QueueHold<'a> {
    core: &'a Core,
    paused: Vec<i64>,
}

impl Drop for QueueHold<'_> {
    fn drop(&mut self) {
        release_queue(self.core, &self.paused);
    }
}

pub(crate) async fn hold_queue(core: &Core) -> Result<QueueHold<'_>> {
    // An update waits until the files are moved (see `updates::wait_for_idle`).
    if core.update_gate.moving.swap(true, Ordering::SeqCst) {
        return Err(Error::other("a file move is already in progress"));
    }
    core.update_gate.draining.store(true, Ordering::SeqCst);
    let mut hold = QueueHold { core, paused: Vec::new() };
    let ids: Vec<i64> = core.active.lock().keys().copied().collect();
    for id in ids {
        crate::download::pause(core, id)?;
        hold.paused.push(id);
    }
    for _ in 0..100 {
        if core.active.lock().is_empty() {
            return Ok(hold);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    if !core.active.lock().is_empty() {
        return Err(Error::other("running downloads didn't stop; try again"));
    }
    Ok(hold)
}

fn release_queue(core: &Core, paused: &[i64]) {
    for id in paused {
        let _ = crate::download::resume(core, *id);
    }
    core.update_gate.moving.store(false, Ordering::SeqCst);
    // An update waiting to install keeps new downloads on hold.
    if !core.update_gate.busy.load(Ordering::SeqCst) {
        core.update_gate.draining.store(false, Ordering::SeqCst);
    }
    core.dl_wake.notify_one();
}

/// `1.5 GB`.
fn human(b: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", units[i])
}

/// The folders (and files) directly in `root` that hold downloads: only
/// these are moved, so other things kept in the same folder stay put.
fn owned_entries(core: &Core, root: &Path) -> Result<Vec<std::ffi::OsString>> {
    let prefix = with_sep(root);
    let n = prefix.chars().count() as i64;
    let conn = core.db.conn()?;
    let mut out: Vec<std::ffi::OsString> = Vec::new();
    for table in ["library_files", "downloads"] {
        let dests: Vec<String> = conn
            .prepare(&format!(
                "SELECT dest FROM {table} WHERE substr(dest, 1, ?2) = ?1"
            ))?
            .query_map(params![prefix, n], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        for d in dests {
            if let Some(first) = Path::new(&d[prefix.len()..]).components().next() {
                let name = first.as_os_str().to_os_string();
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
    }
    // A download's partial file sits next to it (`name.part`).
    let mut more = Vec::new();
    for name in &out {
        let part = format!("{}.part", name.to_string_lossy());
        if root.join(&part).exists() {
            more.push(std::ffi::OsString::from(part));
        }
    }
    out.extend(more);
    Ok(out.into_iter().filter(|n| root.join(n).exists()).collect())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use r2d2_sqlite::rusqlite::params;

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;

    #[tokio::test]
    async fn moves_only_downloads_and_repoints_the_library() {
        let workspace = tempfile::tempdir().unwrap();
        let tmp = workspace.path();
        let old = tmp.join("old");
        let new = tmp.join("new");
        let post = old.join("pawchive").join("artist").join("post");
        std::fs::create_dir_all(&post).unwrap();
        std::fs::write(post.join("01 a.mp4"), b"video").unwrap();
        std::fs::write(post.join("02 b.mp4.part"), b"half").unwrap();
        // Not ours: stays where it is.
        std::fs::write(old.join("notes.txt"), b"mine").unwrap();

        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let settings = Settings {
            download_root: old.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            settings,
            crate::storage::Dirs::for_test(tmp),
        ));
        let a = post.join("01 a.mp4").to_string_lossy().into_owned();
        let b = post.join("02 b.mp4").to_string_lossy().into_owned();
        let conn = db.conn().unwrap();
        conn.execute(
            "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, size, completed_at)
             VALUES ('pawchive', 'patreon', '1', '2', 'u1', ?1, 'a.mp4', 5, 0)",
            params![a],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO downloads (site, service, creator_id, creator_name, post_id, post_title, url, dest, name,
               status, priority, created_at, updated_at)
             VALUES ('pawchive', 'patreon', '1', 'artist', '2', 'post', 'u2', ?1, 'b.mp4', 'paused', 0, 0, 0)",
            params![b],
        )
        .unwrap();
        drop(conn);

        let usage = super::disk_usage(&core, &old).unwrap();
        assert_eq!((usage.library_files, usage.library_bytes), (1, 5));
        assert!(usage.total.is_some() && usage.free.is_some());

        let p = super::change_root(core.clone(), new.to_string_lossy().into_owned(), true)
            .await
            .unwrap();
        assert!(p.finished && p.error.is_none() && p.conflicts.is_empty());
        let moved = new.join("pawchive").join("artist").join("post");
        assert!(moved.join("01 a.mp4").is_file());
        assert!(moved.join("02 b.mp4.part").is_file());
        assert!(old.join("notes.txt").is_file());
        assert!(!old.join("pawchive").exists());
        let conn = db.conn().unwrap();
        let dest: String = conn
            .query_row("SELECT dest FROM library_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(dest, moved.join("01 a.mp4").to_string_lossy());
        let dest: String = conn
            .query_row("SELECT dest FROM downloads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(dest, moved.join("02 b.mp4").to_string_lossy());
        drop(conn);
        // If the original still exists alongside the candidate, the candidate
        // could be another file. Repointing must leave the old path alone.
        std::fs::create_dir_all(&post).unwrap();
        std::fs::write(post.join("01 a.mp4"), b"original").unwrap();
        db.conn().unwrap().execute("UPDATE library_files SET dest = ?1", params![a]).unwrap();
        super::repoint(&core, &old, &new).unwrap();
        let dest: String = db.conn().unwrap()
            .query_row("SELECT dest FROM library_files", [], |r| r.get(0)).unwrap();
        assert_eq!(dest, a);
        assert_eq!(core.settings().download_root, new.to_string_lossy());
        assert!(!core
            .update_gate
            .draining
            .load(std::sync::atomic::Ordering::SeqCst));
    }
}
