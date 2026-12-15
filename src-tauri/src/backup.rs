//! Database backups, made before each update is installed.
//!
//! A backup is a consistent copy of the database (`VACUUM INTO`, so the app
//! can keep running meanwhile), packed as a 7z file (LZMA2, fastest level,
//! all cores) that 7-Zip opens too. It is named after the version that used
//! the database, not the one being installed:
//! `<data>/backups/stashddl-v0.2.512-2026-12-11_1830.7z`. The newest few are
//! kept.
//!
//! Restoring is done at the next start, before the database is opened: the
//! app writes `backups/restore-pending` and restarts.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use serde::Serialize;

use crate::db::Db;
use crate::error::{Error, Result};

const DIR: &str = "backups";
const PREFIX: &str = "stashddl-v";
const EXT: &str = ".7z";
const ENTRY: &str = "stashddl.db";
const PENDING: &str = "restore-pending";

pub fn dir(data: &Path) -> PathBuf {
    data.join(DIR)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    /// File name in the backups folder.
    pub name: String,
    /// The app version the database was from.
    pub version: String,
    /// Unix seconds.
    pub created: i64,
    pub size: u64,
}

/// "stashddl-v0.2.512-2026-12-11_1830.7z" → "0.2.512".
fn version_of(name: &str) -> Option<String> {
    let rest = name.strip_prefix(PREFIX)?.strip_suffix(EXT)?;
    Some(rest.split_once('-').map(|(v, _)| v).unwrap_or(rest).to_string())
}

/// The backups, newest first.
pub fn list(data: &Path) -> Vec<Backup> {
    let mut out: Vec<Backup> = std::fs::read_dir(dir(data))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let version = version_of(&name)?;
            let meta = e.metadata().ok()?;
            let created = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            Some(Backup { name, version, created, size: meta.len() })
        })
        .collect();
    out.sort_by(|a, b| b.created.cmp(&a.created).then(b.name.cmp(&a.name)));
    out
}

/// Counts what is read, for the progress.
struct Counting<R, F> {
    inner: R,
    read: u64,
    on_read: F,
    skip: Option<Arc<AtomicBool>>,
}

impl<R: Read, F: FnMut(u64)> Read for Counting<R, F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if skipping(self.skip.as_deref()) {
            return Err(std::io::Error::other("database backup skipped"));
        }
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        (self.on_read)(self.read);
        Ok(n)
    }
}

/// Back up the database as it is now, for `version` (the running app's).
/// `progress` gets 0–100; `threads` limits the cores used for packing.
/// Keeps the newest `keep` backups.
pub fn create(
    db: &Db,
    data: &Path,
    version: &str,
    keep: usize,
    threads: u32,
    progress: impl FnMut(u8),
) -> Result<PathBuf> {
    create_with_skip(db, data, version, keep, threads, progress, None)
}

fn skipping(skip: Option<&AtomicBool>) -> bool {
    skip.is_some_and(|flag| flag.load(Ordering::SeqCst))
}

