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
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::error::{Error, Result};

const DIR: &str = "backups";
const PREFIX: &str = "argonaut-v";
const LEGACY_PREFIX: &str = "stashddl-v";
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
    pub optimized: Option<bool>,
    /// Raw local rollback, sanitized, or an older unlabeled archive.
    pub mode: Option<&'static str>,
}

fn strip_backup_prefix(name: &str) -> Option<&str> {
    name.strip_prefix(PREFIX).or_else(|| name.strip_prefix(LEGACY_PREFIX))
}

/// "argonaut-v0.2.512-2026-12-11_1830.7z" → "0.2.512".
fn version_of(name: &str) -> Option<String> {
    let rest = strip_backup_prefix(name)?.strip_suffix(EXT)?;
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
            let optimized = match name.strip_suffix(EXT) {
                Some(stem) if stem.ends_with("-layout-packed") => Some(true),
                Some(stem) if stem.ends_with("-layout-original") => Some(false),
                _ => None,
            };
            let mode = if name.contains("-raw-local") { Some("raw") }
                else if name.contains("-sanitized") { Some("sanitized") } else { None };
            Some(Backup { name, version, created, size: meta.len(), optimized, mode })
        })
        .collect();
    out.sort_by(|a, b| b.created.cmp(&a.created).then(b.name.cmp(&a.name)));
    out
}

/// Counts what is read, for the progress.
struct Counting<'a, R, F> {
    inner: R,
    read: u64,
    on_read: F,
    hash: Option<&'a mut Sha256>,
    skip: Option<Arc<AtomicBool>>,
}

impl<R: Read, F: FnMut(u64)> Read for Counting<'_, R, F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if skipping(self.skip.as_deref()) {
            return Err(std::io::Error::other("database backup skipped"));
        }
        let n = self.inner.read(buf)?;
        if let Some(hash) = self.hash.as_mut() { hash.update(&buf[..n]); }
        self.read += n as u64;
        (self.on_read)(self.read);
        Ok(n)
    }
}

/// User-facing copies omit legacy account secrets; local optimizer recovery keeps them.
#[derive(Clone, Copy)]
pub(crate) enum SavedPasswords {
    Omit,
    Keep,
}

impl SavedPasswords {
    /// Only call on a detached copy. Secure delete overwrites the removed records,
    /// not merely the index that locates them.
    pub(crate) fn apply(self, conn: &rusqlite::Connection) -> Result<()> {
        if matches!(self, Self::Omit) {
            // These copies are discarded on error, so don't put old records in a journal.
            conn.execute_batch(
                "PRAGMA journal_mode=OFF; PRAGMA secure_delete=ON;
                 DELETE FROM saved_logins;
                 UPDATE host_accounts SET session = '' WHERE host IN ('gofile', 'pixeldrain');
                 DELETE FROM settings WHERE key = 'app.settings_recovery'
                   OR key GLOB 'credential_vault.*_legacy*';",
            )?;
            redact_legacy_api_keys(conn)?;
            conn.execute_batch("PRAGMA journal_mode=DELETE;")?;
        }
        Ok(())
    }
}

// Only detached, user-facing copies are cleaned here, never the active DB.
fn redact_legacy_api_keys(conn: &rusqlite::Connection) -> Result<()> {
    use rusqlite::OptionalExtension;
    let raw: Option<String> = conn.query_row(
        "SELECT value FROM settings WHERE key = 'app'", [], |r| r.get(0),
    ).optional()?;
    let Some(raw) = raw else { return Ok(()) };
    let mut settings: serde_json::Value = serde_json::from_str(&raw)?;
    if let Some(proxy) = settings.get_mut("proxy").and_then(|v| v.as_object_mut()) {
        proxy.remove("password");
        if proxy.get("host").and_then(|v| v.as_str()).is_some_and(|host| host.contains('@')) {
            proxy.remove("host");
        }
    }
    if let Some(clients) = settings.pointer_mut("/hydrus/clients").and_then(|v| v.as_array_mut()) {
        for client in clients.iter_mut().filter_map(|v| v.as_object_mut()) {
            client.remove("accessKey");
        }
    }
    if let Some(sites) = settings.pointer_mut("/boorus/sites").and_then(|v| v.as_object_mut()) {
        for site in sites.values_mut().filter_map(|v| v.as_object_mut()) {
            site.remove("apiKey");
        }
    }
    conn.execute("UPDATE settings SET value = ?1 WHERE key = 'app'", [serde_json::to_string(&settings)?])?;
    Ok(())
}

