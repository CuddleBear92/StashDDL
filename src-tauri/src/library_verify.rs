//! Read-only bitrot check. Repair uses the verified download queue.
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::core::Core;
use crate::error::{Error, Result};

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Verification {
    run_id: u64,
    running: bool,
    repairing: bool,
    cancelled: bool,
    total: u64,
    checked: u64,
    matched: u64,
    mismatched: u64,
    archive_mismatched: u64,
    missing: u64,
    unreadable: u64,
    unverified: u64,
    changed: u64,
    repairable: usize,
    examples: Vec<String>,
    error: Option<String>,
}

#[derive(Clone)]
struct Target {
    id: i64,
    dest: PathBuf,
    expected: String,
}

#[derive(Default)]
struct Run {
    status: Verification,
    repairs: Vec<Target>,
}

static RUN: LazyLock<Mutex<Run>> = LazyLock::new(Default::default);
static CANCEL: AtomicBool = AtomicBool::new(false);

pub fn status() -> Verification {
    RUN.lock().status.clone()
}

pub fn cancel() {
    let state = RUN.lock();
    if state.status.running {
        CANCEL.store(true, Ordering::Relaxed);
    }
}

pub fn start(core: Arc<Core>) -> Verification {
    {
        let mut state = RUN.lock();
        if state.status.running || state.status.repairing {
            return state.status.clone();
        }
        CANCEL.store(false, Ordering::Relaxed);
        let run_id = state.status.run_id + 1;
        *state = Run { status: Verification { run_id, running: true, ..Default::default() }, repairs: Vec::new() };
    }
    tauri::async_runtime::spawn_blocking(move || {
        let result = scan(&core);
        let mut state = RUN.lock();
        state.status.running = false;
        state.status.cancelled = CANCEL.load(Ordering::Relaxed);
        if let Err(e) = result {
            state.status.error = Some(e.to_string());
        }
    });
    status()
}

fn download_root(core: &Core) -> Result<PathBuf> {
    let path = crate::storage::absolute_root(&core.dirs, &core.settings().download_root);
    let root = path.canonicalize().map_err(|e| Error::other(format!("Download folder is unavailable: {e}")))?;
    if !root.is_dir() {
        return Err(Error::other("The download folder is not a directory"));
    }
    Ok(root)
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome { Matched, Mismatch, Missing, Unreadable, NoBaseline, Changed, Cancelled }

fn inspect(path: &Path, root: &Path, expected: Option<&str>, buf: &mut [u8], cancelled: impl Fn() -> bool) -> Outcome {
    fn absent(e: io::Error) -> Outcome {
        if e.kind() == io::ErrorKind::NotFound { Outcome::Missing } else { Outcome::Unreadable }
    }
    let canonical = match path.canonicalize() {
        Ok(path) if path.starts_with(root) => path,
        Ok(_) => return Outcome::Unreadable,
        Err(e) => return absent(e),
    };
    let before = match fs::metadata(&canonical) {
        Ok(m) if m.is_file() => m,
        Ok(_) => return Outcome::Unreadable,
        Err(e) => return absent(e),
    };
    let Some(expected) = expected.filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())) else {
        return Outcome::NoBaseline;
    };
    let mut file = match File::open(&canonical) {
        Ok(f) => f,
        Err(e) => return absent(e),
    };
    let mut hash = Sha256::new();
    loop {
        if cancelled() { return Outcome::Cancelled; }
        match file.read(buf) {
            Ok(0) => break,
            Ok(n) => hash.update(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Outcome::Unreadable,
        }
    }
    let Ok(after) = fs::metadata(&canonical) else { return Outcome::Changed; };
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return Outcome::Changed;
    }
    if hex::encode(hash.finalize()).eq_ignore_ascii_case(expected) { Outcome::Matched } else { Outcome::Mismatch }
}

fn scanned(outcome: Outcome, path: &Path, member: bool, repair: Option<Target>) {
    let mut state = RUN.lock();
    let summary = &mut state.status;
    if outcome == Outcome::Cancelled { return; }
    summary.checked += 1;
    match outcome {
        Outcome::Matched => summary.matched += 1,
        Outcome::Missing => summary.missing += 1,
        Outcome::Unreadable => summary.unreadable += 1,
        Outcome::NoBaseline => summary.unverified += 1,
        Outcome::Changed => summary.changed += 1,
        Outcome::Cancelled => unreachable!(),
        Outcome::Mismatch => {
            summary.mismatched += 1;
            if member { summary.archive_mismatched += 1; }
            if summary.examples.len() < 20 { summary.examples.push(path.to_string_lossy().into_owned()); }
            if let Some(target) = repair { state.repairs.push(target); }
        }
    }
    state.status.repairable = state.repairs.len();
}

