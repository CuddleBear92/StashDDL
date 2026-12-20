//! One-time Windows data name migration. Runs before the normal database is opened.
//! Keep the old backup archive format and OS storage root.
use std::{fs, path::{Path, PathBuf}, time::Duration};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use crate::error::{Error, Result};

pub(crate) const DATA_DIR: &str = "Argonaut-data";
pub(crate) const DB_FILE: &str = "argonaut.db";

const OLD_DIR: &str = "StashDDL-data";
const OLD_DB: &str = "stashddl.db";
const SIDECARS: &[&str] = &["-wal", "-shm", "-journal"];

fn entry(path: &Path, directory: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if m.file_attributes() & 0x400 != 0 {
                    return Err(Error::other(format!("not moving a Windows reparse point: {}", path.display())));
                }
            }
            if m.file_type().is_symlink() || (if directory { !m.is_dir() } else { !m.is_file() }) {
                return Err(Error::other(format!("unexpected file type at {}", path.display())));
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn refuse_sidecars(root: &Path, name: &str) -> Result<()> {
    for suffix in SIDECARS {
        if entry(&root.join(format!("{name}{suffix}")), false)? {
            return Err(Error::other(format!("database sidecar {name}{suffix} is still present; close all copies of the app")));
        }
    }
    Ok(())
}

// A saved path mentioning the old directory may belong to media the app
// would otherwise mark as missing. Do not rewrite user paths on startup.
fn check_portable_paths(conn: &Connection, data_root: &Path) -> Result<()> {
    // Resolve a custom root once to catch a junction or short-name alias.
    // Do not probe every saved path or traverse remote download folders.
    let settings: Option<String> = conn.query_row(
        "SELECT value FROM settings WHERE key = 'app'", [], |r| r.get(0),
    ).optional()?;
    if let Some(settings) = settings {
        let settings: serde_json::Value = serde_json::from_str(&settings)
            .map_err(|_| Error::other("could not check the download root in the old settings"))?;
        if let Some(root) = settings.get("downloadRoot").and_then(|v| v.as_str()).filter(|p| !p.trim().is_empty()) {
            let parent = data_root.parent().ok_or_else(|| Error::other("portable data has no parent folder"))?;
            let root = parent.join(root);
            let data = data_root.canonicalize()?;
            let resolved = root.ancestors().find_map(|p| p.canonicalize().ok());
            if resolved.as_deref().is_some_and(|p| p.starts_with(&data)) {
                return Err(Error::other("the download folder is inside the data folder; move it before migrating"));
            }
        }
    }
    for (table, field) in [
        ("settings", "value"),
        ("downloads", "dest"),
        ("library_files", "dest"),
        ("library_files", "extracted_to"),
        ("archive_download_requests", "staging"),
    ] {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            [table, field], |r| r.get(0),
        )?;
        // Older releases may not contain every column.
        if exists && conn.query_row::<bool, _, _>(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE instr(lower({field}), 'stashddl-data') > 0)"),
            [], |r| r.get(0),
        )? {
            return Err(Error::other("a saved setting or file points into StashDDL-data; this profile needs a manual path review before its folder is renamed"));
        }
    }
    Ok(())
}

fn settle_database(root: &Path, name: &str, check_paths: bool) -> Result<()> {
    // No CREATE: a failed probe must not make a new library. SQLite itself
    // recovers a hot rollback journal rather than the migration deleting it.
    let path = root.join(name);
    #[cfg(windows)]
    local_parent(&path)?;
    let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    crate::db::add_functions(&conn)?;
    conn.busy_timeout(Duration::from_secs(2))?;
    conn.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE;")?;
    // A real read both identifies an app DB and exercises recovery.
    conn.query_row("SELECT COUNT(*) FROM settings", [], |r| r.get::<_, i64>(0))?;
    if check_paths {
        check_portable_paths(&conn, root)?;
    }
    conn.execute_batch("COMMIT;")?;
    let (busy, log, checkpointed): (i64, i64, i64) = conn.query_row(
        "PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if busy != 0 || log != checkpointed {
        return Err(Error::other("the old database is still in use; close all copies of the app and retry"));
    }
    conn.close().map_err(|(_, e)| e)?;
    // An exclusive connection can leave stale SHM after truncation/close.
    // Let a normal SQLite connection change modes and remove its own files.
    // This transition fails BUSY if another SQLite connection is using WAL.
    let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    crate::db::add_functions(&conn)?;
    conn.busy_timeout(Duration::from_secs(2))?;
    let journal_mode: String = conn.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    if !journal_mode.eq_ignore_ascii_case("delete") {
        return Err(Error::other("SQLite did not release the old journal mode"));
    }
    conn.close().map_err(|(_, e)| e)?;
    refuse_sidecars(root, name)
}

