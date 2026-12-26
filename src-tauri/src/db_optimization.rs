//! The normal Core is never started in the maintenance session. No app worker
//! can modify the source between the backup, the compact copy and activation.
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use crate::{
    activity, backup, booru_url_store,
    core::{Core, Rt},
    db::Db,
    error::{Error, Result},
};

const REQUEST: &str = ".optimize-next-start";
const LAYOUT: &str = "database_optimization.layout";
const CURRENT: &str = "1";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Layout {
    bytes: u64,
    optimized: bool,
}

#[derive(Default)]
pub struct Session {
    error: Mutex<Option<String>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    job: Option<activity::Job>,
    error: Option<String>,
    mode: &'static str,
    sanitize: bool,
    can_choose: bool,
}

pub(crate) fn optimized(conn: &rusqlite::Connection) -> Result<bool> {
    let layout = conn.query_row(
        "SELECT (SELECT value FROM settings WHERE key=?1),
         (SELECT COUNT(*) FROM pragma_table_list WHERE schema='main'
          AND name IN ('posts', 'http_cache') AND wr=0)",
        [LAYOUT],
        |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)),
    )?;
    // v359 already rewrote both tables but did not record the layout version.
    Ok(layout.1 == 2 && layout.0.as_deref().unwrap_or(CURRENT) == CURRENT)
}

pub(crate) fn mark(conn: &rusqlite::Connection, expand: bool) -> Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        (LAYOUT, if expand { "legacy" } else { CURRENT }),
    )?;
    Ok(())
}

#[tauri::command]
pub fn database_optimization_status(core: State<'_, std::sync::Arc<Core>>) -> Result<Layout> {
    let conn = core.db.conn()?;
    let bytes = conn.query_row(
        "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
        [],
        |r| r.get::<_, i64>(0),
    )?;
    Ok(Layout {
        bytes: bytes.max(0) as u64,
        optimized: optimized(&conn)?,
    })
}

#[tauri::command]
pub fn database_optimization_start(
    app: AppHandle<Rt>,
    core: State<'_, std::sync::Arc<Core>>,
) -> Result<()> {
    use std::sync::atomic::Ordering::SeqCst;
    if core.update_gate.busy.load(SeqCst)
        || core.update_gate.moving.load(SeqCst)
        || core.update_gate.draining.load(SeqCst)
    {
        return Err(Error::other(
            "Wait for the update or file move to finish before optimizing.",
        ));
    }
    // The marker is local, one-shot and has no user-controlled paths.
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(core.dirs.data.join(REQUEST))?
        .sync_all()?;
    app.request_restart();
    Ok(())
}

#[tauri::command]
pub fn database_optimization_progress(app: AppHandle<Rt>) -> Option<Progress> {
    if let Some(session) = app.try_state::<crate::update_maintenance::Session>() {
        let error = session.error.lock().clone();
        return Some(Progress {
            job: activity::jobs().into_iter().find(|j| j.kind == "db-backup"),
            error,
            mode: "backup", sanitize: session.sanitize, can_choose: session.can_choose(),
        });
    }
    let session = app.try_state::<Session>()?;
    let error = session.error.lock().unwrap().clone();
    Some(Progress {
        job: activity::jobs()
            .into_iter()
            .find(|j| matches!(j.kind.as_str(), "db-optimize" | "booru-export")),
        error, mode: "optimize", sanitize: false, can_choose: false,
    })
}

#[tauri::command]
pub fn database_optimization_leave(app: AppHandle<Rt>) {
    if app.try_state::<crate::update_maintenance::Session>()
        .is_some_and(|s| s.error.lock().is_some()) || app
        .try_state::<Session>()
        .is_some_and(|s| s.error.lock().unwrap().is_some())
    {
        app.request_restart();
    }
}

