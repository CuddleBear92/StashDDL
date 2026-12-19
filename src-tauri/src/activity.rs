//! What the app is doing right now, for the status panel: background jobs
//! (each registers itself while it runs), the network traffic, the
//! database connections held for long, and the app's own CPU and memory.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Instant;

use parking_lot::Mutex;
use serde::Serialize;

// ---- Jobs ------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: u64,
    /// What sort of job: "booru-fill", "lookup", "hydrus", "index", …
    pub kind: String,
    pub label: String,
    /// What it's on right now, if it says.
    pub detail: String,
    pub done: u64,
    /// 0: not known.
    pub total: u64,
    pub started: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<ArchiveJob>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveJob {
    pub library_id: i64,
    pub phase: &'static str,
    pub bytes_written: u64,
    pub unpacked_bytes: u64,
    pub bytes_per_second: u64,
}

#[derive(Default)]
struct JobRegistry {
    jobs: BTreeMap<u64, Job>,
    /// Jobs known by a key (the "job" events), to their id.
    keyed: BTreeMap<String, u64>,
}

static JOBS: LazyLock<Mutex<JobRegistry>> = LazyLock::new(Default::default);
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Keys for jobs that can overlap even when they target the same creator.
pub(crate) fn new_job_key(kind: &str) -> String {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{kind}:{id}")
}

/// A job shown while this lives.
pub struct Running(u64);

pub fn start(kind: &'static str, label: impl Into<String>) -> Running {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    JOBS.lock().jobs.insert(
        id,
        Job { id, kind: kind.to_string(), label: label.into(), detail: String::new(), done: 0, total: 0, started: crate::db::now(), archive: None },
    );
    Running(id)
}

pub fn archive_busy(library_id: i64) -> bool {
    JOBS.lock().jobs.values().any(|j| j.archive.as_ref().is_some_and(|a| a.library_id == library_id))
}