#[cfg(windows)]
fn local_parent(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().ok_or_else(|| Error::other("migration path has no parent"))?.canonicalize()?;
    if matches!(parent.components().next(),
        Some(std::path::Component::Prefix(p)) if matches!(p.kind(),
            std::path::Prefix::UNC(..) | std::path::Prefix::VerbatimUNC(..))) {
        return Err(Error::other("database rename on a network share has not been verified"));
    }
    Ok(parent)
}

#[cfg(windows)]
fn move_new(from: &Path, to: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{core::PCWSTR, Win32::Storage::FileSystem::MoveFileW};
    let wide = |p: &Path| -> Result<Vec<u16>> {
        // Canonicalizing only the existing parent gives Win32 a verbatim
        // (long-path safe) path even though the destination doesn't exist.
        let name = p.file_name().ok_or_else(|| Error::other("migration path has no file name"))?;
        Ok(local_parent(p)?.join(name).as_os_str().encode_wide().chain(Some(0)).collect())
    };
    let wide_from = wide(from)?;
    let wide_to = wide(to)?;
    // MoveFileW fails if the destination already exists. Do not use the
    // replacing MoveFileEx form or a copy+delete fallback.
    unsafe { MoveFileW(PCWSTR(wide_from.as_ptr()), PCWSTR(wide_to.as_ptr())) }
        .map_err(|e| Error::other(rename_failure(from, to, e.code().0, &e)))
}

#[cfg(any(windows, test))]
fn rename_failure(from: &Path, to: &Path, code: i32, error: impl std::fmt::Display) -> String {
    // The Windows binding wraps GetLastError in a FACILITY_WIN32 HRESULT.
    let hint = match code as u32 {
        // Access denied / sharing / lock violation.
        0x8007_0005 | 0x8007_0020 | 0x8007_0021 =>
            "\nFully quit all copies of The Argonaut and StashDDL, including in the system tray, then try again. If it still fails, restart Windows and retry before changing permissions on these paths or their parent folder",
        _ => "",
    };
    format!("Windows could not rename \"{}\" to \"{}\": {error}{hint}", from.display(), to.display())
}

#[cfg(all(test, not(windows)))]
fn move_new(from: &Path, to: &Path) -> Result<()> {
    if to.try_exists()? {
        return Err(Error::other("test destination already exists"));
    }
    fs::rename(from, to)?;
    Ok(())
}

fn locate_db(root: &Path) -> Result<Option<&'static str>> {
    let old = entry(&root.join(OLD_DB), false)?;
    let new = entry(&root.join(DB_FILE), false)?;
    if old && new {
        return Err(Error::other("both database names exist; neither can safely be chosen"));
    }
    if !old {
        refuse_sidecars(root, OLD_DB)?;
    }
    if !new {
        refuse_sidecars(root, DB_FILE)?;
    }
    Ok(if old { Some(OLD_DB) } else if new { Some(DB_FILE) } else { None })
}