pub(crate) fn create_with_skip(
    db: &Db,
    data: &Path,
    version: &str,
    keep: usize,
    threads: u32,
    mut progress: impl FnMut(u8),
    skip: Option<Arc<AtomicBool>>,
) -> Result<PathBuf> {
    let dir = dir(data);
    std::fs::create_dir_all(&dir)?;
    // A manual backup can run at the same time; clean up only our own files.
    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);
    let temp = format!("{}-{}", std::process::id(), NEXT_TEMP.fetch_add(1, Ordering::Relaxed));
    let snapshot = dir.join(format!(".snapshot-{temp}.db"));
    let db_size = std::fs::metadata(data.join(crate::storage::DB_FILE)).map(|m| m.len()).unwrap_or(0)
        + std::fs::metadata(data.join(format!("{}-wal", crate::storage::DB_FILE))).map(|m| m.len()).unwrap_or(0);
    // Room for the copy and the packed file (about a fifth of it).
    if let Some(free) = crate::sources::free_space(&dir) {
        if free < db_size + db_size / 4 + (256 << 20) {
            return Err(Error::other(format!(
                "not enough free space for a database backup ({} MB needed, {} MB free)",
                (db_size + db_size / 4) >> 20,
                free >> 20
            )));
        }
    }

    // 1. A consistent copy (0–40 %), its progress read from the copy's size.
    progress(0);
    let copy = {
        let db = db.clone();
        let snapshot = snapshot.clone();
        let skip = skip.clone();
        std::thread::spawn(move || -> Result<()> {
            let mut conn = db.conn()?;
            if let Some(flag) = skip {
                conn.progress_handler(1_000, Some(move || skipping(Some(&flag))))?;
                let copied = conn.execute("VACUUM INTO ?1", [snapshot.to_string_lossy().as_ref()]);
                // The connection is pooled; do not leave this callback on it.
                conn.progress_handler(0, None::<fn() -> bool>)?;
                copied?;
            } else {
                conn.execute("VACUUM INTO ?1", [snapshot.to_string_lossy().as_ref()])?;
            }
            Ok(())
        })
    };
    let total = db_size.max(1);
    let mut last = 0u8;
    while !copy.is_finished() {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let now = std::fs::metadata(&snapshot).map(|m| m.len()).unwrap_or(0);
        let p = ((now.min(total) * 40) / total) as u8;
        if p != last {
            last = p;
            progress(p);
        }
    }
    let copied = copy.join().unwrap_or_else(|_| Err(Error::other("the copy stopped")));
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&snapshot);
        return Err(Error::other(format!("database backup failed: {e}")));
    }
    progress(40);

    // 2. Pack it (40–100 %).
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H%M%S-%f");
    let name = format!("{PREFIX}{version}-{stamp}-{temp}{EXT}");
    let part = dir.join(format!("{name}.{temp}.part"));
    let packed = (|| -> Result<()> {
        if skipping(skip.as_deref()) {
            return Err(Error::other("database backup skipped"));
        }
        use sevenz_rust2::encoder_options::Lzma2Options;
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration};
        let total = std::fs::metadata(&snapshot)?.len().max(1);
        let mut w = ArchiveWriter::create(&part).map_err(|e| Error::other(e.to_string()))?;
        w.set_content_methods(vec![EncoderConfiguration::from(Lzma2Options::from_level_mt(
            1,
            threads.max(1),
            4 << 20,
        ))]);
        let mut last = 40u8;
        let reader = Counting {
            inner: std::fs::File::open(&snapshot)?,
            read: 0,
            skip: skip.clone(),
            on_read: |n: u64| {
                let p = 40 + ((n.min(total) * 60) / total) as u8;
                if p != last {
                    last = p;
                    progress(p.min(99));
                }
            },
        };
        w.push_archive_entry(ArchiveEntry::from_path(&snapshot, ENTRY.to_string()), Some(reader))
            .map_err(|e| Error::other(e.to_string()))?;
        w.finish().map_err(|e| Error::other(e.to_string()))?;
        if skipping(skip.as_deref()) {
            return Err(Error::other("database backup skipped"));
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&snapshot);
    if let Err(e) = packed {
        let _ = std::fs::remove_file(&part);
        return Err(Error::other(format!("database backup failed: {e}")));
    }
    let path = dir.join(&name);
    if let Err(e) = std::fs::rename(&part, &path) {
        let _ = std::fs::remove_file(&part);
        return Err(e.into());
    }
    progress(100);
    rotate(data, keep);
    Ok(path)
}

/// Keep the newest `keep` backups.
fn rotate(data: &Path, keep: usize) {
    for b in list(data).into_iter().skip(keep.max(1)) {
        match std::fs::remove_file(dir(data).join(&b.name)) {
            Ok(()) => log::info!("removed old database backup {}", b.name),
            Err(e) => log::warn!("couldn't remove old database backup {}: {e}", b.name),
        }
    }
}

/// Restore `name` at the next start.
pub fn mark_restore(data: &Path, name: &str) -> Result<()> {
    if version_of(name).is_none() || name.contains(['/', '\\']) || !dir(data).join(name).is_file() {
        return Err(Error::other("no such backup"));
    }
    std::fs::write(dir(data).join(PENDING), name)?;
    Ok(())
}

