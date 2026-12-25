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

#[derive(Default,Serialize)]
#[serde(rename_all="camelCase")]
pub struct DuplicatePreview {
    candidate_groups: usize,
    verified_groups: usize,
    verified_paths: usize,
    additional_paths: usize,
    potential_bytes: u64,
    unavailable_or_changed: usize,
    examples: Vec<Vec<String>>,
}

/// Read-only audit of already indexed hashes, including archive members.
/// Extra pathnames can already be hard links, so reported bytes are an
/// upper bound on recoverable space, not a promise of physical savings.
pub fn preview_duplicates(core: &Core) -> Result<DuplicatePreview> {
    let root=download_root(core)?;
    let work=crate::activity::start("duplicate-preview","Checking exact duplicate files");
    let groups: Vec<String> = {
        let conn=core.db.conn()?;
        let mut q=conn.prepare(
            "SELECT lower(sha) FROM (
                 SELECT sha256 sha, COUNT(DISTINCT dest) n FROM library_files
                   WHERE length(sha256)=64 AND missing_at IS NULL AND (extracted_to IS NULL OR dest<>extracted_to)
                   GROUP BY sha256
                 UNION ALL
                 SELECT m.sha256 sha, COUNT(*) n FROM archive_files m JOIN library_files a ON a.id=m.archive_id
                   WHERE length(m.sha256)=64 AND a.extracted_to IS NOT NULL AND a.extracted_missing_at IS NULL GROUP BY m.sha256
             ) GROUP BY lower(sha) HAVING SUM(n)>1",
        )?;
        let rows=q.query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<_>>()?;
        rows
    };
    let mut out=DuplicatePreview { candidate_groups: groups.len(), ..Default::default() };
    let mut buf=vec![0;256*1024];
    let total=groups.len() as u64;
    work.progress(0,total);
    for (i,sha) in groups.into_iter().enumerate() {
        if download_root(core)? != root { return Err(Error::other("The download folder changed; duplicate preview stopped")); }
        let mut candidates=std::collections::HashSet::new();
        {
            let conn=core.db.conn()?;
            let mut q=conn.prepare_cached("SELECT dest FROM library_files WHERE sha256 IN (?1,upper(?1))
                AND missing_at IS NULL AND (extracted_to IS NULL OR dest<>extracted_to)")?;
            for path in q.query_map([&sha],|r|r.get::<_,String>(0))? {
                candidates.insert(PathBuf::from(path?));
            }
            let mut q=conn.prepare_cached("SELECT a.extracted_to,m.rel_path FROM archive_files m
                JOIN library_files a ON a.id=m.archive_id WHERE m.sha256 IN (?1,upper(?1))
                  AND a.extracted_to IS NOT NULL AND a.extracted_missing_at IS NULL")?;
            for row in q.query_map([&sha],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))? {
                let (folder,rel)=row?;
                let rel=Path::new(&rel);
                if !rel.as_os_str().is_empty() && rel.components().all(|c|matches!(c,Component::Normal(_))) {
                    candidates.insert(PathBuf::from(folder).join(rel));
                } else { out.unavailable_or_changed+=1; }
            }
        }
        let mut unique=std::collections::HashSet::new();
        let mut matched=Vec::<(PathBuf,u64)>::new();
        for path in candidates {
            if !crate::download::managed_file(&root,&path) {
                out.unavailable_or_changed+=1;
                continue;
            }
            let Ok(canonical)=path.canonicalize() else { out.unavailable_or_changed+=1;continue };
            if !unique.insert(canonical) { continue; }
            if inspect(&path,&root,Some(&sha),&mut buf,||false)!=Outcome::Matched {
                out.unavailable_or_changed+=1;
                continue;
            }
            if let Ok(meta)=fs::metadata(&path) { matched.push((path,meta.len())); }
            else { out.unavailable_or_changed+=1; }
        }
        if matched.len()>1 {
            matched.sort_by(|a,b|a.0.cmp(&b.0));
            out.verified_groups+=1;
            out.verified_paths+=matched.len();
            out.additional_paths+=matched.len()-1;
            out.potential_bytes=matched.iter().skip(1).fold(out.potential_bytes,|n,x|n.saturating_add(x.1));
            if out.examples.len()<20 {
                out.examples.push(matched.iter().take(8).map(|x|x.0.to_string_lossy().into_owned()).collect());
            }
        }
        work.progress(i as u64+1,total);
    }
    Ok(out)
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