fn scan(core: &Core) -> Result<()> {
    let root = download_root(core)?;
    let job = crate::activity::start("library-verify", "Verifying library SHA-256");
    let (last, total): (i64, i64) = core.db.conn()?.query_row(
        "SELECT COALESCE(MAX(id), 0),
           (SELECT COUNT(*) FROM library_files WHERE dest <> '' AND (extracted_to IS NULL OR dest <> extracted_to)) +
           (SELECT COUNT(*) FROM archive_files a JOIN library_files l ON l.id = a.archive_id WHERE l.extracted_to IS NOT NULL)
         FROM library_files", [], |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let total = total.max(0) as u64;
    RUN.lock().status.total = total;
    job.progress(0, total);
    let mut buf = vec![0; 256 * 1024];
    let cancelled = || CANCEL.load(Ordering::Relaxed);
    let mut after_id = 0;
    while !cancelled() {
        let batch = {
            let conn = core.db.conn()?;
            let mut st = conn.prepare_cached(
                "SELECT id, dest, sha256 FROM library_files
                 WHERE id > ?1 AND id <= ?2 AND dest <> '' AND (extracted_to IS NULL OR dest <> extracted_to)
                 ORDER BY id LIMIT 128",
            )?;
            let rows = st.query_map(params![after_id, last], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        if batch.is_empty() { break; }
        if download_root(core)? != root { return Err(Error::other("The download folder changed; verification stopped")); }
        for (id, dest, expected) in batch {
            if cancelled() { break; }
            after_id = id;
            let dest = PathBuf::from(dest);
            let outcome = inspect(&dest, &root, expected.as_deref(), &mut buf, cancelled);
            let target = (outcome == Outcome::Mismatch).then(|| Target { id, dest: dest.clone(), expected: expected.unwrap() });
            scanned(outcome, &dest, false, target);
            job.progress(RUN.lock().status.checked, total);
        }
    }
    let (mut after_archive, mut after_rel) = (0, String::new());
    while !cancelled() {
        let batch = {
            let conn = core.db.conn()?;
            let mut st = conn.prepare_cached(
                "SELECT a.archive_id, a.rel_path, l.extracted_to, a.sha256
                 FROM archive_files a JOIN library_files l ON l.id = a.archive_id
                 WHERE (a.archive_id, a.rel_path) > (?1, ?2) AND a.archive_id <= ?3 AND l.extracted_to IS NOT NULL
                 ORDER BY a.archive_id, a.rel_path LIMIT 128",
            )?;
            let rows = st.query_map(params![after_archive, after_rel, last], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        if batch.is_empty() { break; }
        if download_root(core)? != root { return Err(Error::other("The download folder changed; verification stopped")); }
        for (id, rel, folder, expected) in batch {
            if cancelled() { break; }
            after_archive = id;
            after_rel = rel;
            let rel = Path::new(&after_rel);
            let folder = Path::new(&folder);
            if rel.as_os_str().is_empty() || !rel.components().all(|part| matches!(part, Component::Normal(_))) {
                scanned(Outcome::Unreadable, rel, true, None);
                continue;
            }
            let dest = folder.join(rel);
            let outcome = inspect(&dest, &root, expected.as_deref(), &mut buf, cancelled);
            scanned(outcome, &dest, true, None);
            job.progress(RUN.lock().status.checked, total);
        }
    }
    Ok(())
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairResult { queued: usize, skipped: usize, failed: usize }

pub fn queue_repairs(core: &Core, run_id: u64) -> Result<RepairResult> {
    let root = download_root(core)?;
    let targets = {
        let mut state = RUN.lock();
        if state.status.running || state.status.repairing || state.status.run_id != run_id {
            return Err(Error::other("Wait for the current library verification"));
        }
        state.status.repairing = true;
        state.repairs.clone()
    };
    let job = crate::activity::start("library-verify", "Queuing verified library repairs");
    let mut buf = vec![0; 256 * 1024];
    let mut queued = std::collections::HashSet::new();
    let mut result = RepairResult::default();
    let total = targets.len() as u64;
    for (i, t) in targets.into_iter().enumerate() {
        let mut try_queue = || -> Result<bool> {
            let current: Option<String> = core.db.conn()?.query_row(
                "SELECT dest FROM library_files WHERE id = ?1 AND sha256 = ?2 COLLATE NOCASE",
                params![t.id, t.expected], |r| r.get(0),
            ).optional()?;
            if !current.as_deref().is_some_and(|path| Path::new(path) == t.dest.as_path()) {
                return Ok(false);
            }
            if inspect(&t.dest, &root, Some(&t.expected), &mut buf, || false) != Outcome::Mismatch {
                return Ok(false);
            }
            crate::download::queue_verified_repair(core, t.id, &t.expected, &t.dest)
        };
        match try_queue() {
            Ok(true) => { result.queued += 1; queued.insert(t.id); }
            Ok(false) => result.skipped += 1,
            Err(e) => { result.failed += 1; log::warn!("library repair {} could not be queued: {e}", t.id); }
        }
        job.progress(i as u64 + 1, total);
    }
    let mut state = RUN.lock();
    state.status.repairing = false;
    state.repairs.retain(|repair| !queued.contains(&repair.id));
    state.status.repairable = state.repairs.len();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_bytes_without_replacing_the_baseline() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fixture.bin");
        let expected = hex::encode(Sha256::digest(b"original"));
        let root = tmp.path().canonicalize().unwrap();
        let mut buf = [0; 3];
        let mut check = |expected| inspect(&path, &root, expected, &mut buf, || false);
        assert_eq!(check(Some(expected.as_str())), Outcome::Missing);
        fs::write(&path, b"original").unwrap();
        assert_eq!(check(Some(expected.as_str())), Outcome::Matched);
        assert_eq!(check(None), Outcome::NoBaseline);
        fs::write(&path, b"OriginAl").unwrap();
        assert_eq!(check(Some(expected.as_str())), Outcome::Mismatch);
        assert_eq!(fs::read(&path).unwrap(), b"OriginAl");
        assert_eq!(inspect(&path, &root, Some(&expected), &mut buf, || true), Outcome::Cancelled);
    }
}