fn migrate(root: &Path, legacy_root: Option<&Path>) -> Result<()> {
    let current_exists = entry(root, true)?;
    let old_root = legacy_root.filter(|p| *p != root);
    if let Some(old) = old_root {
        if entry(old, true)? {
            if current_exists {
                return Err(Error::other("both portable data folders exist; neither was changed"));
            }
            // Do not create an empty DB over a directory that looks like a
            // lost legacy profile. Resolve missing files before retrying.
            let name = locate_db(old)?.ok_or_else(|| Error::other("the old portable folder has no database"))?;
            settle_database(old, name, true)?;
            move_new(old, root)?;
        }
    }
    match locate_db(root)? {
        // Handles both installed mode and a restart between the two moves.
        Some(OLD_DB) => {
            settle_database(root, OLD_DB, old_root.is_some())?;
            move_new(&root.join(OLD_DB), &root.join(DB_FILE))?;
        }
        Some(_) => {}
        // A truly fresh directory may be missing or empty. Never replace
        // evidence of a previous library with a newly-created empty DB.
        None if entry(root, true)? && fs::read_dir(root)?.next().transpose()?.is_some() => {
            return Err(Error::other("this data folder is populated but has no live database"));
        }
        None => {}
    }
    Ok(())
}

pub(crate) fn prepare(app_dir: &Path, system_data: &Path, portable: bool) -> Result<PathBuf> {
    let root = if portable { app_dir.join(DATA_DIR) } else { system_data.to_owned() };
    let legacy = portable.then(|| app_dir.join(OLD_DIR));
    migrate(&root, legacy.as_deref()).map_err(|e| {
        Error::other(format!("The Argonaut could not safely migrate {}: {e}. No new library was created.", root.display()))
    })?;
    Ok(root)
}