/// Back up the database as it is now, for `version` (the running app's).
/// `progress` gets 0–100; `threads` limits the cores used for packing.
/// Keeps the newest `keep` backups.
pub(crate) fn create(
    db: &Db,
    data: &Path,
    version: &str,
    keep: usize,
    threads: u32,
    passwords: SavedPasswords,
    progress: impl FnMut(u8),
) -> Result<PathBuf> {
    create_with_skip(db, data, version, keep, threads, passwords, progress, None)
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
    passwords: SavedPasswords,
    progress: impl FnMut(u8),
    skip: Option<Arc<AtomicBool>>,
) -> Result<PathBuf> {
    create_snapshot(db, data, version, keep, threads, passwords, progress, skip, false)
}

fn create_snapshot(
    db: &Db, data: &Path, version: &str, keep: usize, threads: u32,
    passwords: SavedPasswords, mut progress: impl FnMut(u8),
    skip: Option<Arc<AtomicBool>>, verify: bool,
) -> Result<PathBuf> {
    let dir = dir(data);
    std::fs::create_dir_all(&dir)?;
    // A manual backup can run at the same time; clean up only our own files.
    let temp = scratch_id();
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

    // Reserve a private empty snapshot file before SQLite writes secrets.
    // VACUUM INTO accepts an existing empty file.
    drop(private_file(&snapshot)?);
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

    let packed = (|| {
        if matches!(passwords, SavedPasswords::Omit) {
            let conn = rusqlite::Connection::open_with_flags(
                &snapshot, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
            )?;
            passwords.apply(&conn)?;
        }
        pack(&snapshot, data, version, keep, threads, passwords, &temp, 40,
             verify, None, &mut progress, skip)
    })();
    let _ = std::fs::remove_file(&snapshot);
    packed
}

fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn scratch_id() -> String {
    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);
    format!("{}-{}", std::process::id(), NEXT_TEMP.fetch_add(1, Ordering::Relaxed))
}

/// Only use during the singleton-protected maintenance boot, before Core or
/// any background worker opens the database. A busy checkpoint is a failure,
/// not permission to archive an incomplete main file.
fn prepare_cold(live: &Path) -> Result<Option<bool>> {
    use rusqlite::OpenFlags;
    let conn = rusqlite::Connection::open_with_flags(live, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let (busy, pages, copied): (i64, i64, i64) = conn.query_row(
        "PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if busy != 0 || pages != copied {
        return Err(Error::other("Database is still in use; offline backup cancelled."));
    }
    let layout = crate::db_optimization::optimized(&conn).ok();
    conn.close().map_err(|(_, e)| e)?;
    cold_sidecars(live)?;
    Ok(layout)
}

fn cold_sidecars(live: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = live.as_os_str().to_owned();
        name.push(suffix);
        if PathBuf::from(name).try_exists()? {
            return Err(Error::other("Database still has a journal or WAL; offline backup cancelled."));
        }
    }
    Ok(())
}