pub(crate) fn start(app: &AppHandle<Rt>, data: &Path) -> Result<bool> {
    match fs::remove_file(data.join(REQUEST)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    app.manage(Session::default());
    crate::tray::show_main(app);
    let app = app.clone();
    let data = data.to_owned();
    let version = app.package_info().version.to_string();
    tauri::async_runtime::spawn(async move {
        let work = tauri::async_runtime::spawn_blocking(move || optimize(&data, &version)).await;
        match work {
            Ok(Ok(())) => app.request_restart(),
            Ok(Err(e)) => *app.state::<Session>().error.lock().unwrap() = Some(e.to_string()),
            Err(e) => *app.state::<Session>().error.lock().unwrap() = Some(e.to_string()),
        }
    });
    Ok(true)
}

fn optimize(data: &Path, version: &str) -> Result<()> {
    let job = activity::start("db-optimize", "Optimizing the database");
    job.detail("Checking disk space");
    let live = data.join(crate::storage::DB_FILE);
    let wal = data.join(format!("{}-wal", crate::storage::DB_FILE));
    let bytes = fs::metadata(&live)?
        .len()
        .saturating_add(fs::metadata(&wal).map_or(0, |m| m.len()));
    // Allow for the archive, the independent working DB and SQLite's temp files.
    if fs4::statvfs(data)?.available_space() < bytes.saturating_mul(4).saturating_add(256 << 20) {
        return Err(Error::other(
            "Not enough free disk space to back up and optimize safely.",
        ));
    }
    let workspace = tempfile::Builder::new().prefix(".stashddl-optimize-").tempdir_in(data)?;
    let candidate = workspace.path().join("candidate.db");

    // Opens the current schema without migrations, housekeeping or worker jobs.
    let db = Db::open_for_maintenance(&live)?;
    job.detail("Backing up the original database");
    job.progress(0, 100);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()) as u32;
    let saved = backup::create(&db, data, version, usize::MAX, threads, backup::SavedPasswords::Keep, |pct| {
        job.progress(pct.into(), 100)
    })?;
    fs::File::options().write(true).open(saved)?.sync_all()?;
    drop(job);

    booru_url_store::export_copy(&db, &candidate, false, backup::SavedPasswords::Keep)?;
    let job = activity::start("db-optimize", "Optimizing the database");
    job.detail("Activating the verified copy");
    let (log, copied) = db.checkpoint(true, 5000)?;
    if log != copied {
        return Err(Error::other(
            "The database is still in use. The original was kept.",
        ));
    }
    drop(db);
    if wal.try_exists()?
        || data
            .join(format!("{}-shm", crate::storage::DB_FILE))
            .try_exists()?
    {
        return Err(Error::other(
            "The database log is still in use. The original was kept.",
        ));
    }
    let candidate_handle = fs::File::options().write(true).open(&candidate)?;
    candidate_handle.set_permissions(fs::metadata(&live)?.permissions())?;
    candidate_handle.sync_all()?;
    drop(candidate_handle);
    // The private candidate is on the same volume. Replacing by rename never
    // streams a partial database into the live filename; the backup stays put.
    fs::rename(&candidate, &live)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_keeps_backup_and_preserves_database_values() {
        let data = tempfile::tempdir().unwrap();
        let live = data.path().join(crate::storage::DB_FILE);
        let db = Db::open(&live).unwrap();
        db.set_setting("fixture", "keep this").unwrap();
        assert!(!optimized(&db.conn().unwrap()).unwrap());
        drop(db);
        optimize(data.path(), "0.2.999").unwrap();
        assert!(!fs::read_dir(data.path()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".stashddl-optimize-")));
        assert_eq!(backup::list(data.path()).len(), 1);
        let db = Db::open(&live).unwrap();
        assert_eq!(
            db.get_setting("fixture").unwrap().as_deref(),
            Some("keep this")
        );
        assert!(optimized(&db.conn().unwrap()).unwrap());
        let backup = backup::list(data.path()).pop().unwrap();
        drop(db);
        backup::mark_restore(data.path(), &backup.name).unwrap();
        backup::apply_pending(data.path());
        let db = Db::open(&live).unwrap();
        assert_eq!(
            db.get_setting("fixture").unwrap().as_deref(),
            Some("keep this")
        );
        assert!(!optimized(&db.conn().unwrap()).unwrap());
    }

    #[test]
    fn failed_compaction_does_not_activate_the_candidate() {
        let data = tempfile::tempdir().unwrap();
        let live = data.path().join(crate::storage::DB_FILE);
        let db = Db::open(&live).unwrap();
        db.set_setting("fixture", "keep this").unwrap();
        db.conn()
            .unwrap()
            .execute_batch("CREATE TABLE cannot_repack (post_key TEXT REFERENCES posts(id));")
            .unwrap();
        drop(db);
        assert!(optimize(data.path(), "0.2.999").is_err());
        assert!(!fs::read_dir(data.path()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".stashddl-optimize-")));
        let db = Db::open_for_maintenance(&live).unwrap();
        assert_eq!(
            db.get_setting("fixture").unwrap().as_deref(),
            Some("keep this")
        );
        assert!(!optimized(&db.conn().unwrap()).unwrap());
        assert_eq!(backup::list(data.path()).len(), 1);
    }
}