/// At startup, before the database is opened: put a backup marked for
/// restoring in its place. The database it replaces is kept as
/// `stashddl.db.before-restore`.
pub fn apply_pending(data: &Path) {
    let marker = dir(data).join(PENDING);
    let Ok(name) = std::fs::read_to_string(&marker) else { return };
    // Once only, whatever happens.
    let _ = std::fs::remove_file(&marker);
    let name = name.trim();
    match restore(data, name) {
        Ok(()) => log::info!("restored the database from {name}"),
        Err(e) => log::error!("restoring the database from {name} failed: {e}"),
    }
}

fn restore(data: &Path, name: &str) -> Result<()> {
    let archive = dir(data).join(name);
    let tmp = dir(data).join(".restore");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    sevenz_rust2::decompress_file(&archive, &tmp).map_err(|e| Error::other(e.to_string()))?;
    let restored = tmp.join(ENTRY);
    if !restored.is_file() {
        return Err(Error::other("the backup holds no database"));
    }
    let db = data.join(crate::storage::DB_FILE);
    let before = data.join(format!("{}.before-restore", crate::storage::DB_FILE));
    let _ = std::fs::remove_file(&before);
    if db.exists() {
        std::fs::rename(&db, &before)?;
    }
    for ext in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(data.join(format!("{}{ext}", crate::storage::DB_FILE)));
    }
    std::fs::rename(&restored, &db)?;
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skipping_update_backup_cleans_its_files_and_leaves_next_backup_enabled() {
        let data = std::env::temp_dir().join(format!("stashddl-skip-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let db = Db::open(&data.join(crate::storage::DB_FILE)).unwrap();
        db.set_setting("probe", "unchanged").unwrap();
        db.conn().unwrap().execute_batch(
            "CREATE TABLE sample (data BLOB);
             INSERT INTO sample VALUES (randomblob(1048576));",
        ).unwrap();
        let old = create(&db, &data, "0.2.1", 2, 1, |_| {}).unwrap();
        for threshold in [0, 41] {
            let skip = Arc::new(AtomicBool::new(false));
            let result = create_with_skip(&db, &data, "0.2.2", 2, 1, |progress| {
                if progress >= threshold {
                    skip.store(true, Ordering::SeqCst);
                }
            }, Some(skip.clone()));
            assert!(skip.load(Ordering::SeqCst));
            assert!(result.is_err());
            assert_eq!(std::fs::read_dir(dir(&data)).unwrap().count(), 1);
            assert!(old.is_file());
            assert_eq!(db.get_setting("probe").unwrap().as_deref(), Some("unchanged"));
        }
        assert!(create(&db, &data, "0.2.2", 2, 1, |_| {}).unwrap().is_file());
        assert_eq!(list(&data).len(), 2);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn backup_rotate_and_restore() {
        let data = std::env::temp_dir().join(format!("stashddl-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let db = Db::open(&data.join(crate::storage::DB_FILE)).unwrap();
        db.set_setting("probe", "one").unwrap();
        let mut seen = Vec::new();
        let first = create(&db, &data, "0.2.1", 2, 2, |p| seen.push(p)).unwrap();
        assert_eq!(seen.last(), Some(&100));
        assert!(first.file_name().unwrap().to_string_lossy().starts_with("stashddl-v0.2.1-"));
        // Rotation keeps the newest two.
        for v in ["0.2.2", "0.2.3"] {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let p = create(&db, &data, v, 2, 2, |_| {}).unwrap();
            // Distinct times for the sort.
            let t = std::time::SystemTime::now() + std::time::Duration::from_secs(v.len() as u64 + v.as_bytes()[4] as u64);
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        }
        let left: Vec<String> = list(&data).into_iter().map(|b| b.version).collect();
        assert_eq!(left, ["0.2.3", "0.2.2"]);

        db.set_setting("probe", "two").unwrap();
        let name = list(&data)[0].name.clone();
        mark_restore(&data, &name).unwrap();
        drop(db);
        apply_pending(&data);
        let db = Db::open(&data.join(crate::storage::DB_FILE)).unwrap();
        assert_eq!(db.get_setting("probe").unwrap().as_deref(), Some("one"));
        assert!(data.join(format!("{}.before-restore", crate::storage::DB_FILE)).exists());
        assert!(!dir(&data).join(PENDING).exists());
        let _ = std::fs::remove_dir_all(&data);
    }
}