/// The local rollback archive retains the original database byte for byte.
/// The optional sanitized mode instead makes and scrubs a detached copy.
pub(crate) fn create_cold(
    data: &Path, version: &str, keep: usize, threads: u32,
    sanitize: bool, mut progress: impl FnMut(u8), skip: Arc<AtomicBool>,
) -> Result<PathBuf> {
    let live = data.join(crate::storage::DB_FILE);
    if skipping(Some(&skip)) {
        return Err(Error::other("database backup skipped"));
    }
    let layout = prepare_cold(&live)?;
    if sanitize {
        let db = Db::open_for_maintenance(&live)?;
        return create_snapshot(&db, data, version, keep, threads, SavedPasswords::Omit,
                               progress, Some(skip), true);
    }
    std::fs::create_dir_all(dir(data))?;
    let size = std::fs::metadata(&live)?.len();
    if let Some(free) = crate::sources::free_space(&dir(data)) {
        // A compressed archive needs no full temporary database. This is only
        // an estimate: incompressible data can still fill the destination.
        if free < size / 4 + (256 << 20) {
            return Err(Error::other("Not enough estimated free space for a local backup."));
        }
    }
    pack(&live, data, version, keep, threads, SavedPasswords::Keep, &scratch_id(),
         0, true, Some(layout), &mut progress, Some(skip))
}

fn pack(
    source: &Path, data: &Path, version: &str, keep: usize, threads: u32,
    passwords: SavedPasswords, temp: &str, start: u8, verify: bool,
    cold_layout: Option<Option<bool>>, progress: &mut impl FnMut(u8), skip: Option<Arc<AtomicBool>>,
) -> Result<PathBuf> {
    let dir = dir(data);
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H%M%S-%f");
    let layout = cold_layout.unwrap_or_else(|| rusqlite::Connection::open_with_flags(
        source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ).ok().and_then(|conn| crate::db_optimization::optimized(&conn).ok()));
    let label = match layout {
        Some(true) => "-layout-packed",
        Some(false) => "-layout-original",
        None => "",
    };
    let mode = match passwords {
        SavedPasswords::Keep => "-raw-local",
        SavedPasswords::Omit => "-sanitized",
    };
    let name = format!("{PREFIX}{version}-{stamp}-{temp}{mode}{label}{EXT}");
    let part = dir.join(format!("{name}.{temp}.part"));
    let output = private_file(&part)?;
    let packed = (|| -> Result<()> {
        if skipping(skip.as_deref()) {
            return Err(Error::other("database backup skipped"));
        }
        // A raw source must remain free of sidecars after the layout read.
        let raw_live = cold_layout.is_some();
        if raw_live { cold_sidecars(source)?; }
        let original = std::fs::metadata(source)?;
        use sevenz_rust2::encoder_options::Lzma2Options;
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration};
        let total = original.len().max(1);
        let mut w = ArchiveWriter::new(output).map_err(|e| Error::other(e.to_string()))?;
        w.set_content_methods(vec![EncoderConfiguration::from(Lzma2Options::from_level_mt(
            1, threads.max(1), 4 << 20,
        ))]);
        let end = if verify { 85 } else { 100 };
        let mut last = start;
        let mut hash = Sha256::new();
        let reader = Counting {
            inner: std::fs::File::open(source)?,
            read: 0,
            hash: verify.then_some(&mut hash),
            skip: skip.clone(),
            on_read: |n: u64| {
                let p = start + ((n.min(total) * u64::from(end - start)) / total) as u8;
                if p != last { last = p; progress(p.min(99)); }
            },
        };
        w.push_archive_entry(ArchiveEntry::from_path(source, ENTRY.to_string()), Some(reader))
            .map_err(|e| Error::other(e.to_string()))?;
        w.finish().map_err(|e| Error::other(e.to_string()))?.sync_all()?;
        if verify {
            let mut last = 85;
            verify_archive(&part, original.len(), hash.finalize().into(), &mut |n| {
                let pct = (85 + n.min(total) * 14 / total) as u8;
                if pct != last { progress(pct); last = pct; }
            }, skip.as_deref())?;
        }
        if raw_live {
            cold_sidecars(source)?;
            let now = std::fs::metadata(source)?;
            if now.len() != original.len() || now.modified()? != original.modified()? {
                return Err(Error::other("Database changed during the offline backup."));
            }
        }
        if skipping(skip.as_deref()) {
            return Err(Error::other("database backup skipped"));
        }
        Ok(())
    })();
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