/// A mode switch may have an old database in the *other* profile. It has
/// already run the basename migration; settle its WAL before backing it up.
#[cfg(windows)]
pub(crate) fn settle_switch_target(root: &Path) -> Result<()> {
    settle_database(root, DB_FILE, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(dir: &Path, name: &str) -> Connection {
        fs::create_dir_all(dir).unwrap();
        let conn = Connection::open(dir.join(name)).unwrap();
        conn.execute_batch("CREATE TABLE settings(key TEXT, value TEXT);
            INSERT INTO settings VALUES ('probe', 'preserve me');").unwrap();
        conn
    }

    fn expect_saved(dir: &Path) {
        let conn = Connection::open_with_flags(dir.join(DB_FILE), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let s: String = conn.query_row("SELECT value FROM settings", [], |r| r.get(0)).unwrap();
        assert_eq!(s, "preserve me");
    }

    #[test]
    fn rename_failure_identifies_paths_and_suggests_retry_only_for_lock_or_access() {
        let from = Path::new("C:/portable/StashDDL-data");
        let to = Path::new("C:/portable/Argonaut-data");
        for code in [0x8007_0005_u32, 0x8007_0020, 0x8007_0021, 0x8007_00b7] {
            let message = rename_failure(from, to, code as i32, "system error");
            assert!(message.contains("C:/portable/StashDDL-data"));
            assert!(message.contains("C:/portable/Argonaut-data"));
            assert!(message.contains("system error"));
            assert_eq!(message.contains("system tray"), code != 0x8007_00b7);
        }
    }

    #[test]
    fn portable_migration_and_partial_restart_keep_files_and_database() {
        for renamed in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let old = temp.path().join(OLD_DIR);
            let new = temp.path().join(DATA_DIR);
            let source = if renamed { &new } else { &old };
            drop(fixture(source, OLD_DB));
            fs::write(source.join("keep.txt"), "fixture").unwrap();
            prepare(temp.path(), temp.path(), true).unwrap();
            expect_saved(&new);
            assert_eq!(fs::read_to_string(new.join("keep.txt")).unwrap(), "fixture");
            assert!(!old.exists());
            assert!(!new.join(OLD_DB).exists());
            prepare(temp.path(), temp.path(), true).unwrap();
            expect_saved(&new);
        }
    }

    #[test]
    fn installed_renames_only_database() {
        let temp = tempfile::tempdir().unwrap();
        drop(fixture(temp.path(), OLD_DB));
        assert_eq!(prepare(temp.path(), temp.path(), false).unwrap(), temp.path());
        expect_saved(temp.path());
        assert!(!temp.path().join(OLD_DB).exists());
    }

    #[test]
    fn collision_and_referenced_paths_leave_old_folder_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join(OLD_DIR);
        let new = temp.path().join(DATA_DIR);
        let c = fixture(&old, OLD_DB);
        c.execute("INSERT INTO settings VALUES ('app', ?1)", [r#"{"downloadRoot":"sTaShDdL-DaTa/Downloads"}"#]).unwrap();
        drop(c);
        assert!(prepare(temp.path(), temp.path(), true).is_err());
        assert!(old.join(OLD_DB).exists());
        assert!(!new.exists());
        fs::create_dir(&new).unwrap();
        assert!(prepare(temp.path(), temp.path(), true).is_err());
        assert!(old.join(OLD_DB).exists());
        assert!(!new.join(DB_FILE).exists());
    }

    #[test]
    fn app_refuses_dual_names_missing_db_and_orphan_sidecar() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join(OLD_DIR);
        drop(fixture(temp.path(), OLD_DB));
        drop(fixture(temp.path(), DB_FILE));
        assert!(prepare(temp.path(), temp.path(), false).is_err());
        assert!(temp.path().join(OLD_DB).exists());
        assert!(temp.path().join(DB_FILE).exists());
        fs::create_dir(&old).unwrap();
        assert!(prepare(temp.path(), temp.path(), true).is_err());
        assert!(!temp.path().join(DATA_DIR).exists());
        fs::write(old.join(format!("{OLD_DB}-journal")), b"not an empty profile").unwrap();
        assert!(prepare(temp.path(), temp.path(), true).is_err());
        assert!(!temp.path().join(DATA_DIR).exists());
    }

    // A short-lived child leaves a committed WAL without the last-close
    // checkpoint. This is normally a no-op when run by the parent suite.
    #[test]
    fn leave_wal_or_journal() {
        let Ok(dir) = std::env::var("ARGONAUT_MIGRATION_TEST_DIR") else { return };
        let c = fixture(Path::new(&dir), OLD_DB);
        if std::env::var_os("ARGONAUT_MIGRATION_TEST_JOURNAL").is_some() {
            c.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA cache_size=1;
                BEGIN IMMEDIATE; UPDATE settings SET value = 'not committed';
                INSERT INTO settings VALUES ('dirty', randomblob(1048576));").unwrap();
        } else {
            c.execute_batch("PRAGMA journal_mode=WAL;
                UPDATE settings SET value = 'committed in WAL';").unwrap();
        }
        std::process::exit(0);
    }

    #[test]
    fn recovers_committed_wal_and_hot_rollback_journal() {
        for journal in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let old = temp.path().join(OLD_DIR);
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "storage_migration::tests::leave_wal_or_journal"]);
            child.env("ARGONAUT_MIGRATION_TEST_DIR", &old);
            if journal {
                child.env("ARGONAUT_MIGRATION_TEST_JOURNAL", "1");
            }
            assert!(child.status().unwrap().success());
            let suffix = if journal { "-journal" } else { "-wal" };
            assert!(fs::metadata(old.join(format!("{OLD_DB}{suffix}"))).unwrap().len() > 0);
            let new = prepare(temp.path(), temp.path(), true).unwrap();
            let c = Connection::open_with_flags(new.join(DB_FILE), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let value: String = c.query_row("SELECT value FROM settings", [], |r| r.get(0)).unwrap();
            assert_eq!(value, if journal { "preserve me" } else { "committed in WAL" });
            assert!(!old.exists());
        }
    }

    #[test]
    fn active_writer_never_creates_second_database_name() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join(OLD_DIR);
        let conn = fixture(&old, OLD_DB);
        conn.execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;
            INSERT INTO settings VALUES ('active', 'pending');").unwrap();
        assert!(prepare(temp.path(), temp.path(), true).is_err());
        assert!(old.join(OLD_DB).exists());
        assert!(!temp.path().join(DATA_DIR).exists());
        conn.execute_batch("ROLLBACK;").unwrap();
        drop(conn);
        prepare(temp.path(), temp.path(), true).unwrap();
        expect_saved(&temp.path().join(DATA_DIR));
    }
}