pub fn start_archive(library_id: i64, name: &str) -> Option<Running> {
    let mut registry = JOBS.lock();
    if registry.jobs.values().any(|j| j.archive.as_ref().is_some_and(|a| a.library_id == library_id)) {
        return None;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    registry.jobs.insert(id, Job {
        id, kind: "extract".into(), label: "Extracting archive".into(), detail: format!("{name} · Queued"),
        done: 0, total: 0, started: crate::db::now(),
        archive: Some(ArchiveJob { library_id, phase: "Queued", bytes_written: 0, unpacked_bytes: 0, bytes_per_second: 0 }),
    });
    Some(Running(id))
}

impl Running {
    pub fn archive_phase(&self, name: &str, phase: &'static str) {
        if let Some(j) = JOBS.lock().jobs.get_mut(&self.0) {
            if let Some(a) = &mut j.archive {
                *a = ArchiveJob { library_id: a.library_id, phase, bytes_written: 0, unpacked_bytes: 0, bytes_per_second: 0 };
            }
            j.detail = format!("{name} · {phase}");
        }
    }

    pub fn archive_bytes(&self, written: u64, total: u64, speed: u64) {
        if let Some(a) = JOBS.lock().jobs.get_mut(&self.0).and_then(|j| j.archive.as_mut()) {
            a.bytes_written = written;
            a.unpacked_bytes = total;
            a.bytes_per_second = speed;
        }
    }

    pub fn detail(&self, s: impl Into<String>) {
        if let Some(j) = JOBS.lock().jobs.get_mut(&self.0) {
            j.detail = s.into();
        }
    }
    pub fn progress(&self, done: u64, total: u64) {
        if let Some(j) = JOBS.lock().jobs.get_mut(&self.0) {
            j.done = done;
            j.total = total;
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        JOBS.lock().jobs.remove(&self.0);
    }
}

/// A job told about by key: shown until it says it's done.
pub fn keyed(kind: &str, key: &str, message: &str, done: bool) {
    let mut registry = JOBS.lock();
    if done {
        if let Some(id) = registry.keyed.remove(key) {
            registry.jobs.remove(&id);
        }
        return;
    }
    let id = *registry.keyed.entry(key.to_string()).or_insert_with(|| NEXT.fetch_add(1, Ordering::Relaxed));
    let j = registry.jobs.entry(id).or_insert_with(|| Job {
        id,
        kind: kind.to_string(),
        label: String::new(),
        detail: String::new(),
        done: 0,
        total: 0,
        started: crate::db::now(),
        archive: None,
    });
    j.label = message.to_string();
}

pub fn jobs() -> Vec<Job> {
    let mut jobs: Vec<_> = JOBS.lock().jobs.values().cloned().collect();
    // Keep a manually started export visible in the compact sidebar.
    jobs.sort_by_key(|job| job.kind != "booru-export");
    jobs
}

// ---- Network ---------------------------------------------------------

static RECEIVED: AtomicU64 = AtomicU64::new(0);

/// Bytes read from the network (downloads, media, thumbnails, site pages).
pub fn received(n: usize) {
    RECEIVED.fetch_add(n as u64, Ordering::Relaxed);
}

/// Seconds of speed history kept for the graph.
pub const HISTORY: usize = 120;

struct Rates {
    last: u64,
    /// Bytes per second, oldest first.
    history: std::collections::VecDeque<u64>,
    peak: u64,
}

static RATES: LazyLock<Mutex<Rates>> =
    LazyLock::new(|| Mutex::new(Rates { last: 0, history: Default::default(), peak: 0 }));

/// Samples the network counter once a second.
pub fn spawn_sampler() {
    std::thread::spawn(|| {
        let mut last = Instant::now();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let tick = Instant::now();
            let elapsed = tick.duration_since(last);
            last = tick;
            crate::download_history::sample(crate::db::now(), elapsed);
            let total = RECEIVED.load(Ordering::Relaxed);
            let mut r = RATES.lock();
            let rate = total.saturating_sub(r.last);
            r.last = total;
            r.history.push_back(rate);
            while r.history.len() > HISTORY {
                r.history.pop_front();
            }
            r.peak = r.peak.max(rate);
        }
    });
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Net {
    /// Bytes per second over the last second.
    pub rate: u64,
    /// Bytes this session.
    pub total: u64,
    pub peak: u64,
    pub history: Vec<u64>,
}

pub fn net() -> Net {
    let r = RATES.lock();
    Net {
        rate: r.history.back().copied().unwrap_or(0),
        total: RECEIVED.load(Ordering::Relaxed),
        peak: r.peak,
        history: r.history.iter().copied().collect(),
    }
}

// ---- Database --------------------------------------------------------

struct Hold {
    caller: &'static std::panic::Location<'static>,
    since: Instant,
}

static HOLDS: LazyLock<Mutex<BTreeMap<u64, Hold>>> = LazyLock::new(Default::default);
static WAITING: AtomicU64 = AtomicU64::new(0);

pub(crate) fn db_taken(caller: &'static std::panic::Location<'static>) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    HOLDS.lock().insert(id, Hold { caller, since: Instant::now() });
    id
}

pub(crate) fn db_returned(id: u64) {
    HOLDS.lock().remove(&id);
}

pub(crate) fn db_wait(start: bool) {
    if start {
        WAITING.fetch_add(1, Ordering::Relaxed);
    } else {
        WAITING.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbHold {
    /// The part of the app holding it.
    pub area: &'static str,
    /// File and line, for a bug report.
    pub at: String,
    pub secs: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbState {
    /// Waiting for a free connection.
    pub waiting: u64,
    pub in_use: usize,
    /// Held for over a second, longest first.
    pub held: Vec<DbHold>,
}

/// The part of the app a source file belongs to.
fn area(file: &str) -> &'static str {
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    match name.trim_end_matches(".rs") {
        "download" | "external" | "filehosts" | "mirrors" => "Downloads",
        n if n.starts_with("hydrus") => "Hydrus",
        n if n.starts_with("booru") => "Boorus",
        "fileinfo" | "ondisk" | "filedetails" => "Library check",
        "relayout" | "relocate" | "storage" => "Moving files",
        "versions" | "variants" | "revisions" => "Versions",
        "backup" | "updates" => "Backup",
        "sync" | "crosssite" | "accounts" => "Checking creators",
        "linkscan" => "Link scan",
        "archives" | "extract" => "Archives",
        "thumbs" | "previews" | "media" => "Thumbnails",
        "commands" => "Page",
        "db" => "Database upkeep",
        _ => "App",
    }
}

pub fn db_state() -> DbState {
    let holds = HOLDS.lock();
    let mut held: Vec<DbHold> = holds
        .values()
        .map(|h| (h, h.since.elapsed().as_secs_f64()))
        .filter(|(_, s)| *s >= 1.0)
        .map(|(h, secs)| DbHold { area: area(h.caller.file()), at: format!("{}:{}", h.caller.file(), h.caller.line()), secs })
        .collect();
    held.sort_by(|a, b| b.secs.total_cmp(&a.secs));
    DbState { waiting: WAITING.load(Ordering::Relaxed), in_use: holds.len(), held }
}

// ---- CPU and memory --------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    /// Percent of the whole machine (all cores).
    pub cpu: f32,
    /// Bytes in memory, the app and its web view together.
    pub memory: u64,
}

static SYS: LazyLock<Mutex<Option<sysinfo::System>>> = LazyLock::new(Default::default);

/// The app's own use, with its web view processes (its children).
pub fn usage() -> Option<Usage> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let me = Pid::from_u32(std::process::id());
    let mut g = SYS.lock();
    let sys = g.get_or_insert_with(System::new);
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_cpu().with_memory());
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f32;
    let procs = sys.processes();
    // Ours: this process and every process under it.
    let mut ours = vec![me];
    let mut i = 0;
    while i < ours.len() {
        let parent = ours[i];
        for (pid, p) in procs {
            if p.parent() == Some(parent) && !ours.contains(pid) {
                ours.push(*pid);
            }
        }
        i += 1;
    }
    let mut cpu = 0.0;
    let mut memory = 0;
    for pid in &ours {
        if let Some(p) = procs.get(pid) {
            cpu += p.cpu_usage();
            memory += p.memory();
        }
    }
    procs.get(&me)?;
    Some(Usage { cpu: cpu / cores, memory })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_name_archives_reserve_and_clear_by_library_id() {
        let first = start_archive(996_415, "same.zip").unwrap();
        let other = start_archive(996_416, "same.zip").unwrap();
        assert!(start_archive(996_415, "same.zip").is_none());
        first.archive_phase("same.zip", "Unpacking");
        first.archive_bytes(5, 50, 10);
        assert_eq!(jobs().iter().filter_map(|j| j.archive.as_ref()).find(|a| a.library_id == 996_415).unwrap().bytes_written, 5);
        drop(first);
        assert!(!archive_busy(996_415));
        assert!(archive_busy(996_416));
        drop(other);
    }

    #[test]
    fn overlapping_keyed_jobs_end_independently() {
        let first = new_job_key("sync");
        let second = new_job_key("sync");
        keyed("sync", &first, "Checking overlap A", false);
        keyed("sync", &second, "Checking overlap B", false);
        keyed("sync", &first, "Database error", true);
        let remaining = jobs();
        keyed("sync", &second, "Up to date", true);
        assert!(!remaining.iter().any(|j| j.label == "Checking overlap A"));
        assert!(remaining.iter().any(|j| j.label == "Checking overlap B"));
    }

    #[test]
    fn keyed_jobs_come_and_go() {
        keyed("creator", "k1", "Queueing A", false);
        let original = jobs().into_iter().find(|j| j.label == "Queueing A").unwrap();
        let scoped = start("test", "Scoped");
        scoped.detail("working");
        scoped.progress(1, 4);
        let export = start("booru-export", "Test export");
        keyed("ignored", "k1", "Queueing A: 20 posts", false);

        let snapshot: Vec<_> = jobs().into_iter()
            .filter(|j| [original.id, scoped.0, export.0].contains(&j.id))
            .collect();
        assert_eq!(snapshot.iter().map(|j| j.id).collect::<Vec<_>>(), [export.0, original.id, scoped.0]);
        assert_eq!(snapshot[1].label, "Queueing A: 20 posts");
        assert_eq!(snapshot[1].kind, original.kind);
        assert_eq!(snapshot[1].started, original.started);
        assert_eq!((snapshot[2].detail.as_str(), snapshot[2].done, snapshot[2].total), ("working", 1, 4));

        keyed("creator", "k1", "", true);
        keyed("creator", "k1", "", true);
        assert!(!jobs().iter().any(|j| j.id == original.id));
        assert!(jobs().iter().any(|j| j.id == scoped.0));
        assert!(jobs().iter().any(|j| j.id == export.0));
        let scoped_id = scoped.0;
        let export_id = export.0;
        drop((scoped, export));
        assert!(!jobs().iter().any(|j| [scoped_id, export_id].contains(&j.id)));
    }

    #[test]
    fn areas() {
        assert_eq!(area("src/hydrus_push.rs"), "Hydrus");
        assert_eq!(area("src\\download.rs"), "Downloads");
        assert_eq!(area("src/booru_fill.rs"), "Boorus");
    }

    #[test]
    fn own_usage_is_read() {
        assert!(usage().is_some_and(|u| u.memory > 0));
    }
}