fn verify_archive(
    path: &Path, expected_size: u64, expected_hash: [u8; 32],
    progress: &mut impl FnMut(u64), skip: Option<&AtomicBool>,
) -> Result<()> {
    use sevenz_rust2::{ArchiveReader, Password};
    let mut archive = ArchiveReader::new(std::fs::File::open(path)?, Password::empty())
        .map_err(|e| Error::other(e.to_string()))?;
    let files = &archive.archive().files;
    if files.len() != 1 || files[0].name() != ENTRY || files[0].is_directory()
        || files[0].size() != expected_size {
        return Err(Error::other("backup archive has an unexpected entry"));
    }
    let mut hash = Sha256::new();
    let mut length = 0u64;
    archive.for_each_entries(|_, reader| {
        let mut buf = [0u8; 64 * 1024];
        loop {
            if skipping(skip) { return Err(std::io::Error::other("database backup skipped").into()); }
            let n = reader.read(&mut buf)?;
            if n == 0 { break; }
            hash.update(&buf[..n]);
            length += n as u64;
            progress(length);
        }
        Ok(true)
    }).map_err(|e| Error::other(e.to_string()))?;
    if length != expected_size || <[u8; 32]>::from(hash.finalize()) != expected_hash {
        return Err(Error::other("backup archive checksum did not match"));
    }
    Ok(())
}

/// Keep the newest `keep` new backups; leave legacy backups untouched.
fn rotate(data: &Path, keep: usize) {
    for b in list(data).into_iter().filter(|b| b.name.starts_with(PREFIX)).skip(keep.max(1)) {
        match std::fs::remove_file(dir(data).join(&b.name)) {
            Ok(()) => log::info!("removed old database backup {}", b.name),
            Err(e) => log::warn!("couldn't remove old database backup {}: {e}", b.name),
        }
    }
}

fn scratch_pid(name: &str) -> Option<u32> {
    let stamp = if let Some(snapshot) = name.strip_prefix(".snapshot-") {
        snapshot.strip_suffix(".db")?
    } else {
        let (archive, stamp) = strip_backup_prefix(name)?.strip_suffix(".part")?.rsplit_once(".7z.")?;
        if archive.is_empty() {
            return None;
        }
        stamp
    };
    let (pid, nonce) = stamp.split_once('-')?;
    nonce.parse::<usize>().ok()?;
    pid.parse::<u32>().ok().filter(|pid| *pid != 0)
}

/// Only recognize our exact scratch names and require evidence that the
/// owning process is no longer running. A reused PID is left alone.
pub(crate) fn clean_abandoned(data: &Path) {
    let Ok(entries) = std::fs::read_dir(dir(data)) else { return };
    let scratch: Vec<_> = entries.flatten().filter_map(|entry| {
        let pid = scratch_pid(entry.file_name().to_str()?)?;
        (pid != std::process::id() && entry.file_type().ok()?.is_file())
            .then_some((entry.path(), sysinfo::Pid::from_u32(pid)))
    }).collect();
    if scratch.is_empty() {
        return;
    }
    let mut processes = sysinfo::System::new();
    processes.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All, true, sysinfo::ProcessRefreshKind::nothing(),
    );
    // If process enumeration is unavailable, do not clean anything.
    if processes.process(sysinfo::Pid::from_u32(std::process::id())).is_none() {
        return;
    }
    for (path, pid) in scratch {
        if processes.process(pid).is_none() {
            if let Err(e) = std::fs::remove_file(&path) {
                log::warn!("could not remove abandoned backup scratch file: {e}");
            }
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
/// a file ending in `.before-restore`.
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

/// Never replace the open database or delete its SQLite sidecars.
fn restore(data: &Path, name: &str) -> Result<()> {
    if version_of(name).is_none() || name.contains(['/', '\\']) {
        return Err(Error::other("invalid backup name"));
    }
    let archive = dir(data).join(name);
    let tmp = tempfile::Builder::new().prefix(".restore-").tempdir_in(data)?;
    sevenz_rust2::decompress_file(&archive, tmp.path()).map_err(|e| Error::other(e.to_string()))?;
    let restored = tmp.path().join(ENTRY);
    if !restored.is_file() {
        return Err(Error::other("the backup holds no database"));
    }
    {
        let conn = rusqlite::Connection::open_with_flags(
            &restored, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        crate::db::add_functions(&conn)?;
        let readout: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        conn.prepare("SELECT key, value FROM settings LIMIT 1")?;
        if readout != "ok" {
            return Err(Error::other("the backup database did not pass verification"));
        }
    }
    let db = data.join(crate::storage::DB_FILE);
    let before = data.join(format!("{}.before-restore", crate::storage::DB_FILE));
    if db.try_exists()? {
        let old = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        crate::db::add_functions(&old)?;
        old.busy_timeout(std::time::Duration::from_secs(5))?;
        let (busy, log, copied): (i64, i64, i64) = old.query_row(
            "PRAGMA wal_checkpoint(TRUNCATE)", [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if busy != 0 || log != copied {
            return Err(Error::other("database is still in use"));
        }
        drop(old);
        // A last closed SQLite connection normally removes both sidecars.
        // Never replace while an active writer or non-empty WAL remains.
        for ext in ["-wal", "-shm"] {
            if data.join(format!("{}{ext}", crate::storage::DB_FILE)).try_exists()? {
                return Err(Error::other(format!("database sidecar {ext} is still in use")));
            }
        }
        let saved = tmp.path().join("previous.db");
        std::fs::copy(&db, &saved)?;
        std::fs::File::options().write(true).open(&saved)?.sync_all()?;
        std::fs::rename(&saved, &before)?;
    }
    // A failure to publish, including a Windows sharing violation, leaves
    // the existing database at its original path.
    std::fs::File::options().write(true).open(&restored)?.sync_all()?;
    std::fs::rename(&restored, &db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_backup_and_export_omit_passwords_but_optimizer_copies_keep_them() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let live = data.join(crate::storage::DB_FILE);
        let db = Db::open(&live).unwrap();
        db.set_setting("probe", "kept").unwrap();
        const PASSWORD: &str = "disposable-password-42";
        db.set_setting("app", &serde_json::json!({
            "unrelated": true,
            "proxy": {"password": PASSWORD},
            "hydrus": {"clients": [{"accessKey": PASSWORD}]},
            "boorus": {"sites": {"fixture": {"apiKey": PASSWORD}}}
        }).to_string()).unwrap();
        db.set_setting("app.settings_recovery", PASSWORD).unwrap();
        db.set_setting("credential_vault.proxy_legacy", PASSWORD).unwrap();
        db.conn().unwrap().execute(
            "INSERT INTO host_accounts (host, username, session, logged_in_at) VALUES ('gofile', 'fixture', ?1, 1)",
            [PASSWORD],
        ).unwrap();
        db.conn().unwrap().execute(
            "INSERT INTO saved_logins (kind, target, username, password, saved_at)
             VALUES ('site', 'test', 'user', ?1, 1)",
            [PASSWORD],
        ).unwrap();
        let stored = |path: &Path| {
            let conn = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let values = conn.query_row("SELECT count(*) FROM saved_logins", [], |r| r.get::<_, i64>(0)).unwrap();
            let probe = conn.query_row("SELECT value FROM settings WHERE key='probe'", [], |r| r.get::<_, String>(0)).unwrap();
            let bytes = std::fs::read(path).unwrap();
            let plaintext = bytes.windows(PASSWORD.len()).any(|bytes| bytes == PASSWORD.as_bytes());
            assert_eq!(probe, "kept");
            let app: String = conn.query_row("SELECT value FROM settings WHERE key='app'", [], |r| r.get(0)).unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&app).unwrap()["unrelated"], true);
            (values, plaintext)
        };
        for (keep, policy) in [(false, SavedPasswords::Omit), (true, SavedPasswords::Keep)] {
            let archive = create(&db, data, "0.2.1", 4, 1, policy, |_| {}).unwrap();
            let extracted = tempfile::tempdir().unwrap();
            sevenz_rust2::decompress_file(&archive, extracted.path()).unwrap();
            assert_eq!(stored(&extracted.path().join(ENTRY)), (i64::from(keep), keep));
            for legacy in [false, true] {
                let export = data.join(format!("copy-{keep}-{legacy}.db"));
                crate::booru_url_store::export_copy(&db, &export, legacy, policy).unwrap();
                assert_eq!(stored(&export), (i64::from(keep), keep));
            }
        }
        let conn = db.conn().unwrap();
        assert_eq!(conn.query_row("SELECT password FROM saved_logins", [], |r| r.get::<_, String>(0)).unwrap(), PASSWORD);
    }

    #[test]
    fn skipping_update_backup_cleans_its_files_and_leaves_next_backup_enabled() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().to_path_buf();
        let db = Db::open(&data.join(crate::storage::DB_FILE)).unwrap();
        db.set_setting("probe", "unchanged").unwrap();
        db.conn().unwrap().execute_batch(
            "CREATE TABLE sample (data BLOB);
             INSERT INTO sample VALUES (randomblob(1048576));",
        ).unwrap();
        let old = create(&db, &data, "0.2.1", 2, 1, SavedPasswords::Keep, |_| {}).unwrap();
        for threshold in [0, 41] {
            let skip = Arc::new(AtomicBool::new(false));
            let result = create_with_skip(&db, &data, "0.2.2", 2, 1, SavedPasswords::Omit, |progress| {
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
        assert!(create(&db, &data, "0.2.2", 2, 1, SavedPasswords::Omit, |_| {}).unwrap().is_file());
        assert_eq!(list(&data).len(), 2);
    }

    #[test]
    fn cold_rollback_preserves_exact_database_and_skips_without_partial_archive() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let live = data.join(crate::storage::DB_FILE);
        let db = Db::open(&live).unwrap();
        db.set_setting("probe", "unchanged").unwrap();
        db.conn().unwrap().execute_batch("CREATE TABLE sample (data BLOB);
            INSERT INTO sample VALUES (randomblob(1048576));").unwrap();
        drop(db);
        prepare_cold(&live).unwrap();
        let source = std::fs::read(&live).unwrap();
        let backup = create_cold(data, "0.2.1", 4, 1, false, |_| {},
                                Arc::new(AtomicBool::new(false))).unwrap();
        let unpacked = tempfile::tempdir().unwrap();
        sevenz_rust2::decompress_file(&backup, unpacked.path()).unwrap();
        assert_eq!(std::fs::read(unpacked.path().join(ENTRY)).unwrap(), source);
        assert_eq!(list(data)[0].mode, Some("raw"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777, 0o600);
        }
        for stop in [1, 90] {
            let skip = Arc::new(AtomicBool::new(false));
            assert!(create_cold(data, "0.2.2", 4, 1, false, |p| {
                if p >= stop { skip.store(true, Ordering::SeqCst); }
            }, skip.clone()).is_err());
            assert_eq!(std::fs::read_dir(dir(data)).unwrap().count(), 1);
            assert_eq!(std::fs::read(&live).unwrap(), source);
        }
        // A concurrent write or reader retaining WAL must fail safely.
        let other = rusqlite::Connection::open(&live).unwrap();
        other.execute_batch("BEGIN IMMEDIATE; UPDATE settings SET value='busy' WHERE key='probe'").unwrap();
        assert!(prepare_cold(&live).is_err());
        other.execute_batch("ROLLBACK").unwrap();
        other.execute("UPDATE settings SET value='after' WHERE key='probe'", []).unwrap();
        drop(other);
        let name = backup.file_name().unwrap().to_str().unwrap();
        mark_restore(data, name).unwrap();
        apply_pending(data);
        let restored = Db::open_for_maintenance(&live).unwrap();
        assert_eq!(restored.get_setting("probe").unwrap().as_deref(), Some("unchanged"));
        let before = data.join(format!("{}.before-restore", crate::storage::DB_FILE));
        let preserved = Db::open_for_maintenance(&before).unwrap();
        assert_eq!(preserved.get_setting("probe").unwrap().as_deref(), Some("after"));
    }

    #[test]
    fn cleans_only_recognized_scratch_from_dead_processes() {
        let data = tempfile::tempdir().unwrap();
        let dir = dir(data.path());
        std::fs::create_dir(&dir).unwrap();
        let stale = [".snapshot-999999999-0.db", "stashddl-v0.2.1.7z.999999999-0.part"];
        let current = format!(".snapshot-{}-0.db", std::process::id());
        for name in stale.into_iter().chain([current.as_str(), "unrelated.part", "stashddl-v0.2.1.7z"]) {
            std::fs::write(dir.join(name), "test").unwrap();
        }
        clean_abandoned(data.path());
        assert!(stale.iter().all(|name| !dir.join(name).exists()));
        assert!(dir.join(current).is_file());
        assert!(dir.join("unrelated.part").is_file());
        assert!(dir.join("stashddl-v0.2.1.7z").is_file());
    }

    #[test]
    fn backup_labels_snapshot_layout_and_leaves_old_archives_unknown() {
        let data = tempfile::tempdir().unwrap();
        let db = Db::open(&data.path().join(crate::storage::DB_FILE)).unwrap();
        let original = create(&db, data.path(), "0.2.1", 4, 1, SavedPasswords::Keep, |_| {}).unwrap();
        let compact = data.path().join("compact.db");
        crate::booru_url_store::export_copy(&db, &compact, false, SavedPasswords::Keep).unwrap();
        let compact = Db::open(&compact).unwrap();
        let packed = create(&compact, data.path(), "0.2.1", 4, 1, SavedPasswords::Keep, |_| {}).unwrap();
        std::fs::write(dir(data.path()).join("stashddl-v0.2.1-old.7z"), "").unwrap();
        let listed = list(data.path());
        let layout = |path: &Path| listed.iter()
            .find(|b| path.file_name().unwrap() == std::ffi::OsStr::new(&b.name))
            .unwrap().optimized;
        assert_eq!(layout(&original), Some(false));
        assert_eq!(layout(&packed), Some(true));
        assert_eq!(layout(Path::new("stashddl-v0.2.1-old.7z")), None);
    }

    #[test]
    fn backup_rotate_and_restore() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().to_path_buf();
        let db = Db::open(&data.join(crate::storage::DB_FILE)).unwrap();
        db.set_setting("probe", "one").unwrap();
        let mut seen = Vec::new();
        let first = create(&db, &data, "0.2.1", 2, 2, SavedPasswords::Keep, |p| seen.push(p)).unwrap();
        assert_eq!(seen.last(), Some(&100));
        assert!(first.file_name().unwrap().to_string_lossy().starts_with("argonaut-v0.2.1-"));
        // Rotation keeps the newest two.
        for v in ["0.2.2", "0.2.3"] {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let p = create(&db, &data, v, 2, 2, SavedPasswords::Keep, |_| {}).unwrap();
            // Distinct times for the sort.
            let t = std::time::SystemTime::now() + std::time::Duration::from_secs(v.len() as u64 + v.as_bytes()[4] as u64);
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        }
        let left: Vec<String> = list(&data).into_iter().map(|b| b.version).collect();
        assert_eq!(left, ["0.2.3", "0.2.2"]);

        db.set_setting("probe", "two").unwrap();
        let name = list(&data)[0].name.clone();
        let old_name = name.replacen(PREFIX, LEGACY_PREFIX, 1);
        std::fs::copy(dir(&data).join(&name), dir(&data).join(&old_name)).unwrap();
        mark_restore(&data, &old_name).unwrap();
        assert!(list(&data).iter().any(|b| b.name == old_name));
        drop(db);
        apply_pending(&data);
        let db = Db::open(&data.join(crate::storage::DB_FILE)).unwrap();
        assert_eq!(db.get_setting("probe").unwrap().as_deref(), Some("one"));
        let previous = Db::open(&data.join(format!("{}.before-restore", crate::storage::DB_FILE))).unwrap();
        assert_eq!(previous.get_setting("probe").unwrap().as_deref(), Some("two"));
        drop(previous);
        assert!(!dir(&data).join(PENDING).exists());
    }
}
