//! Download queue. A supervisor task keeps up to `max_concurrent_downloads`
//! workers busy on each source (a site's file servers or an external host), pulling `queued` rows from SQLite. Files stream to
//! `<dest>.part`, resume with HTTP Range, get a sha256 check when the site
//! gives one, and are renamed into place when complete.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use r2d2_sqlite::rusqlite::{self, params, OptionalExtension};
use reqwest::header::RANGE;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::Emitter;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};
use crate::sites::SiteId;
use parking_lot::Mutex;

const MAX_ATTEMPTS: i64 = 6;
/// Outages (servers unreachable) are retried for about a day before failing.
const MAX_OUTAGE_ATTEMPTS: i64 = 60;
/// Kemono-family file mirrors, tried in turn when a server doesn't answer.
const KEMONO_FILE_SERVERS: [&str; 4] = ["n1", "n2", "n3", "n4"];

#[derive(Debug, Clone)]
struct Job {
    id: i64,
    url: String,
    dest: PathBuf,
    sha256: Option<String>,
    /// The MD5 the host gave (Gofile), or the one worked out earlier.
    md5: Option<String>,
    attempts: i64,
    preserve_existing: bool,
    extract_after: bool,
    archive_stage: Option<PathBuf>,
    site: String,
    service: String,
    creator_id: String,
    post_id: String,
    name: String,
    /// The site whose copy of the post this file comes from, when not the
    /// post's own (load sharing); `url` is that copy's then.
    via: Option<String>,
}

impl Job {
    fn part(&self) -> PathBuf {
        self.archive_stage.as_ref().map(|dir| dir.join("payload.part"))
            .unwrap_or_else(|| part_path(&self.dest))
    }

    /// The site whose servers serve this file (and whose slot it takes).
    fn served_by(&self) -> &str {
        self.via.as_deref().unwrap_or(&self.site)
    }

    /// The download source (an external host, or the serving site).
    fn source(&self) -> String {
        crate::sources::source_of(&self.url, self.served_by())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub id: i64,
    pub done_bytes: i64,
    pub total_bytes: Option<i64>,
    pub speed: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRow {
    pub id: i64,
    pub site: String,
    pub service: String,
    pub creator_id: String,
    pub creator_name: String,
    pub post_id: String,
    pub post_title: Option<String>,
    pub url: String,
    pub dest: String,
    pub name: String,
    pub total_bytes: Option<i64>,
    pub done_bytes: i64,
    pub status: String,
    pub error: Option<String>,
    pub attempts: i64,
    pub created_at: i64,
    pub updated_at: i64,
    /// Set when the file is in the library (playable from disk).
    pub library_id: Option<i64>,
    /// Set for a lower-quality stand-in, e.g. "720p".
    pub quality: Option<String>,
    /// The site the file came from when another site's copy of the post was
    /// used (load sharing).
    pub via: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct QueueSummary {
    pub queued: i64,
    pub active: i64,
    pub paused: i64,
    pub done: i64,
    pub failed: i64,
    pub bytes_done: i64,
}

pub fn spawn_supervisor(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        let owner = core.clone();
        match tauri::async_runtime::spawn_blocking(move || clear_sankaku_banners(&owner)).await {
            Ok(Ok(0)) => {}
            Ok(Ok(n)) => log::info!("{n} Sankaku banner downloads queued again"),
            Ok(Err(e)) => log::warn!("looking for Sankaku banners: {e}"),
            Err(e) => log::warn!("Sankaku banner cleanup worker: {e}"),
        }
        loop {
            let owner = core.clone();
            let wait = match tauri::async_runtime::spawn_blocking(move || fill_slots(&owner)).await {
                Ok(Ok(w)) => w,
                Ok(Err(e)) => {
                    log::error!("download supervisor: {e}");
                    None
                }
                Err(e) => {
                    log::error!("download supervisor worker: {e}");
                    None
                }
            };
            let wait = wait
                .unwrap_or(Duration::from_secs(10))
                .min(Duration::from_secs(10));
            tokio::select! {
                _ = core.dl_wake.notified() => {}
                _ = tokio::time::sleep(wait) => {}
            }
        }
    });
}

/// Sites that can't start another file right now (at their file limit, or
/// still in the pause after the last start/finish), and the shortest wait
/// until one of the paused sites may start again.
fn blocked_sites(
    core: &Core,
    s: &crate::settings::Settings,
) -> (Vec<&'static str>, Option<Duration>) {
    let now = Instant::now();
    let slots = core.site_slots.lock();
    let mut blocked = Vec::new();
    let mut wait: Option<Duration> = None;
    for site in SiteId::ALL {
        let Some(&(running, next)) = slots.get(site.as_str()) else {
            continue;
        };
        if running >= source_limit(s, site.as_str()) {
            blocked.push(site.as_str());
        } else if next > now {
            blocked.push(site.as_str());
            let w = next - now;
            wait = Some(wait.map_or(w, |x| x.min(w)));
        }
    }
    (blocked, wait)
}

/// Files that may download at once from one source (a site's file servers
/// or an external host): the "Parallel downloads" setting counts per
/// server, so a slow one never holds up the others; a site's own limit
/// can be lower.
fn source_limit(s: &crate::settings::Settings, source: &str) -> usize {
    let all = s.max_concurrent_downloads.max(1);
    match SiteId::parse(source) {
        Ok(site) => s.limits(site).max_files.min(all),
        // Sankaku swaps in its banner picture when asked too often: one at
        // a time there.
        Err(_) if crate::boorus::Booru::from_source(source).is_some_and(|b| b.family() == crate::boorus::Family::Sankaku) => 1,
        // Boorus are run by volunteers: two at a time is plenty.
        Err(_) if crate::boorus::Booru::from_source(source).is_some() => all.min(2),
        Err(_) => all,
    }
}

/// Whether one more file may start on `source` now.
fn has_room(core: &Core, source: &str) -> bool {
    let running = core.site_slots.lock().get(source).map_or(0, |x| x.0);
    running < source_limit(&core.settings(), source)
}

/// Files running at once over all sources, whatever the per-source limits.
const MAX_RUNNING: usize = 48;

/// Downloads that got Sankaku's banner picture instead of their file
/// (before it was recognised): the banner is deleted and they're queued
/// again. Booru files are kept once by hash, so the first one saved the
/// banner and the rest were marked as the same file.
fn clear_sankaku_banners(core: &Core) -> Result<usize> {
    use crate::boorus::{Family, SANKAKU_BANNER_MD5 as B, SANKAKU_BANNER_SHA256 as S, SANKAKU_BANNER_SIZE};
    let conn = core.db.conn()?;
    // The existing hash indexes use BINARY collation. An unqualified
    // NOCASE lookup scans the entire multi-million-row cache (including
    // while writing). Narrow it with indexed GLOB prefixes first; retain
    // the exact case-insensitive comparison for legacy mixed-case hashes.
    let sha_prefix = format!("{}*", &S[..10]);
    let sha_upper = sha_prefix.to_ascii_uppercase();
    let md5_prefix = format!("{}*", &B[..3]);
    let posts: std::collections::HashSet<(String, String)> = conn
        .prepare("SELECT booru, post_id FROM booru_posts WHERE sha256 GLOB ?1 AND sha256 = ?2 COLLATE NOCASE
                  UNION ALL SELECT booru, post_id FROM booru_posts WHERE sha256 GLOB ?3 AND sha256 = ?2 COLLATE NOCASE
                  UNION ALL SELECT booru, post_id FROM booru_posts WHERE md5 GLOB ?4 AND md5 = ?5 COLLATE NOCASE")?
        .query_map(params![sha_prefix, S, sha_upper, md5_prefix, B], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let rows: Vec<(i64, String, Option<String>, Option<String>)> = conn
        .prepare(
            "SELECT id, post_id, md5, sha256 FROM downloads WHERE status = 'done'
               AND (md5 = ?1 COLLATE NOCASE OR sha256 = ?2 COLLATE NOCASE OR total_bytes = ?3)",
        )?
        .query_map(params![B, S, SANKAKU_BANNER_SIZE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut n = 0;
    for (id, post_id, md5, sha) in rows {
        let Some((b, pid)) = crate::boorus::parse_queue_post_id(&post_id) else { continue };
        if b.family() != Family::Sankaku {
            continue;
        }
        // The same size alone isn't enough: its hash, or its post saved as the banner.
        let banner = md5.as_deref().is_some_and(crate::boorus::is_sankaku_banner)
            || sha.as_deref().is_some_and(|h| h.eq_ignore_ascii_case(S))
            || posts.contains(&(b.key().to_string(), pid));
        if !banner {
            continue;
        }
        conn.execute(
            "UPDATE downloads SET status = 'queued', error = 'Got the site''s banner picture instead of the file; downloading it again.',
               md5 = NULL, sha256 = NULL, done_bytes = 0, attempts = 0, next_attempt_at = 0, updated_at = ?2 WHERE id = ?1",
            params![id, now()],
        )?;
        n += 1;
    }
    // The posts lose the banner's hashes (their own MD5 comes back when
    // they're read again), so their tags no longer show on the banner.
    for prefix in [&sha_prefix, &sha_upper] {
        conn.execute("UPDATE booru_posts SET sha256 = NULL, md5_ok = NULL WHERE sha256 GLOB ?1 AND sha256 = ?2 COLLATE NOCASE", params![prefix, S])?;
    }
    conn.execute("UPDATE booru_posts SET md5 = NULL, md5_ok = NULL WHERE md5 GLOB ?1 AND md5 = ?2 COLLATE NOCASE", params![md5_prefix, B])?;
    conn.execute("DELETE FROM booru_checks WHERE md5 = ?1 COLLATE NOCASE", [B])?;
    // The banner file itself.
    let files: Vec<(i64, String)> = conn
        .prepare("SELECT id, dest FROM library_files WHERE md5 = ?1 COLLATE NOCASE OR sha256 = ?2 COLLATE NOCASE")?
        .query_map(params![B, S], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    for (lib, f) in &files {
        let p = Path::new(f);
        if std::fs::metadata(p).is_ok_and(|m| m.len() == SANKAKU_BANNER_SIZE as u64) {
            let _ = std::fs::remove_file(p);
        }
        conn.execute("DELETE FROM hydrus_sent_tags WHERE library_id = ?1", [lib])?;
        conn.execute("DELETE FROM library_files WHERE id = ?1", [lib])?;
    }
    if n > 0 {
        core.dl_wake.notify_one();
    }
    Ok(n)
}

/// Note a file starting (`start`) or ending on a site, and set when the next
/// one may start.
fn mark_slot(core: &Core, site: &str, start: bool) {
    let gap = SiteId::parse(site)
        .ok()
        .map(|s| Duration::from_millis(core.settings().limits(s).file_gap_ms))
        .or_else(|| crate::boorus::Booru::from_source(site).map(|b| b.pace()))
        .unwrap_or_default();
    let now = Instant::now();
    let mut slots = core.site_slots.lock();
    let e = slots.entry(site.to_string()).or_insert((0, now));
    if start {
        e.0 += 1;
    } else {
        e.0 = e.0.saturating_sub(1);
    }
    e.1 = e.1.max(now + gap);
}

/// Start queued downloads until the global or per-site limits are reached.
/// Returns how long until a paused site may start again, if any.
fn fill_slots(core: &Arc<Core>) -> Result<Option<Duration>> {
    let s = core.settings();
    // Paused, or holding the queue so an update can install once running
    // downloads are done.
    if s.paused || core.http.network.is_paused() || core.update_gate.draining.load(Ordering::SeqCst) {
        return Ok(None);
    }
    // The download drive filled up: wait for space (checked again each time).
    if core.holds.disk_full() {
        return Ok(Some(Duration::from_secs(30)));
    }
    let mut wait = None;
    while !core.http.network.is_paused() && core.active.lock().len() < MAX_RUNNING {
        let (blocked, w) = blocked_sites(core, &s);
        wait = w;
        // Sources on hold, or switched off in the settings.
        let mut skip = core.holds.held();
        skip.extend(s.disabled_sources.iter().cloned());
        // Synchronize with the UI pause action: once it returns, no fresh
        // claim can start on the paused source. Running downloads drain.
        let paused = core.paused_download_sources.lock();
        skip.extend(paused.iter().cloned());
        // Capacity is not a hold: a full Booru may hand off its file.
        let full: Vec<String> = core.site_slots
            .lock()
            .iter()
            .filter(|(k, v)| SiteId::parse(k).is_err() && v.0 >= source_limit(&s, k))
            .map(|(k, _)| k.clone())
            .collect();
        if let Some(end) = core.holds.next_end() {
            let w = Duration::from_secs((end - now()).max(1) as u64);
            wait = Some(wait.map_or(w, |x: Duration| x.min(w)));
        }
        let Some(job) = claim_next(core, &blocked, &skip, &paused, &full)? else {
            break;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        core.active.lock().insert(job.id, cancel.clone());
        // The slot follows the file when it moves to another site's copy.
        let slot = Mutex::new(job.source());
        mark_slot(core, &slot.lock(), true);
        drop(paused);
        let core = core.clone();
        tauri::async_runtime::spawn(async move {
            let id = job.id;
            let mut job = job;
            let result = run(&core, &mut job, &cancel, &slot).await;
            // Publish the verified bytes and record their library reference
            // before another finishing transfer can choose its destination.
            let save = core.content_commit.lock().await;
            let mut linked_part = None;
            let result = match result {
                Ok(Some(staged)) if !cancel.load(Ordering::Relaxed) =>
                    finalize(&core, &mut job, staged).await.map(|part| {
                        linked_part = part;
                        true
                    }),
                Ok(Some(_)) => Err(Error::other("cancelled")),
                Ok(None) => {
                    let recorded = core.db.conn().and_then(|c| Ok(c.query_row(
                        "SELECT sha256,md5 FROM downloads WHERE id=?1", [id],
                        |r| Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?)),
                    )?));
                    match recorded {
                        Ok((Some(sha), md5)) => {
                            let root = core.download_root();
                            let path = job.dest.clone();
                            let valid = tokio::task::spawn_blocking(move || managed_file(&root,&path)
                                && matching_hashes(&path,Some(&sha),md5.as_deref()).is_some()).await.unwrap_or(false);
                            if valid { Ok(false) } else { Err(Error::other("The destination changed before its saved entry could be recorded")) }
                        }
                        _ => Err(Error::other("Could not verify the saved destination")),
                    }
                }
                Err(Error::Duplicate(existing)) => {
                    let recorded = core.db.conn().and_then(|c| Ok(c.query_row(
                        "SELECT sha256,md5 FROM downloads WHERE id=?1", [id],
                        |r| Ok((r.get::<_, Option<String>>(0)?,r.get::<_, Option<String>>(1)?)),
                    )?));
                    match recorded {
                        Ok((Some(sha), md5)) => {
                            let root = core.download_root();
                            let candidate = existing.clone();
                            let valid = tokio::task::spawn_blocking(move || {
                                let path = Path::new(&candidate);
                                managed_file(&root, path) &&
                                    matching_hashes(path, Some(&sha), md5.as_deref()).is_some()
                            }).await.unwrap_or(false);
                            if valid { Err(Error::Duplicate(existing)) }
                            else { Err(Error::other("The shared file changed before it could be linked")) }
                        }
                        _ => Err(Error::other("Could not verify the shared file")),
                    }
                }
                Err(e) => Err(e),
            };
            match finish(&core, &job, result, cancel.load(Ordering::Relaxed)) {
                Ok(()) => {
                    if let Some(part) = linked_part {
                        // Don't discard the staged payload until the new
                        // library reference is committed (or explicitly blocked).
                        let _ = std::fs::remove_file(part);
                    }
                }
                Err(e) => log::error!("download {id}: could not record result: {e}"),
            }
            drop(save);
            // Saved: note its details and update the post's post.json.
            let row = core.db.conn().and_then(|c| {
                Ok(c.query_row("SELECT status = 'done' FROM downloads WHERE id = ?1", [id], |r| r.get::<_, bool>(0)).optional()?)
            });
            let done = row.as_ref().ok().copied().flatten();
            if done == Some(true) {
                crate::fileinfo::file_saved(&core, &job.site, &job.service, &job.creator_id, &job.post_id);
            }
            if job.extract_after && matches!(row, Ok(None | Some(true))) {
                if let Some(stage) = &job.archive_stage { clear_archive_stage(stage); }
            }
            // Keep ownership of the .part file and its row through finish().
            mark_slot(&core, &slot.lock(), false);
            core.active.lock().remove(&id);
            core.dl_wake.notify_one();
        });
    }
    Ok(wait)
}

/// Claim the next queued file, leaving out sites at their limit (`blocked`)
/// and files whose source is in `skip` (on hold or switched off). With load
/// sharing, a site-hosted file can also come from the same post on the
/// creator's other sites: the site with the most room is used.
fn claim_next(
    core: &Core,
    blocked: &[&str],
    skip: &[String],
    paused: &HashSet<String>,
    full: &[String],
) -> Result<Option<Job>> {
    let conn = core.db.conn()?;
    let s = core.settings();
    let share = s.share_download_load;
    let usable = |site: SiteId| {
        !blocked.contains(&site.as_str()) && !skip.iter().any(|k| k == site.as_str())
    };
    // How busy a site is: files running for each it allows at once.
    let load = |site: SiteId| {
        let running = core
            .site_slots
            .lock()
            .get(site.as_str())
            .map(|x| x.0)
            .unwrap_or(0);
        running as f64 / s.limits(site).max_files.max(1) as f64
    };
    // Site ids are fixed identifiers (SiteId::as_str), never user input.
    let list = |v: &mut dyn Iterator<Item = &str>| {
        v.map(|b| format!("'{b}'")).collect::<Vec<_>>().join(",")
    };
    let open: Vec<&str> = SiteId::ALL
        .iter()
        .copied()
        .filter(|x| usable(*x))
        .map(|x| x.as_str())
        .collect();
    // Sources nothing may start on now: sites at their limit, and sources
    // on hold, switched off or full. Decided by where each file downloads
    // from, so a MEGA link in a post of a busy site still starts.
    let mut shut: Vec<&str> = blocked.to_vec();
    shut.extend(skip.iter().map(String::as_str));
    shut.extend(full.iter().map(String::as_str)
        .filter(|k| !share || crate::boorus::Booru::from_source(k).is_none()));
    let quoted = |v: &mut dyn Iterator<Item = &str>| {
        v.map(|b| format!("'{}'", b.replace('\'', "''"))).collect::<Vec<_>>().join(",")
    };
    let cond = if shut.is_empty() {
        String::new()
    } else if share && !open.is_empty() {
        format!(
            " AND (dl_source(d.url, d.site) NOT IN ({b}) OR EXISTS (
                 SELECT 1 FROM file_mirrors m
                 JOIN creator_links l ON l.other_site = m.site AND l.other_id = m.creator_id
                 WHERE l.site = d.site AND l.service = d.service AND l.creator_id = d.creator_id
                   AND m.service = d.service AND m.post_id = d.post_id
                   AND m.file_key IN (COALESCE(lower(d.sha256), 'name:' || lower(trim(d.name))), unhex(lower(d.sha256)))
                   AND m.site IN ({o})))",
            b = quoted(&mut shut.iter().copied()),
            o = list(&mut open.iter().copied())
        )
    } else {
        format!(" AND dl_source(d.url, d.site) NOT IN ({})", quoted(&mut shut.iter().copied()))
    };
    // Explicitly paused queues stay paused even if a mirror could serve
    // their file. Other queues can still start from an unpaused mirror.
    let exclude_paused = if share && !paused.is_empty() {
        format!(" AND dl_source(d.url, d.site) NOT IN ({})", quoted(&mut paused.iter().map(String::as_str)))
    } else {
        String::new()
    };
    // Candidates a page at a time until one can start somewhere.
    let page = 200;
    let mut offset = 0;
    let (id, via) = 'found: loop {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT d.id, d.url, d.site, d.service, d.creator_id, d.post_id, d.sha256, d.name, d.md5,
                    EXISTS(SELECT 1 FROM archive_download_requests ar WHERE ar.download_id = d.id)
             FROM downloads d
             WHERE d.status = 'queued' AND d.next_attempt_at <= ?1{cond}{exclude_paused}
               AND (d.quality IS NOT 'preview' OR NOT EXISTS (
                    SELECT 1 FROM downloads p WHERE p.service = d.service AND p.post_id = d.post_id
                      AND p.quality IS NOT 'preview' AND p.revision IS NULL
                      AND p.status IN ('queued', 'active', 'paused')))
               -- The same file (another booru's post) being fetched now: wait
               -- for it, then link to it instead of fetching it again.
               AND NOT (d.md5 IS NOT NULL AND EXISTS (SELECT 1 FROM downloads r
                        WHERE r.status = 'active' AND r.md5 = d.md5 COLLATE NOCASE AND r.id != d.id))
             ORDER BY d.priority DESC, d.id LIMIT ?2 OFFSET ?3"
        ))?;
        type Cand = (
            i64,
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            String,
            Option<String>,
            bool,
        );
        let rows: Vec<Cand> = stmt
            .query_map(params![now(), page, offset], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            })?
            .collect::<std::result::Result<_, _>>()?;
        for (id, url, site, service, creator_id, post_id, sha, name, md5, extract_after) in &rows {
            // Resume queues the row before its cancelled worker has exited.
            if core.active.lock().contains_key(id) {
                continue;
            }
            let Ok(own) = SiteId::parse(site) else {
                continue;
            };
            // An extraction request was made for one exact attachment. Never
            // silently switch to a same-name archive from another mirror.
            if *extract_after {
                let source = crate::sources::source_of(url, site);
                if !skip.contains(&source) && !full.contains(&source) {
                    break 'found (*id, None);
                }
                continue;
            }
            // A booru file: from another booru that has the same file (by
            // MD5, as cached) and fewer files running, when sharing load.
            if on_booru(url) && share {
                let own = crate::sources::source_of(url, site);
                if skip.contains(&own) {
                    continue;
                }
                let own_full = full.contains(&own);
                if let Some(alt) = md5.as_deref().and_then(|m| other_booru_copy(core, &conn, &own, m, skip, own_full)) {
                    break 'found (*id, Some(alt));
                }
            }
            // A linked file (MEGA, ...) is the same link whichever post has it.
            if crate::external::detect(url).is_some() || on_booru(url) {
                let source = crate::sources::source_of(url, site);
                if !skip.contains(&source) && !full.contains(&source) {
                    break 'found (*id, None);
                }
                continue;
            }
            let own_ok = usable(own);
            // The post's own site when it's idle and working.
            let own_bad = core.mirrors.is_bad(own);
            if own_ok && !own_bad && (!share || load(own) == 0.0) {
                break 'found (*id, None);
            }
            let mut options: Vec<(SiteId, Option<String>)> = Vec::new();
            if own_ok {
                options.push((own, None));
            }
            if share {
                for (m, murl) in crate::mirrors::mirrors_of(
                    &conn,
                    site,
                    service,
                    creator_id,
                    post_id,
                    sha.as_deref(),
                    name,
                )? {
                    if usable(m) && !core.mirrors.is_bad(m) {
                        options.push((m, Some(murl)));
                    }
                }
            }
            // A working mirror rather than the own site's failing servers.
            if own_bad && options.len() > 1 {
                options.retain(|(x, _)| *x != own);
            }
            // The least busy; the own site wins ties.
            let best = options.into_iter().fold(
                None,
                |best: Option<(SiteId, Option<String>, f64)>, (x, u)| {
                    let l = load(x);
                    match best {
                        Some(b) if b.2 <= l => Some(b),
                        _ => Some((x, u, l)),
                    }
                },
            );
            if let Some((x, u, _)) = best {
                break 'found (*id, u.map(|u| (x.as_str().to_string(), u)));
            }
        }
        if (rows.len() as i64) < page {
            return Ok(None);
        }
        offset += page;
    };
    let via_site = via.as_ref().map(|(x, _)| x.as_str());
    let job = conn
        .query_row(
            "UPDATE downloads SET status = 'active', updated_at = ?1, via = ?3
             WHERE id = ?2 AND status = 'queued'
             RETURNING id, url, dest, sha256, attempts, site, service, creator_id, post_id, name, md5, preserve_existing,
                EXISTS(SELECT 1 FROM archive_download_requests ar WHERE ar.download_id = downloads.id),
                (SELECT staging FROM archive_download_requests WHERE download_id = downloads.id)",
            params![now(), id, via_site],
            |r| {
                Ok(Job {
                    id: r.get(0)?,
                    url: r.get(1)?,
                    dest: PathBuf::from(r.get::<_, String>(2)?),
                    sha256: r.get(3)?,
                    attempts: r.get(4)?,
                    site: r.get(5)?,
                    service: r.get(6)?,
                    creator_id: r.get(7)?,
                    post_id: r.get(8)?,
                    name: r.get(9)?,
                    md5: r.get(10)?,
                    preserve_existing: r.get(11)?,
                    extract_after: r.get(12)?,
                    archive_stage: r.get::<_, Option<String>>(13)?.map(PathBuf::from),
                    via: None,
                })
            },
        )
        .optional()?;
    let job = job.map(|mut j| {
        if let Some((x, u)) = via {
            log::info!("download {}: from {} (load sharing)", j.id, source_label(&x));
            j.via = Some(x);
            j.url = u;
        }
        j
    });
    if let Some(j) = &job {
        emit_status(core, j.id);
    }
    Ok(job)
}

/// A site's or booru's name, from its key ("kemono", "booru-gelbooru").
fn source_label(key: &str) -> &str {
    SiteId::parse(key)
        .map(|s| s.label())
        .ok()
        .or_else(|| crate::boorus::Booru::from_source(key).map(|b| b.label()))
        .unwrap_or(key)
}

/// The same file (by MD5) on another booru that's on, as cached, whose
/// file link works without a fresh visit, with fewer files running than
/// the own booru (`own`, a source key) and room for one more. Returns that
/// booru's source key and the file's link.
fn other_booru_copy(
    core: &Core,
    conn: &crate::db::Conn,
    own: &str,
    md5: &str,
    skip: &[String],
    own_full: bool,
) -> Option<(String, String)> {
    use crate::boorus::{Booru, Family};
    let running = |k: &str| core.site_slots.lock().get(k).map_or(0, |x| x.0);
    let own_running = running(own);
    // An idle booru gets its own file.
    if own_running == 0 && !own_full {
        return None;
    }
    let active = core.settings().boorus.active();
    let mut st = conn
        .prepare_cached(
            "SELECT booru, file_url FROM booru_posts_read
             WHERE md5 = ?1 AND file_url LIKE 'http%' AND hidden IS NULL
               AND (md5_ok IS NULL OR md5_ok IN (1, '1'))",
        )
        .ok()?;
    let rows: Vec<(String, String)> =
        st.query_map([md5.to_ascii_lowercase()], |r| Ok((r.get(0)?, r.get(1)?))).ok()?.flatten().collect();
    rows.into_iter()
        .filter_map(|(k, u)| Some((Booru::parse(&k)?, u)))
        // Sankaku's links expire; rule34.us and booru.org files are read
        // from the post page.
        .filter(|(b, _)| !matches!(b.family(), Family::Sankaku | Family::Rule34us | Family::Gelbooru01))
        .filter(|(b, _)| active.contains(b))
        .map(|(b, u)| (b.source_key(), u))
        .filter(|(k, _)| k != own && !skip.contains(k) && has_room(core, k) && (own_full || running(k) < own_running))
        .min_by_key(|(k, _)| running(k))
}

fn discard_replaced_previews(core: &Core, job: &Job) -> Result<()> {
    // A full-quality same-name attachment is now available. Drop only the
    // queued tickets for confirmed previews, never a preview's actual file.
    let conn = core.db.conn()?;
    conn.execute(
        "DELETE FROM downloads AS p WHERE p.post_id = ?1 AND p.service = ?2
           AND p.quality = 'preview' AND p.status = 'queued'
           AND EXISTS (SELECT 1 FROM downloads d WHERE d.id = ?3 AND d.quality IS NULL
                         AND d.revision IS NULL AND lower(trim(d.name)) = lower(trim(p.name)))",
        params![job.post_id, job.service, job.id],
    )?;
    Ok(())
}

fn emit_status(core: &Core, id: i64) {
    let _ = core.app.emit("download-status", id);
}

fn finish(core: &Arc<Core>, job: &Job, result: Result<bool>, cancelled: bool) -> Result<()> {
    // A blocked file whose hash was only known once downloaded.
    let saved_new = matches!(&result, Ok(true));
    let result = match result {
        Ok(saved) => blocked_after(core, job.id).map_or(Ok(saved), |sha| Err(Error::Blocked(sha))),
        Err(Error::Duplicate(path)) => blocked_after(core, job.id).map_or(Err(Error::Duplicate(path)), |sha| Err(Error::Blocked(sha))),
        other => other,
    };
    let mut conn = core.db.conn()?;
    match result {
        Ok(saved) => {
            // Record the real size of the finished file, then add it to the library.
            let size = std::fs::metadata(&job.dest).map(|m| m.len() as i64).ok();
            let finished = conn.execute(
                "UPDATE downloads SET status = 'done', error = NULL, total_bytes = COALESCE(?3, total_bytes),
                   done_bytes = COALESCE(?3, total_bytes, done_bytes), updated_at = ?2 WHERE id = ?1 AND status != 'done'",
                params![job.id, now(), size],
            )?;
            // Hand this connection back first: holding one while taking
            // another can starve the pool when many files finish at once.
            drop(conn);
            if saved && finished != 0 {
                crate::download_history::completed();
            }
            core.holds.succeeded(&job.source());
            if crate::external::detect(&job.url).is_none() && !on_booru(&job.url) {
                if let Ok(site) = SiteId::parse(job.served_by()) {
                    if core.mirrors.is_bad(site) {
                        core.mirrors
                            .set_health(site, true, "a download worked".into(), false);
                        core.emit_health();
                    }
                }
            }
            core.record_in_library(job.id)?;
            if saved && finished != 0 { let _ = core.app.emit("library-file-completed", job.id); }
            if saved && finished != 0 && !cancelled && job.extract_after {
                if let Err(e) = crate::archives::after_archive_download(core, job.id) {
                    log::warn!("download {}: could not queue extraction: {e}", job.id);
                }
            }
            if !job.extract_after {
                discard_replaced_previews(core, job)?;
            }
        }
        // Paused or removed by the user: the command already set the status.
        Err(_) if cancelled => {
            record_partial(&conn, job);
        }
        // Hydrus has the file: it counts as downloaded (played from
        // Hydrus's storage), and its tags, URLs and notes still go out.
        Err(Error::InHydrus(sha)) => {
            conn.execute(
                "UPDATE downloads SET status = 'done', error = NULL, sha256 = ?3, updated_at = ?2 WHERE id = ?1",
                params![job.id, now(), sha],
            )?;
            drop(conn);
            log::info!(
                "download {}: {} is in Hydrus already; not downloaded",
                job.id,
                job.name
            );
            core.record_in_library(job.id)?;
            discard_replaced_previews(core, job)?;
        }
        // Deleted in Hydrus: never downloaded again, like a file deleted
        // here (the post page can allow it again).
        Err(Error::Blocked(sha)) => {
            // A booru file was moved to the shared booru folder.
            let moved: Option<String> = conn
                .query_row("SELECT dest FROM downloads WHERE id = ?1", [job.id], |r| r.get(0))
                .optional()?;
            if let Some(d) = moved.filter(|d| std::path::Path::new(d) != job.dest.as_path()) {
                let in_library: bool = conn
                    .query_row("SELECT EXISTS(SELECT 1 FROM library_files WHERE dest = ?1)", [&d], |r| r.get(0))
                    .unwrap_or(true);
                if !in_library {
                    let _ = std::fs::remove_file(&d);
                }
            }
            conn.execute(
                "INSERT OR REPLACE INTO deleted_files
                   (site, service, creator_id, post_id, url, name, sha256, deleted_at)
                 SELECT site, service, creator_id, post_id, url, name, ?2, ?3 FROM downloads WHERE id = ?1",
                params![job.id, (sha.len() == 64).then_some(&sha), now()],
            )?;
            conn.execute("DELETE FROM downloads WHERE id = ?1", [job.id])?;
            drop(conn);
            if !job.extract_after {
                // Preflight reuse and blocked candidates never authorize
                // deleting a previously saved or untracked destination.
                if saved_new && !core.db.conn()?.query_row(
                    "SELECT EXISTS(SELECT 1 FROM library_files WHERE dest=?1)", [job.dest.to_string_lossy()], |r| r.get::<_,bool>(0),
                )? {
                    let _ = std::fs::remove_file(&job.dest);
                }
                let _ = std::fs::remove_file(job.part());
            }
            log::info!("download {}: {} is a file you blocked; skipped", job.id, job.name);
            let _ = core.app.emit("downloads-changed", ());
        }
        Err(Error::DeletedInHydrus(sha, client)) => {
            conn.execute(
                "INSERT OR REPLACE INTO deleted_files
                   (site, service, creator_id, post_id, url, name, sha256, deleted_at)
                 SELECT site, service, creator_id, post_id, url, name, ?2, ?3 FROM downloads WHERE id = ?1",
                params![job.id, sha, now()],
            )?;
            conn.execute("DELETE FROM downloads WHERE id = ?1", [job.id])?;
            log::info!(
                "download {}: {} was deleted in {client}; skipped",
                job.id,
                job.name
            );
            drop(conn);
            let _ = core.app.emit("downloads-changed", ());
        }
        // Another site's larger copy of the file is in its place.
        Err(Error::Smaller(existing)) => {
            drop(conn);
            log::info!(
                "download {}: {} is no larger than the other site's copy; kept that one",
                job.id,
                job.name
            );
            core.record_kept_larger(job.id, &existing)?;
            let _ = std::fs::remove_file(job.part());
        }
        // Another host's copy of a file the post already has.
        Err(Error::Duplicate(existing)) => {
            drop(conn);
            log::info!(
                "download {}: same file as {existing}; not kept twice",
                job.id
            );
            core.record_duplicate(job.id, &existing)?;
            // Retain a completed transfer until its new reference is durable.
            let _ = std::fs::remove_file(job.part());
            discard_replaced_previews(core, job)?;
        }
        Err(Error::NetworkPaused) => {
            record_partial(&conn, job);
            conn.execute(
                "UPDATE downloads SET status = 'queued', updated_at = ?2 WHERE id = ?1 AND status = 'active'",
                params![job.id, now()],
            )?;
        }
        // The host said to wait: every file from it waits, this one first in
        // line again, without counting as a failed attempt.
        Err(Error::SourceLimit { wait, message }) => {
            record_partial(&conn, job);
            let source = job.source();
            let until = core.holds.hold(&source, wait, &message);
            conn.execute(
                "UPDATE downloads SET status = 'queued', error = ?2, next_attempt_at = ?3, updated_at = ?4 WHERE id = ?1 AND status = 'active'",
                params![job.id, format!("{message}; all {} downloads wait until it's over.", crate::sources::label(&source)), until, now()],
            )?;
            let _ = core.app.emit("download-holds", ());
        }
        // The drive is full: hold the whole queue rather than fail file
        // after file; it starts again once there's space.
        Err(e) if crate::sources::is_disk_full(&e) => {
            record_partial(&conn, job);
            let (total, done): (Option<i64>, i64) = conn
                .query_row(
                    "SELECT total_bytes, done_bytes FROM downloads WHERE id = ?1",
                    [job.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap_or((None, 0));
            let remaining = total.map(|t| (t - done).max(0) as u64).unwrap_or(0);
            let root = job.dest.parent().unwrap_or(&job.dest);
            core.holds
                .hold_disk(root, crate::sources::space_needed(remaining));
            conn.execute(
                "UPDATE downloads SET status = 'queued', error = ?2, updated_at = ?3 WHERE id = ?1 AND status = 'active'",
                params![
                    job.id,
                    "The download drive is full; downloads start again once there's space.",
                    now()
                ],
            )?;
            let _ = core.app.emit("download-holds", ());
        }
        // Another site's copy failed: forget that copy (or note that site's
        // servers are down) and try again right away, from the post's own
        // site or another copy. Not counted as an attempt.
        Err(e) if job.via.is_some() => {
            record_partial(&conn, job);
            if e.to_string().starts_with("checksum mismatch") {
                mark_bad_copy(core, job);
            }
            let via = job.via.as_deref().unwrap_or_default();
            let label = source_label(via);
            match (&e, SiteId::parse(via)) {
                (Error::Unreachable(_), Ok(site)) => {
                    core.mirrors.set_health(site, false, e.to_string(), false);
                    core.emit_health();
                }
                _ => crate::mirrors::forget(&conn, &job.url, via, &job.post_id),
            }
            log::info!(
                "download {}: {label}'s copy failed ({e}); trying elsewhere",
                job.id
            );
            conn.execute(
                "UPDATE downloads SET status = 'queued', error = ?2, via = NULL, next_attempt_at = 0, updated_at = ?3 WHERE id = ?1 AND status = 'active'",
                params![job.id, format!("{label}'s copy failed ({e}); trying elsewhere."), now()],
            )?;
        }
        Err(e) => {
            record_partial(&conn, job);
            let attempts = job.attempts + 1;
            let permanent = matches!(
                e,
                Error::NotFound
                    | Error::Api {
                        status: 403 | 410,
                        ..
                    }
                    | Error::Unauthorized(_)
            );
            let outage = matches!(e, Error::Unreachable(_));
            if outage && crate::external::detect(&job.url).is_none() && !on_booru(&job.url) {
                if let Ok(site) = SiteId::parse(&job.site) {
                    core.mirrors.set_health(site, false, e.to_string(), false);
                    core.emit_health();
                }
            }
            // A MEGA file that's still online is always waited for: its
            // errors are quota and busy answers, or connections MEGA drops
            // when the quota runs out. It never fails over to another
            // version or a RedGifs copy; only a removed file fails.
            let mega_wait = crate::external::detect(&job.url) == Some(crate::external::Host::Mega)
                && !crate::external::mega_gone(&e);
            if mega_wait {
                let delay = (60 * 2i64.pow((attempts as u32 - 1).min(6))).min(3600); // 1m … 1h
                conn.execute(
                    "UPDATE downloads SET status = 'queued', error = ?2, attempts = ?3, next_attempt_at = ?4, updated_at = ?5
                     WHERE id = ?1 AND status = 'active'",
                    params![
                        job.id,
                        format!("{e} MEGA files are waited for until they download; trying again automatically."),
                        attempts,
                        now() + delay,
                        now()
                    ],
                )?;
            } else if outage && attempts < MAX_OUTAGE_ATTEMPTS {
                // Keep it queued and check back every so often; it resumes by
                // itself once the servers are back. With a copy on another
                // site, that one is used right away.
                let mirrored = core.settings().share_download_load
                    && crate::mirrors::mirrors_of(
                        &conn,
                        &job.site,
                        &job.service,
                        &job.creator_id,
                        &job.post_id,
                        job.sha256.as_deref(),
                        &job.name,
                    )
                    .is_ok_and(|m| !m.is_empty());
                let delay = if mirrored {
                    0
                } else {
                    (60 * 2i64.pow((attempts as u32 - 1).min(5))).min(1800) // 1m … 30m
                };
                conn.execute(
                    "UPDATE downloads SET status = 'queued', error = ?2, attempts = ?3, next_attempt_at = ?4, updated_at = ?5
                     WHERE id = ?1 AND status = 'active'",
                    params![job.id, format!("{e} Retrying automatically."), attempts, now() + delay, now()],
                )?;
            } else if (attempts >= MAX_ATTEMPTS && !outage
                || permanent
                || attempts >= MAX_OUTAGE_ATTEMPTS)
                && !job.preserve_existing
                && switch_to_fallback(core, &mut conn, job, &e)?
            {
                // The original can't be had: a lower-quality version is queued instead.
            } else if attempts >= MAX_ATTEMPTS && !outage
                || permanent
                || attempts >= MAX_OUTAGE_ATTEMPTS
            {
                if conn.execute(
                    "UPDATE downloads SET status = 'failed', error = ?2, attempts = ?3, updated_at = ?4 WHERE id = ?1 AND status = 'active'",
                    params![job.id, e.to_string(), attempts, now()],
                )? == 0 {
                    return Ok(());
                }
                // Hand this connection back first (queueing takes others).
                drop(conn);
                // A booru file is no post of the site's: nothing to report
                // or fall back to.
                if !on_booru(&job.url) {
                    // A file or link that's gone: reported to the post's site.
                    if let (Ok(site), Some(p)) = (
                        SiteId::parse(&job.site),
                        crate::reports::problem_for_failed_download(&job.url, &job.name, &e),
                    ) {
                        core.report_problem(site, &job.service, &job.creator_id, &job.post_id, p);
                    }
                    // What an earlier version of the post had in its place (not
                    // for files that are themselves from an earlier version).
                    if !is_revision_file(core, job.id) {
                        if let Err(e) = core.queue_revision_backup(
                            &job.site,
                            &job.service,
                            &job.creator_id,
                            &job.post_id,
                            &job.url,
                            &job.name,
                        ) {
                            log::warn!("could not queue earlier versions: {e}");
                        }
                    }
                    // A creator's RedGifs copies, left out while this was wanted.
                    if crate::external::detect(&job.url) != Some(crate::external::Host::Redgifs) {
                        if let Err(e) = core.queue_redgifs_backup(
                            &job.site,
                            &job.service,
                            &job.creator_id,
                            &job.post_id,
                        ) {
                            log::warn!("could not queue RedGifs copies: {e}");
                        }
                    }
                    // Other versions of it a file rule left out (twin lines).
                    if let Err(e) = core.queue_twin_backup(
                        &job.site,
                        &job.service,
                        &job.creator_id,
                        &job.post_id,
                        &job.url,
                    ) {
                        log::warn!("could not queue other versions: {e}");
                    }
                    // The post's preview GIFs, left out while this video was wanted.
                    if let Err(e) = core.queue_gif_backup(
                        &job.site,
                        &job.service,
                        &job.creator_id,
                        &job.post_id,
                        &job.url,
                    ) {
                        log::warn!("could not queue preview GIFs: {e}");
                    }
                    // Lower versions of the post, left out while this was wanted.
                    if let Err(e) = core.queue_version_backup(
                        &job.site,
                        &job.service,
                        &job.creator_id,
                        &job.post_id,
                    ) {
                        log::warn!("could not queue lower versions: {e}");
                    }
                }
            } else {
                let delay = 30 * 2i64.pow(attempts as u32 - 1); // 30s, 1m, 2m, 4m, 8m
                conn.execute(
                    "UPDATE downloads SET status = 'queued', error = ?2, attempts = ?3, next_attempt_at = ?4, updated_at = ?5
                     WHERE id = ?1 AND status = 'active'",
                    params![job.id, e.to_string(), attempts, now() + delay, now()],
                )?;
            }
            log::warn!("download {} failed (attempt {attempts}): {e}", job.id);
        }
    }
    emit_status(core, job.id);
    Ok(())
}

fn is_revision_file(core: &Core, id: i64) -> bool {
    core.db
        .conn()
        .ok()
        .and_then(|c| {
            c.query_row(
                "SELECT revision IS NOT NULL FROM downloads WHERE id = ?1",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .ok()
        })
        .unwrap_or(false)
}

/// `name.ext` -> `name [LQ 720p].ext`, in the same folder.
pub fn lowq_path(dest: &Path, label: &str) -> PathBuf {
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = match dest.extension() {
        Some(ext) => format!("{stem} [LQ {label}].{}", ext.to_string_lossy()),
        None => format!("{stem} [LQ {label}]"),
    };
    dest.with_file_name(name)
}

/// The original failed for good: queue the next lower-quality version, if
/// the site offered one. Returns false when there's nothing to fall back to.
fn switch_to_fallback(core: &Core, conn: &mut crate::db::Conn, job: &Job, err: &Error) -> Result<bool> {
    let tx = conn.write_transaction()?;
    let Some((fallbacks, original_url)): Option<(Option<String>, Option<String>)> = tx.query_row(
        "SELECT fallbacks, COALESCE(original_url, url) FROM downloads WHERE id = ?1 AND status = 'active'",
        [job.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()? else { return Ok(false) };
    let mut alts: Vec<crate::sites::Alternate> = fallbacks
        .and_then(|f| serde_json::from_str(&f).ok())
        .unwrap_or_default();
    if alts.is_empty() {
        return Ok(false);
    }
    let next = alts.remove(0);
    // Work out the original destination (job.dest may already be a fallback).
    let (orig_dest, prev_label): (String, Option<String>) = tx.query_row(
        "SELECT dest, quality FROM downloads WHERE id = ?1",
        [job.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let orig_dest = match prev_label {
        Some(l) => orig_dest.replace(&format!(" [LQ {l}]"), ""),
        None => orig_dest,
    };
    let new_dest = lowq_path(Path::new(&orig_dest), &next.label);
    let new_name = new_dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    tx.execute(
        "DELETE FROM downloads WHERE dest = ?1 AND id != ?2",
        params![new_dest.to_string_lossy(), job.id],
    )?;
    tx.execute(
        "UPDATE downloads SET url = ?2, dest = ?3, name = ?4, quality = ?5, original_url = ?6, fallbacks = ?7,
           sha256 = NULL, total_bytes = ?8, done_bytes = 0, attempts = 0, next_attempt_at = 0, status = 'queued',
           error = ?9, updated_at = ?10
         WHERE id = ?1",
        params![
            job.id,
            next.url,
            new_dest.to_string_lossy(),
            new_name,
            next.label,
            original_url,
            (!alts.is_empty()).then(|| serde_json::to_string(&alts).unwrap_or_default()),
            next.size,
            format!("Original unavailable ({err}); downloading the {} version instead.", next.label),
            now()
        ],
    )?;
    tx.commit()?;
    let _ = std::fs::remove_file(job.part());
    log::info!(
        "download {}: original failed, falling back to {}",
        job.id,
        next.label
    );
    core.dl_wake.notify_one();
    Ok(true)
}

/// Store how much of the file is saved, so paused/queued rows show it.
fn record_partial(conn: &crate::db::Conn, job: &Job) {
    if job.extract_after && job.archive_stage.is_none() { return; }
    if let Ok(m) = std::fs::metadata(job.part()) {
        let _ = conn.execute(
            "UPDATE downloads SET done_bytes = ?2 WHERE id = ?1",
            params![job.id, m.len() as i64],
        );
    }
}

fn prepare_archive_stage(core: &Core, job: &mut Job) -> Result<()> {
    if let Some(dir) = &job.archive_stage {
        if !dir.symlink_metadata()?.file_type().is_dir() {
            return Err(Error::other("Archive staging is no longer a directory"));
        }
        match job.part().symlink_metadata() {
            Ok(meta) if !meta.file_type().is_file() => return Err(Error::other("Invalid archive partial")),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        return Ok(());
    }
    // Keep a private per-transfer directory next to the destination, so
    // promotion is no-clobber on the same volume. Persist it for resume.
    let parent = job.dest.parent().ok_or_else(|| Error::other("Missing archive destination parent"))?;
    let dir = tempfile::Builder::new().prefix(&format!(".archive-{}-", job.id)).tempdir_in(parent)?;
    let n = core.db.conn()?.execute(
        "UPDATE archive_download_requests SET staging = ?2 WHERE download_id = ?1 AND staging IS NULL",
        params![job.id, dir.path().to_string_lossy()],
    )?;
    if n == 0 { return Err(Error::other("Archive download is no longer queued")); }
    job.archive_stage = Some(dir.keep());
    Ok(())
}

fn clear_archive_stage(dir: &Path) {
    // Do not recursively remove arbitrary contents (or follow a replaced symlink).
    if dir.symlink_metadata().is_ok_and(|m| m.file_type().is_dir()) {
        let _ = std::fs::remove_file(dir.join("payload.part"));
        let _ = std::fs::remove_dir(dir);
    }
}

pub(crate) fn part_path(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(".part");
    PathBuf::from(p)
}

/// A file's SHA-256 and MD5, worked out as it downloads.
#[derive(Clone, Default)]
pub(crate) struct Hashes {
    sha: Sha256,
    md5: md5::Md5,
}

impl Hashes {
    pub(crate) fn update(&mut self, b: &[u8]) {
        self.sha.update(b);
        self.md5.update(b);
    }

    /// (SHA-256, MD5) as lower-case hex.
    pub(crate) fn finish(self) -> (String, String) {
        (
            hex::encode(self.sha.finalize()),
            hex::encode(self.md5.finalize()),
        )
    }
}

async fn hash_file(path: &Path, hasher: &mut Hashes) -> Result<()> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(())
}

/// URLs to try for a file, best first. Kemono-family `/data/` links redirect
/// to one of several file servers; if that one is down, the others are tried
/// directly.
fn candidate_urls(core: &Core, url: &str) -> Vec<String> {
    let mut out = vec![url.to_string()];
    let Some(rest) = url.strip_prefix("https://") else {
        return out;
    };
    let (host, path) = rest
        .split_once('/')
        .map(|(h, p)| (h, format!("/{p}")))
        .unwrap_or((rest, String::new()));
    let kemono_host = SiteId::ALL
        .iter()
        .filter(|s| s.file_mirrors())
        .map(|s| core.http.host(*s))
        .find(|h| {
            host == h
                || host
                    .strip_suffix(h.as_str())
                    .is_some_and(|p| p.ends_with('.'))
        });
    if let Some(base) = kemono_host {
        if path.starts_with("/data/") {
            for n in KEMONO_FILE_SERVERS {
                let mirror = format!("https://{n}.{base}{path}");
                if !out.contains(&mirror) {
                    out.push(mirror);
                }
            }
        }
    }
    out
}

fn is_outage_status(s: u16) -> bool {
    matches!(s, 500 | 502 | 503 | 504 | 520..=530)
}

/// Open the download, falling back across mirrors when servers don't answer.
async fn open_stream(core: &Core, url: &str, start: u64) -> Result<reqwest::Response> {
    let mut last = String::new();
    let candidates = candidate_urls(core, url);
    for (i, u) in candidates.iter().enumerate() {
        let mut req = crate::boorus::Booru::file_request(core.http.dl_client().get(u), u);
        if start > 0 {
            req = req.header(RANGE, format!("bytes={start}-"));
        }
        match req.send().await {
            Ok(r) if is_outage_status(r.status().as_u16()) => {
                last = format!("{} answered {}", host_of(u), r.status());
            }
            Ok(r) => {
                if i > 0 {
                    log::info!("download fell back to {}", host_of(u));
                }
                // A booru behind a browser check refusing its file: the
                // check's clearance ran out. Its window opens again; the
                // booru's failed downloads are retried once it's passed.
                if matches!(r.status().as_u16(), 401 | 403) {
                    if let Some(b) = crate::boorus::Booru::for_url(u).filter(|b| crate::booru_check::behind_check(*b)) {
                        crate::booru_check::reopen(b);
                    }
                }
                return Ok(r);
            }
            Err(e) if e.is_connect() || e.is_timeout() || e.is_request() => {
                last = format!("{} didn't respond", host_of(u));
                log::debug!("{u}: {e}");
            }
            Err(e) => return Err(e.into()),
        }
    }
    let what = if candidates.len() > 1 {
        format!(
            "None of the file servers responded ({last}); the site's file servers seem to be down."
        )
    } else {
        format!("The file server isn't reachable ({last}).")
    };
    Err(Error::Unreachable(what))
}

/// A host saying to slow down (429) or that its bandwidth quota is used up
/// (509, MEGA's transfer quota): every file from it waits as long as it says.
fn limit_error(resp: &reqwest::Response, who: &str) -> Option<Error> {
    let h = resp.headers();
    match resp.status().as_u16() {
        429 => Some(Error::source_limit(
            crate::sources::retry_after(h),
            format!("{who} asked to slow down"),
        )),
        509 => {
            // MEGA says how long until the quota allows more.
            let wait = h
                .get("X-MEGA-Time-Left")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|n| *n > 0)
                .or_else(|| crate::sources::retry_after(h));
            Some(Error::source_limit(
                wait,
                format!("{who}'s download quota is used up for now"),
            ))
        }
        _ => None,
    }
}

fn host_label(url: &str) -> &'static str {
    crate::external::detect(url)
        .map(|h| h.label())
        .or_else(|| crate::boorus::Booru::for_url(url).map(|b| b.label()))
        .unwrap_or("The file host")
}

/// A booru's file (a booru post queued for a creator), not the site's.
fn on_booru(url: &str) -> bool {
    crate::boorus::Booru::for_url(url).is_some()
}

fn host_of(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or(url)
}

/// Health check: start downloading a real file (with the same server
/// fallbacks as real downloads) and read up to 512 KB of it.
/// Returns (server host, bytes read, seconds).
pub async fn probe_file(core: &Core, url: &str) -> Result<(String, u64, f64)> {
    let t = Instant::now();
    let mut network = core.http.network.enter()?;
    let resp = network.run(open_stream(core, url, 0)).await??;
    let status = resp.status();
    if !status.is_success() {
        return Err(Error::Api {
            site: host_of(resp.url().as_str()).into(),
            status: status.as_u16(),
            message: status.to_string(),
        });
    }
    let host = host_of(resp.url().as_str()).to_string();
    let mut stream = resp.bytes_stream();
    let mut got = 0u64;
    let deadline = Instant::now() + Duration::from_secs(20);
    while got < 512 * 1024 {
        let left = deadline.saturating_duration_since(Instant::now());
        match network.run(tokio::time::timeout(left, stream.next())).await? {
            Ok(Some(Ok(c))) => got += c.len() as u64,
            Ok(Some(Err(e))) => {
                return Err(Error::Unreachable(format!(
                    "{host} dropped the connection ({e})"
                )))
            }
            Ok(None) | Err(_) => break,
        }
    }
    if got == 0 {
        return Err(Error::Unreachable(format!("{host} sent no data")));
    }
    Ok((host, got, t.elapsed().as_secs_f64()))
}

/// For sites whose file links come from the post detail and can expire,
/// fetch the post again and return the file's current link.
async fn refresh_url(core: &Core, job: &Job) -> Option<String> {
    if job.via.is_some() || on_booru(&job.url) {
        return None; // another site's copy: tried elsewhere instead
    }
    let site = SiteId::parse(&job.site).ok()?;
    if !site.files_need_detail() {
        return None;
    }
    let post = crate::sites::kemono::post_with_ttl(
        &core.http,
        site,
        &job.service,
        &job.creator_id,
        &job.post_id,
        None,
    )
    .await
    .ok()?;
    let fresh = post.files.into_iter().find(|f| f.name == job.name)?.url;
    let current: String = core
        .db
        .conn()
        .ok()?
        .query_row("SELECT url FROM downloads WHERE id = ?1", [job.id], |r| {
            r.get(0)
        })
        .ok()?;
    if fresh == current {
        return None;
    }
    let _ = core.db.conn().map(|c| {
        c.execute(
            "UPDATE downloads SET url = ?2 WHERE id = ?1",
            params![job.id, fresh],
        )
    });
    log::info!("download {}: refreshed expired link", job.id);
    Some(fresh)
}

/// The job's file from the same post on another site, matched by SHA-256
/// (the hash the site gave, or the one in a Kemono-style file path).
async fn other_site_url(core: &Arc<Core>, job: &Job, slot: &Mutex<String>) -> Option<String> {
    if job.via.is_some() || on_booru(&job.url) {
        return None;
    }
    let site = SiteId::parse(&job.site).ok()?;
    let sha = job.sha256.clone().or_else(|| sha_in_path(&job.url))?;
    let (other, url) = core
        .file_on_other_site(site, &job.service, &job.creator_id, &job.post_id, &sha)
        .await?;
    // That site's servers failing too, or its slots all taken: wait for
    // the own site instead of holding a slot on a third.
    let paused = core.paused_download_sources.lock();
    if paused.contains(other.as_str())
        || core.settings().disabled_sources.iter().any(|s| s == other.as_str())
        || core.holds.held().iter().any(|s| s == other.as_str())
        || core.mirrors.is_bad(other)
        || !has_room(core, other.as_str())
    {
        return None;
    }
    // The file now takes a slot on the other site's servers.
    let mut s = slot.lock();
    mark_slot(core, &s, false);
    mark_slot(core, other.as_str(), true);
    *s = other.as_str().to_string();
    drop(s);
    log::info!(
        "download {}: {} unreachable, getting the same file from {}",
        job.id,
        site.label(),
        other.label()
    );
    Some(url)
}

/// `…/ab/cd/<sha256>.ext` -> the SHA-256.
/// The hash of a finished download when the user blocked it (by either
/// hash; see `Core::blocked_download`).
fn blocked_after(core: &Core, id: i64) -> Option<String> {
    let (sha, md5, name): (Option<String>, Option<String>, String) = core
        .db
        .conn()
        .ok()?
        .query_row("SELECT sha256, md5, name FROM downloads WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .ok()?;
    let job_of: (String, String, String) = core
        .db
        .conn()
        .ok()?
        .query_row("SELECT site, service, creator_id FROM downloads WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .ok()?;
    core.blocked_download(sha.as_deref(), md5.as_deref(), &name, (&job_of.0, &job_of.1, &job_of.2))
}

pub(crate) fn sha_in_path(url: &str) -> Option<String> {
    let stem = url
        .split(['?', '#'])
        .next()?
        .rsplit('/')
        .next()?
        .split('.')
        .next()?;
    (stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| stem.to_ascii_lowercase())
}

/// A reuse candidate must be a regular managed file, not a symlink or
/// a path from an external/Hydrus library.
pub(crate) fn managed_file(root: &Path, path: &Path) -> bool {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) { return false; }
    root.canonicalize().ok().zip(path.canonicalize().ok())
        .is_some_and(|(root,path)| path != root && path.starts_with(root))
}

/// The cached hash is only a candidate selector; verify the actual bytes.
/// A missing/stale first candidate must not hide good later candidates.
pub(crate) fn verified_library_copy(core: &Core, sha: Option<&str>, md5: Option<&str>, except: Option<&Path>)
    -> Result<Option<(String, String, String)>> {
    if sha.is_none() && md5.is_none() { return Ok(None); }
    let conn = core.db.conn()?;
    let paths: Vec<String> = conn.prepare_cached(
        "SELECT dest FROM library_files
         WHERE (sha256 IN (lower(?1),upper(?1)) OR md5 IN (lower(?2),upper(?2)))
            AND missing_at IS NULL AND (extracted_to IS NULL OR dest<>extracted_to)
         GROUP BY dest ORDER BY MIN(id)",
    )?.query_map(params![sha, md5], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    drop(conn);
    let root = core.download_root();
    Ok(paths.into_iter().find_map(|d| {
        let path = Path::new(&d);
        if except == Some(path) || !managed_file(&root, path) { return None; }
        let (actual_sha, actual_md5) = matching_hashes(path, sha, md5)?;
        Some((d, actual_sha, actual_md5))
    }))
}

fn known_copy(core: &Core, job: &Job) -> Option<(String, String, String)> {
    let sha = job.sha256.clone().or_else(|| sha_in_path(&job.url));
    verified_library_copy(core, sha.as_deref(), job.md5.as_deref(), Some(&job.dest)).ok().flatten()
}

/// A file that gets less than `SLOW_BYTES` in `SLOW_WINDOW` (a server that
/// trickles, or keeps dropping and reconnecting) gives its slot up.
const SLOW_WINDOW: Duration = Duration::from_secs(180);
const SLOW_BYTES: i64 = 2 << 20;
const SLOW_MESSAGE: &str = "the server is too slow right now (under 2 MB in 3 minutes); trying again later";

/// Whether the stretch that `mark` began has run its time with too little
/// arriving; a stretch that got enough starts a new one.
fn too_slow(mark: &mut (Instant, i64), bytes: i64) -> bool {
    if mark.0.elapsed() < SLOW_WINDOW {
        return false;
    }
    if bytes - mark.1 < SLOW_BYTES {
        return true;
    }
    *mark = (Instant::now(), bytes);
    false
}

/// Read a booru post that its list didn't give in full, keep its tags, and
/// point the download at its file (with the file's extension).
async fn booru_post_first(core: &Arc<Core>, job: &mut Job) -> Result<()> {
    let Some((b, id)) = crate::boorus::parse_queue_post_id(&job.post_id) else {
        return Ok(());
    };
    let is_page = crate::boorus::Booru::from_post_url(&job.url)
        .is_some_and(|(board, post)| board == b && post == id);
    if !is_page && !crate::boorus::fetch_before_download(b) {
        return Ok(());
    }
    let acct = core.settings().boorus.account(b);
    let full = match crate::boorus::post_by_id(&core.http, b, &acct, &id).await {
        Ok(Some(p)) => p,
        // The file's own URL is known: download it all the same.
        _ if !is_page => return Ok(()),
        Ok(None) => return Err(Error::NotFound),
        Err(e) => return Err(e),
    };
    let file = full.file_url.as_ref().filter(|u| crate::boorus::Booru::valid_media_url(u));
    if file.is_none() && is_page {
        // Sankaku shows guests no file for some posts.
        return Err(Error::other(match full.hidden.as_deref() {
            Some("level") => format!("{} shows this file only when logged in: log in under Settings → Boorus", b.label()),
            _ => format!("{} has no file for this post", b.label()),
        }));
    }
    let Some(file) = file.cloned() else {
        return Ok(());
    };
    crate::boorus::save_post(&**core.db.conn()?, &full, None)?;
    if file == job.url {
        return Ok(());
    }
    let ext = file
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .and_then(|n| n.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 5);
    if let Some(ext) = ext {
        let stem = job.dest.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        job.dest = job.dest.with_file_name(format!("{stem}.{ext}"));
        job.name = format!("{id}.{ext}");
    }
    if job.md5.is_none() {
        job.md5 = full.md5.clone();
    }
    job.url = file;
    core.db.conn()?.execute(
        "UPDATE downloads SET url = ?2, dest = ?3, name = ?4, md5 = COALESCE(md5, ?5) WHERE id = ?1",
        params![job.id, job.url, job.dest.to_string_lossy(), job.name, job.md5],
    )?;
    Ok(())
}

/// The separate legacy same-post quality preference applies only to a
/// uniquely tracked file from another mirror, never to a shared path or
/// an untracked/user-owned file.
fn replaceable_mirror_destination(conn: &rusqlite::Connection, job: &Job, root: &Path) -> Result<bool> {
    if job.preserve_existing || job.extract_after || crate::extract::is_archive(&job.dest)
        || !managed_file(root, &job.dest) {
        return Ok(false);
    }
    let wanted: bool = conn.query_row(
        "SELECT COUNT(*)=1 AND COALESCE(MAX(site<>?2 AND service=?3 AND post_id=?4
             AND lower(trim(name))=lower(trim(?5)) AND missing_at IS NULL AND extracted_to IS NULL),0)
         FROM library_files WHERE dest=?1",
        params![job.dest.to_string_lossy(),job.site,job.service,job.post_id,job.name], |r| r.get(0),
    )?;
    Ok(wanted)
}

/// Reconnects in a row without receiving any new bytes before giving up on
/// this attempt (progress resets the count).
const RECONNECTS: u32 = 5;

async fn run(core: &Arc<Core>, job: &mut Job, cancel: &AtomicBool, slot: &Mutex<String>) -> Result<Option<CompletedTransfer>> {
    let mut network = core.http.network.enter()?;
    if let Some(dir) = job.dest.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    if job.extract_after {
        match tokio::fs::symlink_metadata(&job.dest).await {
            Ok(_) => return Err(Error::other("The archive's download destination is already occupied")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    if tokio::fs::symlink_metadata(&job.dest).await.is_ok() {
        let mut sha = job.sha256.clone().or_else(|| sha_in_path(&job.url));
        let md5 = job.md5.clone();
        // Retrying an unavailable original can select the very same fallback
        // again. Verify its recorded bytes instead of orphaning an identical
        // copy at a new sibling path. Never trust a filename alone.
        if sha.is_none() && md5.is_none() && !job.preserve_existing {
            sha = core.db.conn()?.query_row(
                "SELECT l.sha256 FROM downloads d JOIN library_files l
                   ON l.site=d.site AND l.service=d.service AND l.creator_id=d.creator_id
                   AND l.post_id=d.post_id AND l.url=d.url
                 WHERE d.id=?1 AND d.quality IS NOT NULL AND l.quality=d.quality
                   AND l.original_url=d.original_url AND l.dest=d.dest
                   AND l.missing_at IS NULL AND l.sha256 IS NOT NULL",
                [job.id], |r| r.get::<_, String>(0),
            ).optional()?;
        }
        if (sha.is_some() || md5.is_some()) && managed_file(&core.download_root(), &job.dest) {
            let dest = job.dest.clone();
            let checked = tokio::task::spawn_blocking(move || {
                matching_hashes(&dest, sha.as_deref(), md5.as_deref())
            }).await.map_err(|e| Error::other(e.to_string()))?;
            if let Some((sha, md5)) = checked {
                remember_checked_copy(core, job, &sha, &md5, job.sha256.is_some(), "reused destination file")?;
                return Ok(None);
            }
        }
        // Unknown or different bytes aren't a verified prior download.
        // Keep that file and its references untouched, except for the
        // existing same-post larger-copy preference, rechecked at save.
        let conn = core.db.conn()?;
        if !replaceable_mirror_destination(&conn, job, &core.download_root())? {
            let dest = verified_sibling(&conn, &job.dest)?;
            let n = conn.execute(
                "UPDATE downloads SET dest = ?2, done_bytes = 0, preserve_existing = 1 WHERE id = ?1 AND status = 'active'",
                params![job.id, dest.to_string_lossy()],
            )?;
            if n == 0 { return Err(Error::other("Download is no longer active")); }
            job.dest = dest;
            job.preserve_existing = true;
        }
    }
    // A database hash is a candidate, not proof of the bytes on disk.
    if !job.dest.exists() && !job.preserve_existing && !job.extract_after && !crate::extract::is_archive(&job.dest) && (job.sha256.is_some() || job.md5.is_some() || sha_in_path(&job.url).is_some()) {
        let (owner, candidate) = (Arc::clone(core), job.clone());
        if let Some((existing, sha, md5)) = tokio::task::spawn_blocking(move || known_copy(&owner, &candidate))
            .await.map_err(|e| Error::other(e.to_string()))?
        {
            let checked_sha = job.sha256.is_some() || sha_in_path(&job.url).is_some();
            remember_checked_copy(core, job, &sha, &md5, checked_sha, "reused library file")?;
            return Err(Error::Duplicate(existing));
        }
    }
    // The user blocked this file (by its hash, anywhere).
    if let Some(sha) = job.sha256.clone().or_else(|| sha_in_path(&job.url)) {
        if core.hash_blocked_for(&sha, (&job.site, &job.service, &job.creator_id)) {
            return Err(Error::Blocked(sha));
        }
    }
    if let Some(md5) = &job.md5 {
        if core.md5_blocked(md5) {
            return Err(Error::Blocked(md5.clone()));
        }
    }
    // Hydrus has it already (or the user deleted it there): nothing to fetch.
    if !job.preserve_existing {
        if let Some(e) = network.run(crate::hydrus_push::precheck(
        core,
        &job.site,
        &job.service,
        &job.creator_id,
        &job.post_id,
        job.sha256.as_deref(),
        job.md5.as_deref(),
        Some(&job.url),
    ))
    .await?
        {
            return Err(e);
        }
    }
    if job.extract_after {
        prepare_archive_stage(core, job)?;
    }
    // rule34.us and rule34.xyz: the post page gives the file (rule34.us
    // lists leave its type out) and the tags (rule34.xyz lists leave them
    // out). Asked only now, once Hydrus and the library haven't got it.
    network.run(booru_post_first(core, job)).await??;
    match crate::external::detect(&job.url) {
        Some(crate::external::Host::Filen) => return run_filen(core, job, cancel, &mut network).await.map(Some),
        Some(_) => return run_external(core, job, cancel, &mut network).await.map(Some),
        None => {}
    }
    let part = job.part();
    let mut hasher = Hashes::default();
    // How many bytes of the .part file `hasher` has seen.
    let mut hashed: u64 = 0;
    let mut stalls: u32 = 0;
    // The most of the file any try got. A try only counts as progress when
    // it gets further than that: a server that cuts off at the same place
    // and can't resume would otherwise start the file over forever.
    let mut furthest: u64 = 0;
    let mut url = job.url.clone();
    let mut refreshed = false;
    let mut tried_other_site = job.extract_after;
    // Answers that announced a file but sent none of it, in a row.
    let mut empty_answers: u32 = 0;
    // When the last stretch of `SLOW_WINDOW` began, and the bytes on disk then.
    let mut mark = (Instant::now(), 0i64);
    // A low speed limit of the user's own isn't a slow server.
    let check_slow = {
        let l = core.settings().speed_limit_bytes();
        l == 0 || l >= 1 << 20
    };

    'attempt: loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::other("cancelled"));
        }
        let mut start = tokio::fs::metadata(&part)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        // Reconnecting over and over without getting anywhere: give the
        // slot back (another site's copy, else a retry later).
        if check_slow && too_slow(&mut mark, start as i64) {
            if !tried_other_site {
                tried_other_site = true;
                if let Some(alt) = network.run(other_site_url(core, job, slot)).await? {
                    url = alt;
                    stalls = 0;
                    mark = (Instant::now(), start as i64);
                    continue;
                }
            }
            return Err(Error::Unreachable(SLOW_MESSAGE.into()));
        }
        let resp = match network.run(open_stream(core, &url, start)).await? {
            Ok(r) => r,
            Err(Error::Unreachable(_)) if stalls < RECONNECTS && start > 0 => {
                stalls += 1;
                tokio::time::sleep(Duration::from_secs(2 * stalls as u64)).await;
                continue;
            }
            Err(e) => {
                // The file may have moved (Pawchive): look the post up again.
                if !refreshed {
                    refreshed = true;
                    if let Some(fresh) = network.run(refresh_url(core, job)).await? {
                        url = fresh;
                        continue;
                    }
                }
                // The same file in the same post on another site (Kemono's
                // servers down: Pawchive or cum.st, by SHA-256).
                if !tried_other_site && matches!(e, Error::Unreachable(_) | Error::NotFound) {
                    tried_other_site = true;
                    if let Some(alt) = network.run(other_site_url(core, job, slot)).await? {
                        url = alt;
                        continue;
                    }
                }
                return Err(e);
            }
        };
        let status = resp.status();
        if let Some(e) = limit_error(
            &resp,
            &crate::boorus::Booru::for_url(&url)
                .map(|b| b.label().to_string())
                .or_else(|| SiteId::parse(job.served_by()).ok().map(|s| s.label().to_string()))
                .unwrap_or_default(),
        ) {
            return Err(e);
        }
        if status.as_u16() == 416 && start > 0 {
            // Range not satisfiable. Either the .part file is already the
            // whole file, or the server doesn't do ranges at all (Pawchive's
            // signed links): then start the file over.
            let full = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next())
                .and_then(|n| n.trim().parse::<u64>().ok());
            if full == Some(start) {
                if hashed != start {
                    hasher = Hashes::default();
                    hash_file(&part, &mut hasher).await?;
                }
                return Ok(Some(CompletedTransfer { part, hashes: hasher.finish() }));
            }
            log::info!(
                "download {}: server can't resume, starting the file over",
                job.id
            );
            let _ = tokio::fs::remove_file(&part).await;
            hashed = 0;
            hasher = Hashes::default();
            continue;
        }
        // Signed links (Pawchive deferred files) expire: get a fresh one once.
        // Links can expire or files move between servers (Pawchive): on any
        // error status, look the post up again once and use the new link.
        if !status.is_success() && !refreshed {
            refreshed = true;
            if let Some(fresh) = network.run(refresh_url(core, job)).await? {
                url = fresh;
                continue;
            }
        }
        if !status.is_success() {
            return Err(match status.as_u16() {
                404 => Error::NotFound,
                s => Error::Api {
                    site: "file server".into(),
                    status: s,
                    message: status.to_string(),
                },
            });
        }
        if status.as_u16() == 200 {
            start = 0; // server ignored the Range header: start over
        }
        let total = resp.content_length().map(|l| (l + start) as i64);
        // Data is flowing again, so any earlier error no longer applies.
        record_stream_start(core, job.id, total, start as i64)?;

        if hashed != start {
            hasher = Hashes::default();
            hashed = 0;
            if start > 0 {
                hash_file(&part, &mut hasher).await?;
                hashed = start;
            }
        }
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(start > 0)
            .truncate(start == 0)
            .open(&part)
            .await?;
        let mut out = tokio::io::BufWriter::with_capacity(1 << 20, file);
        let mut stream = resp.bytes_stream();
        let mut done = start as i64;
        let (mut last_emit, mut last_save) = (Instant::now(), Instant::now());
        let mut window = (Instant::now(), done);
        let mut dropped: Option<String> = None;
        while let Some(chunk) = next_download_chunk(&mut network, stream.next(), &mut out).await? {
            if cancel.load(Ordering::Relaxed) {
                out.flush().await?;
                return Err(Error::other("cancelled"));
            }
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => {
                    dropped = Some(e.to_string());
                    break;
                }
            };
            core.throttle.take(chunk.len()).await;
            out.write_all(&chunk).await?;
            hasher.update(&chunk);
            hashed += chunk.len() as u64;
            done += chunk.len() as i64;
            if check_slow && too_slow(&mut mark, done) {
                out.flush().await?;
                drop(out);
                if !tried_other_site {
                    tried_other_site = true;
                    if let Some(alt) = network.run(other_site_url(core, job, slot)).await? {
                        log::info!("download {}: too slow; trying another site's copy", job.id);
                        url = alt;
                        stalls = 0;
                        mark = (Instant::now(), done);
                        continue 'attempt;
                    }
                }
                return Err(Error::Unreachable(SLOW_MESSAGE.into()));
            }
            if last_emit.elapsed() >= Duration::from_millis(500) {
                let secs = window.0.elapsed().as_secs_f64().max(0.001);
                let speed = (done - window.1) as f64 / secs;
                window = (Instant::now(), done);
                last_emit = Instant::now();
                let _ = core.app.emit(
                    "download-progress",
                    Progress {
                        id: job.id,
                        done_bytes: done,
                        total_bytes: total,
                        speed,
                    },
                );
            }
            save_progress_if_due(core, job.id, done, &mut last_save);
        }
        out.flush().await?;
        drop(out);
        if dropped.is_none() && total.is_some_and(|t| done < t) {
            dropped = Some(format!(
                "connection closed early ({done} of {} bytes)",
                total.unwrap_or(0)
            ));
        }
        let Some(reason) = dropped else {
            return Ok(Some(CompletedTransfer { part, hashes: hasher.finish() }));
        };
        // The server says the file is there but never sends a byte of it
        // (cum.st has files stored empty): not an outage. Use another
        // site's copy, else give up on this one.
        if done as u64 == start && total.is_some_and(|t| t > done) {
            empty_answers += 1;
        } else {
            empty_answers = 0;
        }
        if empty_answers >= 3 {
            if !tried_other_site {
                tried_other_site = true;
                if let Some(alt) = network.run(other_site_url(core, job, slot)).await? {
                    log::info!("download {}: the server sends no data; trying another site's copy", job.id);
                    url = alt;
                    stalls = 0;
                    empty_answers = 0;
                    continue;
                }
            }
            return Err(Error::Api {
                site: "file server".into(),
                status: 410,
                message: "the site's copy of this file is broken (it's listed, but the server sends no data)".into(),
            });
        }
        // Dropped mid-file: reconnect and continue from where it stopped.
        if done as u64 > start && done as u64 > furthest {
            furthest = done as u64;
            stalls = 0;
        } else {
            stalls += 1;
        }
        log::info!(
            "download {}: {reason}; resuming at {done} bytes (try {stalls})",
            job.id
        );
        if stalls >= RECONNECTS {
            if !refreshed {
                refreshed = true;
                if let Some(fresh) = network.run(refresh_url(core, job)).await? {
                    url = fresh;
                    stalls = 0;
                    continue;
                }
            }
            return Err(Error::Unreachable(format!(
                "connection keeps dropping ({reason})."
            )));
        }
        tokio::time::sleep(Duration::from_secs(1 + stalls as u64)).await;
    }
}

fn record_stream_start(core: &Core, id: i64, total: Option<i64>, done: i64) -> Result<()> {
    core.db.conn()?.execute(
        "UPDATE downloads SET total_bytes = COALESCE(?2, total_bytes), done_bytes = ?3, error = NULL WHERE id = ?1",
        params![id, total, done],
    )?;
    emit_status(core, id);
    Ok(())
}

fn save_progress_if_due(core: &Core, id: i64, done: i64, last_save: &mut Instant) {
    if last_save.elapsed() >= Duration::from_secs(3) {
        *last_save = Instant::now();
        let _ = core.db.conn().map(|c| {
            c.execute(
                "UPDATE downloads SET done_bytes = ?2 WHERE id = ?1",
                params![id, done],
            )
        });
    }
}

/// Finish buffered writes when a network pause drops the body read.
async fn next_download_chunk<T>(
    network: &mut crate::network_gate::Lease<'_>,
    read: impl std::future::Future<Output = T>,
    out: &mut (impl tokio::io::AsyncWrite + Unpin),
) -> Result<T> {
    match network.run(read).await {
        Ok(result) => Ok(result),
        Err(paused) => {
            out.flush().await?;
            Err(paused.into())
        }
    }
}

/// Resumes don't need another plaintext password store. The existing post
/// cache (including its earlier revisions and stored linked copies) has the
/// same supplied candidates used when the attachment was first listed.
fn protected_mega_passwords(core: &Core, job: &Job) -> Result<Vec<String>> {
    let site = SiteId::parse(&job.site)?;
    let group = core.creator_group(site, &job.service, &job.creator_id)?;
    let conn = core.db.conn()?;
    let mut passwords = Vec::new();
    for (candidate_site, creator_id) in group {
        let Some(p) = Core::cached_post_on(
            &conn,
            candidate_site,
            &job.service,
            &creator_id,
            &job.post_id,
        )?
        else {
            continue;
        };
        let names = p.files.iter().map(|f| f.name.clone()).collect::<Vec<_>>();
        for password in crate::passwords::find(p.html.as_deref(), &p.text, &names)
            .into_iter()
            .chain(p.passwords)
            .chain(p.revisions.into_iter().flat_map(|r| r.passwords))
        {
            if !passwords.contains(&password) {
                passwords.push(password);
            }
        }
    }
    Ok(passwords)
}

/// Filen URLs on queued files contain identity only. Pull the original
/// share key from the local listing cache, not from an exported job URL.
async fn run_filen(core: &Core, job: &Job, cancel: &AtomicBool, network: &mut crate::network_gate::Lease<'_>) -> Result<CompletedTransfer> {
    let (prefix, child) = crate::filen::selection(&job.url)
        .ok_or_else(|| Error::other("invalid Filen file selection"))?;
    let original: String = core.db.conn()?.query_row(
        "SELECT link FROM external_links WHERE link >= ?1 AND link < ?2
         AND instr(files, ?3) > 0 ORDER BY fetched_at DESC LIMIT 1",
        params![prefix, format!("{prefix}g"), job.url],
        |row| row.get(0),
    ).optional()?.ok_or_else(|| Error::other("Open the post again to refresh the Filen listing"))?;
    let client = crate::filen::client(&core.http)?;
    let file = network.run(crate::filen::selected(&client, &original, child)).await??;
    let total = i64::try_from(file.size()).map_err(|_| Error::other("Filen file too large"))?;
    let part = job.part();
    // Retries within this run only reuse verified bytes. Restart after a
    // cancellation/app exit rather than trusting an unauthenticated part.
    let mut out = tokio::fs::File::create(&part).await?;
    record_stream_start(core, job.id, Some(total), 0)?;
    let (mut done, mut last_done) = (0i64, 0i64);
    let (mut emitted, mut saved) = (Instant::now(), Instant::now());
    for index in 0..file.chunks() {
        let bytes = next_download_chunk(network, file.chunk_retry(&client, index, cancel), &mut out).await??;
        core.throttle.take(bytes.len()).await;
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::other("cancelled"));
        }
        out.write_all(&bytes).await?;
        done += bytes.len() as i64;
        if emitted.elapsed() >= Duration::from_millis(500) || done == total {
            let speed = (done - last_done) as f64 / emitted.elapsed().as_secs_f64().max(0.001);
            emitted = Instant::now();
            last_done = done;
            let _ = core.app.emit("download-progress", Progress {
                id: job.id, done_bytes: done, total_bytes: Some(total), speed,
            });
        }
        save_progress_if_due(core, job.id, done, &mut saved);
    }
    out.flush().await?;
    drop(out);
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::other("cancelled"));
    }
    completed_external(&part).await
}

/// A file on an external host (MEGA, Google Drive, ...): ask the host for a
/// fresh direct link, then stream it like any other file, resuming where the
/// .part file ends. MEGA data is decrypted on the way in.
async fn run_external(core: &Core, job: &Job, cancel: &AtomicBool, network: &mut crate::network_gate::Lease<'_>) -> Result<CompletedTransfer> {
    let part = job.part();
    // Downloaded by the user in the link's Gofile window: already here.
    if let Some(staged) = crate::gofile_browser::staged_for(core, &job.url) {
        crate::gofile_browser::move_staged(&staged, &part).await?;
        crate::gofile_browser::taken(core, &job.url);
        return completed_external(&part).await;
    }
    let protected = crate::external::mega_is_protected(&job.url);
    let passwords = if protected { protected_mega_passwords(core, job)? } else { Vec::new() };
    let resolve = || crate::external::source_with_passwords(&core.http, &job.url, &passwords);
    let mut src = network.run(resolve()).await??;
    let mut stalls: u32 = 0;
    let mut refreshed = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::other("cancelled"));
        }
        let start = tokio::fs::metadata(&part)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        if src.size.is_some_and(|s| s > 0 && start >= s) {
            return completed_external(&part).await;
        }
        let resp = match network.run(src.request(&core.http, start).send()).await?
            .map_err(|e| if protected { e.without_url() } else { e }) {
            Ok(r) => r,
            Err(e) if stalls < RECONNECTS => {
                stalls += 1;
                log::info!("download {}: {e}; retrying", job.id);
                tokio::time::sleep(Duration::from_secs(2 * stalls as u64)).await;
                continue;
            }
            Err(e) => {
                return Err(Error::Unreachable(format!(
                    "the file host isn't reachable ({e})."
                )))
            }
        };
        let status = resp.status();
        if let Some(e) = limit_error(&resp, host_label(&job.url)) {
            return Err(e);
        }
        if status.as_u16() == 416 && start > 0 {
            if src.size == Some(start) {
                return completed_external(&part).await;
            }
            let _ = tokio::fs::remove_file(&part).await;
            continue;
        }
        if !status.is_success() {
            // Links from these hosts expire: get a fresh one once.
            if !refreshed {
                refreshed = true;
                src = network.run(resolve()).await??;
                continue;
            }
            return Err(match status.as_u16() {
                404 => Error::NotFound,
                s => Error::Api {
                    site: host_of(&src.url).into(),
                    status: s,
                    message: status.to_string(),
                },
            });
        }
        if resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.starts_with("text/html"))
        {
            return Err(Error::other("the host showed a web page instead of the file (not shared publicly, removed, or over its download limit)"));
        }
        // MEGA puts the range in the URL and answers 200; others answer 206.
        let start = if src.mega.is_some() || status.as_u16() == 206 {
            start
        } else {
            0
        };
        let total = src
            .size
            .map(|s| s as i64)
            .or_else(|| resp.content_length().map(|l| (l + start) as i64));
        record_stream_start(core, job.id, total, start as i64)?;
        let mut decrypt = src.mega.as_ref().map(|k| k.at(start));
        let mut stream = resp.bytes_stream();
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(start > 0)
            .truncate(start == 0)
            .open(&part)
            .await?;
        let mut out = tokio::io::BufWriter::with_capacity(1 << 20, file);
        let mut done = start as i64;
        let mut dropped: Option<String> = None;
        let (mut last_emit, mut last_save) = (Instant::now(), Instant::now());
        let mut window = (Instant::now(), done);
        while dropped.is_none() {
            let Some(chunk) = next_download_chunk(network, stream.next(), &mut out).await? else {
                break;
            };
            if cancel.load(Ordering::Relaxed) {
                out.flush().await?;
                return Err(Error::other("cancelled"));
            }
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => {
                    dropped = Some(if protected { e.without_url() } else { e }.to_string());
                    break;
                }
            };
            core.throttle.take(chunk.len()).await;
            match decrypt.as_mut() {
                Some(d) => {
                    let mut buf = chunk.to_vec();
                    crate::external::decrypt(d, &mut buf);
                    out.write_all(&buf).await?;
                }
                None => out.write_all(&chunk).await?,
            }
            done += chunk.len() as i64;
            if last_emit.elapsed() >= Duration::from_millis(500) {
                let secs = window.0.elapsed().as_secs_f64().max(0.001);
                let speed = (done - window.1) as f64 / secs;
                window = (Instant::now(), done);
                last_emit = Instant::now();
                let _ = core.app.emit(
                    "download-progress",
                    Progress {
                        id: job.id,
                        done_bytes: done,
                        total_bytes: total,
                        speed,
                    },
                );
            }
            save_progress_if_due(core, job.id, done, &mut last_save);
        }
        out.flush().await?;
        drop(out);
        if dropped.is_none() && total.is_some_and(|t| done < t) {
            dropped = Some(format!(
                "connection closed early ({done} of {} bytes)",
                total.unwrap_or(0)
            ));
        }
        let Some(reason) = dropped else {
            return completed_external(&part).await;
        };
        stalls = if done as u64 > start { 0 } else { stalls + 1 };
        log::info!(
            "download {}: {reason}; resuming at {done} bytes (try {stalls})",
            job.id
        );
        if stalls >= RECONNECTS {
            return Err(Error::Unreachable(format!(
                "connection keeps dropping ({reason})."
            )));
        }
        tokio::time::sleep(Duration::from_secs(1 + stalls as u64)).await;
    }
}

pub(crate) fn sha256_of(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// A file's (SHA-256, MD5).
pub(crate) fn hashes_of(path: &Path) -> std::io::Result<(String, String)> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Hashes::default();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = std::io::Read::read(&mut f, &mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finish())
}

/// Check actual bytes before reusing a file with an advertised checksum.
pub(crate) fn verify_existing(path: &Path, sha: Option<&str>, md5: Option<&str>) -> bool {
    (sha.is_none() && md5.is_none()) || matching_hashes(path, sha, md5).is_some()
}

fn matching_hashes(path: &Path, sha: Option<&str>, md5: Option<&str>) -> Option<(String, String)> {
    let actual = hashes_of(path).ok()?;
    (sha.is_none_or(|h| h.eq_ignore_ascii_case(&actual.0))
        && md5.is_none_or(|h| h.eq_ignore_ascii_case(&actual.1)))
        .then_some(actual)
}

fn remember_checked_copy(core: &Core, job: &Job, sha: &str, md5: &str, checked_sha: bool, stage: &str) -> Result<()> {
    let conn = core.db.conn()?;
    conn.execute(
        "UPDATE downloads SET sha256 = ?2, md5 = ?3 WHERE id = ?1",
        params![job.id, sha, md5],
    )?;
    let checked_md5 = job.md5.is_some();
    log_verified_checksum(job.id, stage, checked_sha, checked_md5);
    save_hash_check(&conn, job.id, sha, checked_sha, checked_md5);
    Ok(())
}

pub(crate) fn verified_sibling(conn: &rusqlite::Connection, path: &Path) -> Result<PathBuf> {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut taken = conn.prepare_cached(
        "SELECT 1 FROM downloads WHERE dest = ?1 COLLATE NOCASE
         UNION ALL SELECT 1 FROM library_files WHERE dest = ?1 COLLATE NOCASE LIMIT 1",
    )?;
    for n in 1..=100 {
        let label = if n == 1 { "verified".to_string() } else { format!("verified {n}") };
        let sibling = path.with_file_name(format!("{stem} [{label}]{ext}"));
        match std::fs::symlink_metadata(&sibling) {
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if !taken.exists([sibling.to_string_lossy()])? {
            return Ok(sibling);
        }
    }
    Err(Error::other("No free filename for the verified copy"))
}

/// Queue the exact file behind an affected post. No other attachment or
/// previous copy is touched; the normal worker checks the saved SHA-256.
pub(crate) fn queue_verified_repair(core: &Core, library_id: i64, expected_sha: &str, scanned_path: &Path) -> Result<bool> {
    if expected_sha.len() != 64 || !expected_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(false);
    }
    let mut conn = core.db.conn()?;
    let tx = conn.write_transaction()?;
    let Some((site, service, creator, post, url, old)) = tx.query_row(
        "SELECT site, service, creator_id, post_id, url, dest FROM library_files
         WHERE id = ?1 AND sha256 = ?2 COLLATE NOCASE AND missing_at IS NULL
           AND dest <> '' AND (extracted_to IS NULL OR dest <> extracted_to)",
        params![library_id, expected_sha],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
            r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?)),
    ).optional()? else { return Ok(false) };
    if Path::new(&old) != scanned_path
        || !url::Url::parse(&url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
    {
        return Ok(false);
    }
    if tx.prepare_cached(
        "SELECT 1 FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4
           AND url = ?5 AND status IN ('queued', 'active', 'paused') LIMIT 1",
    )?.exists(params![site, service, creator, post, url])? {
        return Ok(false);
    }
    let dest = verified_sibling(&tx, scanned_path)?;
    let now = now();
    let found: Option<i64> = tx.query_row(
        "SELECT id FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 AND url = ?5
           AND status IN ('done', 'failed') ORDER BY id DESC LIMIT 1",
        params![site, service, creator, post, url], |r| r.get(0),
    ).optional()?;
    if let Some(id) = found {
        // A paused worker can still be winding down after its queue row changed.
        if core.active.lock().contains_key(&id) { return Ok(false); }
        tx.execute(
            "UPDATE downloads SET dest = ?2, sha256 = ?3, md5 = NULL, total_bytes = NULL, status = 'queued',
             preserve_existing = 1, via = NULL, fallbacks = NULL, done_bytes = 0, attempts = 0, next_attempt_at = 0,
             error = NULL, updated_at = ?4 WHERE id = ?1",
            params![id, dest.to_string_lossy(), expected_sha, now],
        )?;
    } else {
        tx.execute(
            "INSERT INTO downloads (site, service, creator_id, creator_name, post_id, url, dest, name, sha256,
                status, preserve_existing, created_at, updated_at, quality, original_url, revision, uploaded)
             SELECT site, service, creator_id, creator_id, post_id, url, ?2, name, ?3,
                'queued', 1, ?4, ?4, quality, original_url, revision, uploaded
             FROM library_files WHERE id = ?1",
            params![library_id, dest.to_string_lossy(), expected_sha, now],
        )?;
    }
    tx.commit()?;
    core.dl_wake.notify_one();
    let _ = core.app.emit("downloads-changed", ());
    Ok(true)
}

async fn promote_verified(part: &Path, dest: &Path, preserve_existing: bool) -> Result<()> {
    if !preserve_existing {
        return Ok(tokio::fs::rename(part, dest).await?);
    }
    let (part, dest) = (part.to_path_buf(), dest.to_path_buf());
    tokio::task::spawn_blocking(move || {
        match tempfile::TempPath::try_from_path(part)?.persist_noclobber(dest) {
            Ok(()) => Ok(()),
            Err(e) => {
                let error = e.error;
                let _ = e.path.keep();
                Err(error)
            }
        }
    }).await.map_err(|e| Error::other(e.to_string()))??;
    Ok(())
}

struct CompletedTransfer {
    part: PathBuf,
    hashes: (String, String),
}

async fn completed_external(part: &Path) -> Result<CompletedTransfer> {
    let staged = part.to_path_buf();
    let hashes = tokio::task::spawn_blocking(move || hashes_of(&staged))
        .await.map_err(|e| Error::other(e.to_string()))??;
    Ok(CompletedTransfer { part: part.to_path_buf(), hashes })
}

async fn finalize(core: &Arc<Core>, job: &mut Job, completed: CompletedTransfer) -> Result<Option<PathBuf>> {
    let CompletedTransfer { part, hashes: (sha, md5) } = completed;
    if crate::boorus::is_sankaku_banner(&md5) {
        let _ = tokio::fs::remove_file(&part).await;
        let label = crate::boorus::Booru::from_source(&job.source()).map_or("The site", |b| b.label());
        return Err(Error::SourceLimit {
            wait: None,
            message: format!("{label} sent its banner picture instead of the file (asked too often)"),
        });
    }
    if let Err(e) = check_hashes(job, &sha, &md5, "download stream") {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e);
    }
    if let Some(blocked) = core.blocked_download(Some(&sha), Some(&md5), &job.name,
        (&job.site, &job.service, &job.creator_id)) {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(Error::Blocked(blocked));
    }
    note_booru_md5(core, job, &md5);
    if let Some((b, id)) = crate::boorus::parse_queue_post_id(&job.post_id) {
        let _ = core.db.conn()?.execute(
            "UPDATE booru_posts SET sha256 = ?3, md5 = COALESCE(md5, ?4) WHERE booru = ?1 AND post_id = ?2",
            params![b.key(), id, sha, md5],
        );
    }
    {
        let conn = core.db.conn()?;
        conn.execute("UPDATE downloads SET sha256=?2, md5=?3 WHERE id=?1", params![job.id, sha, md5])?;
        save_job_hash_check(&conn, job, &sha, &md5);
    }
    // Multipart/archive operations and verified repair deliberately retain
    // their own named destination. General exact matches share the first
    // verified reachable path, irrespective of mirror/Booru arrival order.
    let share = !job.extract_after && !crate::extract::is_archive(&job.dest) && !job.preserve_existing;
    let root = core.download_root();
    let quality_choice = {
        let conn = core.db.conn()?;
        !crate::boorus::is_booru_post(&job.post_id)
            && replaceable_mirror_destination(&conn, job, &root)?
    };
    if quality_choice {
        let (path, expected) = (job.dest.clone(), sha.clone());
        if tokio::task::spawn_blocking(move || sha256_of(&path).is_ok_and(|h| h == expected))
            .await.unwrap_or(false) {
            return Err(Error::Duplicate(job.dest.to_string_lossy().into_owned()));
        }
        let mut conn = core.db.conn()?;
        let tx = conn.write_transaction()?;
        if replaceable_mirror_destination(&tx, job, &root)?
            && std::fs::metadata(&job.dest)?.len() >= std::fs::metadata(&part)?.len() {
            return Err(Error::Smaller(job.dest.to_string_lossy().into_owned()));
        }
    }
    let mut link_source = None;
    if !job.preserve_existing {
        let owner = Arc::clone(core);
        let (s,m) = (sha.clone(),md5.clone());
        let found = tokio::task::spawn_blocking(move ||
            verified_library_copy(&owner,Some(&s),Some(&m),None)
        ).await.map_err(|e|Error::other(e.to_string()))??;
        if let Some((existing,_,_)) = found {
            if share { return Err(Error::Duplicate(existing)); }
            link_source = Some(PathBuf::from(existing));
        } else {
            // Members of already extracted archives have their own
            // pathname/lifecycle. A hard link keeps those independent.
            let owner = Arc::clone(core);
            let expected = sha.clone();
            link_source = tokio::task::spawn_blocking(move ||
                crate::archives::verified_member_copy(&owner,&expected,None)
            ).await.map_err(|e|Error::other(e.to_string()))??;
        }
    }
    let mut dest = if crate::boorus::is_booru_post(&job.post_id) {
        let ext = job.dest.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_else(|| "bin".into());
        crate::boorus::booru_file_path(&core.download_root().to_string_lossy(), &sha, &ext)
    } else { job.dest.clone() };
    if quality_choice && dest == job.dest {
        let mut conn = core.db.conn()?;
        let tx = conn.write_transaction()?;
        if replaceable_mirror_destination(&tx, job, &root)? {
            if std::fs::metadata(&job.dest)?.len() >= std::fs::metadata(&part)?.len() {
                return Err(Error::Smaller(job.dest.to_string_lossy().into_owned()));
            }
            // Only this existing same-post mirror row is replaced. The DB
            // write lock prevents a second reference attaching mid-replace.
            std::fs::rename(&part, &dest)?;
            tx.execute("DELETE FROM library_files WHERE dest=?1 AND site<>?2", params![dest.to_string_lossy(),job.site])?;
            tx.commit()?;
            return Ok(None);
        }
    }
    if std::fs::symlink_metadata(&dest).is_ok() {
        let (path, expected, root) = (dest.clone(), sha.clone(), core.download_root());
        if share && tokio::task::spawn_blocking(move || managed_file(&root, &path)
            && sha256_of(&path).is_ok_and(|h| h == expected)).await.unwrap_or(false) {
            return Err(Error::Duplicate(dest.to_string_lossy().into_owned()));
        }
        let conn = core.db.conn()?;
        dest = verified_sibling(&conn, &dest)?;
        // A different file unexpectedly occupying the intended destination
        // must survive all later quality cleanup.
        job.preserve_existing = true;
        conn.execute("UPDATE downloads SET preserve_existing=1 WHERE id=?1", [job.id])?;
    }
    {
        let conn = core.db.conn()?;
        let reserved: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM downloads WHERE dest=?1 AND id<>?2 AND status<>'done')",
            params![dest.to_string_lossy(),job.id], |r| r.get(0),
        )?;
        if reserved { dest = verified_sibling(&conn, &dest)?; }
    }
    if let Some(dir) = dest.parent() { tokio::fs::create_dir_all(dir).await?; }
    let linked = if let Some(source) = link_source {
        let (destination,expected,root) = (dest.clone(),sha.clone(),core.download_root());
        tokio::task::spawn_blocking(move || {
            let within = root.canonicalize().ok().zip(destination.parent().and_then(|p|p.canonicalize().ok()))
                .is_some_and(|(root,parent)|parent.starts_with(root));
            if !within || !managed_file(&root,&source) || std::fs::hard_link(&source,&destination).is_err() {
                return false;
            }
            if sha256_of(&destination).is_ok_and(|h|h==expected) { return true; }
            // A candidate changed before it was linked; discard only the
            // newly-created pathname, leaving the source and transfer alone.
            let _ = std::fs::remove_file(&destination);
            false
        }).await.map_err(|e| Error::other(e.to_string()))?
    } else { false };
    if !linked { promote_verified(&part,&dest,true).await?; }
    let conn = core.db.conn()?;
    let dest_s = dest.to_string_lossy().into_owned();
    if crate::boorus::is_booru_post(&job.post_id) {
        conn.execute("DELETE FROM downloads WHERE dest=?1 AND id<>?2 AND status='done'", params![dest_s, job.id])?;
    }
    conn.execute("UPDATE downloads SET dest=?2 WHERE id=?1", params![job.id, dest_s])?;
    job.dest = dest;
    Ok(linked.then_some(part))
}

/// The file against the hashes its site or host gave, if any.
///
/// A booru's MD5 isn't always the file's: some take it from the thumbnail's
/// path and the site uses another hash, and files get changed on the way
/// (re-encoded, a CDN). So a booru file that doesn't match is tried once
/// more, then kept with its real hashes (`note_booru_md5` marks the listed
/// MD5 as wrong). Another booru's copy (load sharing) that doesn't match
/// isn't the file wanted: it fails, and the file comes from its own booru.
/// A SHA-256 must always match.
fn check_hashes(job: &Job, sha: &str, md5: &str, stage: &str) -> Result<()> {
    if let Some(expected) = &job.sha256 {
        if !expected.eq_ignore_ascii_case(sha) {
            return Err(Error::other(format!("checksum mismatch (expected {expected}, got {sha})")));
        }
    }
    if let Some(expected) = &job.md5 {
        if !expected.eq_ignore_ascii_case(md5) {
            let booru = crate::boorus::is_booru_post(&job.post_id) || on_booru(&job.url);
            if !booru || job.via.is_some() || job.attempts == 0 {
                return Err(Error::other(format!("checksum mismatch (expected MD5 {expected}, got {md5})")));
            }
            log::warn!(
                "download {}: the booru's MD5 {expected} isn't the file's ({md5}) on a second try; kept with its own hashes",
                job.id
            );
        }
    }
    let (checked_sha, checked_md5) = matched_job_hashes(job, sha, md5);
    log_verified_checksum(job.id, stage, checked_sha, checked_md5);
    Ok(())
}

fn matched_job_hashes(job: &Job, sha: &str, md5: &str) -> (bool, bool) {
    (
        job.sha256.as_deref().is_some_and(|expected| expected.eq_ignore_ascii_case(sha)),
        job.md5.as_deref().is_some_and(|expected| expected.eq_ignore_ascii_case(md5)),
    )
}

fn save_job_hash_check(conn: &rusqlite::Connection, job: &Job, sha: &str, md5: &str) {
    let (checked_sha, checked_md5) = matched_job_hashes(job, sha, md5);
    save_hash_check(conn, job.id, sha, checked_sha, checked_md5);
}

fn save_hash_check(conn: &rusqlite::Connection, id: i64, sha: &str, checked_sha: bool, checked_md5: bool) {
    if !checked_sha && !checked_md5 {
        return;
    }
    let at = now();
    if let Err(e) = conn.execute(
        "INSERT INTO download_hash_checks (sha256, sha_verified_at, md5_verified_at)
         VALUES (unhex(?1), ?2, ?3)
         ON CONFLICT(sha256) DO UPDATE SET
           sha_verified_at = COALESCE(excluded.sha_verified_at, sha_verified_at),
           md5_verified_at = COALESCE(excluded.md5_verified_at, md5_verified_at)",
        params![sha, checked_sha.then_some(at), checked_md5.then_some(at)],
    ) {
        log::warn!("download {id}: could not save hash verification: {e}");
    }
}

fn log_verified_checksum(id: i64, stage: &str, sha: bool, md5: bool) {
    let verified = match (sha, md5) {
        (true, true) => "SHA-256 and MD5",
        (true, false) => "SHA-256",
        (false, true) => "MD5",
        (false, false) => return,
    };
    log::info!("download {id}: {stage} verified against expected {verified}");
}

/// Note whether a booru's listed MD5 was the file's. A copy from another
/// booru that wasn't (load sharing) marks that booru's post, so it isn't
/// used for this again.
fn note_booru_md5(core: &Core, job: &Job, md5: &str) {
    let Some(listed) = &job.md5 else { return };
    let ok = listed.eq_ignore_ascii_case(md5);
    let Ok(conn) = core.db.conn() else { return };
    if let Some((b, id)) = crate::boorus::parse_queue_post_id(&job.post_id) {
        if job.via.is_none() {
            let _ = conn.execute(
                "UPDATE booru_posts SET md5_ok = ?3 WHERE booru = ?1 AND post_id = ?2",
                params![b.key(), id, ok],
            );
        }
    }
}

/// A copy from another booru whose file wasn't the MD5 it listed.
fn mark_bad_copy(core: &Core, job: &Job) {
    if job.via.is_some() && on_booru(&job.url) {
        if let Ok(conn) = core.db.conn() {
            let _ = conn.execute(
                "UPDATE booru_posts SET md5_ok = 0 WHERE file_url = ?1 OR rowid IN (
                    SELECT rowid FROM booru_posts_read WHERE md5 = ?2 AND file_url = ?1
                )",
                params![job.url, job.md5],
            );
        }
    }
}

// ---- queue management used by commands -----------------------------------------

const ROW_COLS: &str = "d.id, d.site, d.service, d.creator_id, d.creator_name, d.post_id, d.post_title, d.url, COALESCE((SELECT l.dest FROM library_files l WHERE l.site=d.site AND l.service=d.service AND l.creator_id=d.creator_id AND l.post_id=d.post_id AND l.url=d.url), d.dest), d.name,
                        d.total_bytes, d.done_bytes, d.status, d.error, d.attempts, d.created_at, d.updated_at,
                        (SELECT l.id FROM library_files l WHERE l.site=d.site AND l.service=d.service AND l.creator_id=d.creator_id AND l.post_id=d.post_id AND l.url=d.url), d.quality, d.via";

pub fn list(
    core: &Core,
    status: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<Vec<DownloadRow>> {
    let conn = core.db.conn()?;
    // A filtered list (especially Home's tiny active list) can use the status
    // index. An OR with the unfiltered case makes SQLite scan all downloads.
    let filter = if status.is_some() { "WHERE d.status = ?1" } else { "" };
    let order = match status {
        Some("done") | Some("failed") => "d.updated_at DESC",
        Some(_) => "d.priority DESC, d.id",
        None => "CASE d.status WHEN 'active' THEN 0 WHEN 'queued' THEN 1 WHEN 'paused' THEN 2 ELSE 3 END, d.priority DESC, d.id",
    };
    let sql = format!(
        "SELECT {ROW_COLS} FROM downloads d {filter} ORDER BY {order} LIMIT ?2 OFFSET ?3"
    );
    let mut st = conn.prepare(&sql)?;
    let rows = st.query_map(params![status, limit, offset], |r| {
        Ok(DownloadRow {
            id: r.get(0)?,
            site: r.get(1)?,
            service: r.get(2)?,
            creator_id: r.get(3)?,
            creator_name: r.get(4)?,
            post_id: r.get(5)?,
            post_title: r.get(6)?,
            url: r.get(7)?,
            dest: r.get(8)?,
            name: r.get(9)?,
            total_bytes: r.get(10)?,
            done_bytes: r.get(11)?,
            status: r.get(12)?,
            error: r.get(13)?,
            attempts: r.get(14)?,
            created_at: r.get(15)?,
            updated_at: r.get(16)?,
            library_id: r.get(17)?,
            quality: r.get(18)?,
            via: r.get(19)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

pub fn summary(core: &Core) -> Result<QueueSummary> {
    let conn = core.db.conn()?;
    let mut s = QueueSummary::default();
    let mut st =
        conn.prepare("SELECT status, COUNT(*), SUM(done_bytes) FROM downloads GROUP BY status")?;
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<i64>>(2)?,
        ))
    })?;
    for row in rows {
        let (status, n, bytes) = row?;
        match status.as_str() {
            "queued" => s.queued = n,
            "active" => s.active = n,
            "paused" => s.paused = n,
            "done" => {
                s.done = n;
                s.bytes_done = bytes.unwrap_or(0);
            }
            "failed" => s.failed = n,
            _ => {}
        }
    }
    Ok(s)
}

// Keep the pause menu and scoped clear operation on the same source key.
// Active rows may be downloading another site's copy; other rows use the
// queued URL's provider (including external hosts and boorus).
const QUEUE_SOURCE_SQL: &str = "CASE WHEN status = 'active' AND via IS NOT NULL THEN via ELSE dl_source(url, site) END";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueSource {
    pub key: String,
    pub label: String,
    pub paused: bool,
    pub work: i64,
    pub total: i64,
}

pub fn queue_sources(core: &Core) -> Result<Vec<QueueSource>> {
    let paused = core.paused_download_sources.lock().clone();
    let mut sources: Vec<QueueSource> = Vec::new();
    let conn = core.db.conn()?;
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {QUEUE_SOURCE_SQL} AS source, SUM(status IN ('active','queued','paused')), COUNT(*)
         FROM downloads GROUP BY source"
    ))?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))? {
        let (key, work, total) = row?;
        sources.push(QueueSource { label: crate::sources::label(&key), paused: paused.contains(&key), key, work, total });
    }
    // A paused source must remain resumable even if its queue is empty.
    for key in paused {
        if !sources.iter().any(|s| s.key == key) {
            sources.push(QueueSource { label: crate::sources::label(&key), key, paused: true, work: 0, total: 0 });
        }
    }
    sources.sort_unstable_by(|a, b| a.label.cmp(&b.label).then_with(|| a.key.cmp(&b.key)));
    Ok(sources)
}

pub fn set_source_paused(core: &Core, source: String, pause: bool) -> Result<()> {
    if !crate::sources::all().iter().any(|s| s.key == source) {
        return Err(Error::other("Unknown download source"));
    }
    {
        let mut paused = core.paused_download_sources.lock();
        if pause {
            paused.insert(source);
        } else {
            paused.remove(&source);
        }
    }
    core.dl_wake.notify_one();
    let _ = core.app.emit("downloads-changed", ());
    Ok(())
}

fn cancel_active(core: &Core, id: i64) {
    if let Some(flag) = core.active.lock().get(&id) {
        flag.store(true, Ordering::Relaxed);
    }
}

pub fn pause(core: &Core, id: i64) -> Result<()> {
    // Serialize with fill_slots' claim and worker registration.
    let dispatch = core.paused_download_sources.lock();
    core.db.conn()?.execute(
        "UPDATE downloads SET status = 'paused', updated_at = ?2 WHERE id = ?1 AND status IN ('queued', 'active')",
        params![id, now()],
    )?;
    cancel_active(core, id);
    drop(dispatch);
    emit_status(core, id);
    Ok(())
}

pub fn resume(core: &Core, id: i64) -> Result<()> {
    let dispatch = core.paused_download_sources.lock();
    core.db.conn()?.execute(
        "UPDATE downloads SET status = 'queued', next_attempt_at = 0, attempts = CASE WHEN status = 'failed' THEN 0 ELSE attempts END,
           updated_at = ?2 WHERE id = ?1 AND status IN ('paused', 'failed')",
        params![id, now()],
    )?;
    drop(dispatch);
    core.dl_wake.notify_one();
    emit_status(core, id);
    Ok(())
}

pub fn retry_failed(core: &Core) -> Result<usize> {
    let n = core.db.conn()?.execute(
        "UPDATE downloads SET status = 'queued', attempts = 0, next_attempt_at = 0, updated_at = ?1 WHERE status = 'failed'",
        [now()],
    )?;
    core.dl_wake.notify_one();
    Ok(n)
}

pub fn remove(core: &Core, id: i64, delete_file: bool) -> Result<()> {
    cancel_active(core, id);
    let mut conn = core.db.conn()?;
    let tx = conn.write_transaction()?;
    let dest: Option<(String, bool, Option<String>)> = tx
        .query_row("SELECT d.dest, a.download_id IS NOT NULL, a.staging
                     FROM downloads d LEFT JOIN archive_download_requests a ON a.download_id = d.id
                     WHERE d.id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    remember_dismissed_booru(&tx, "id = ?1", [id])?;
    tx.execute("DELETE FROM downloads WHERE id = ?1", [id])?;
    tx.commit()?;
    if let Some((dest, extract_after, stage)) = dest {
        let dest = PathBuf::from(dest);
        if extract_after {
            if let Some(stage) = stage { clear_archive_stage(Path::new(&stage)); }
        } else {
            let _ = std::fs::remove_file(part_path(&dest));
        }
        if delete_file && !extract_after && !core.db.conn()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM library_files WHERE dest=?1)", [dest.to_string_lossy()], |r| r.get::<_,bool>(0),
        )? {
            let _ = std::fs::remove_file(&dest);
        }
    }
    emit_status(core, id);
    Ok(())
}

pub fn clear_finished(core: &Core) -> Result<usize> {
    Ok(core
        .db
        .conn()?
        .execute("DELETE FROM downloads WHERE status = 'done'", [])?)
}

pub fn clear_failed(core: &Core) -> Result<usize> {
    clear_where(core, "status = 'failed'", None)
}

/// Empty the whole list, or one download source. Running downloads in
/// the selected scope are stopped; finished files on disk are never touched.
pub fn clear_all(core: &Core, source: Option<&str>) -> Result<usize> {
    if source.is_some_and(|key| !crate::sources::all().iter().any(|s| s.key == key)) {
        return Err(Error::other("Unknown download source"));
    }
    clear_where(core, "1 = 1", source)
}

fn remember_dismissed_booru(
    conn: &rusqlite::Connection,
    condition: &str,
    params: impl rusqlite::Params,
) -> Result<()> {
    // The condition is a fixed clause chosen by remove/clear, never user input.
    conn.execute(&format!(
        "INSERT OR IGNORE INTO booru_follow_dismissed (queue_post_id)
         SELECT post_id FROM downloads WHERE ({condition}) AND status != 'done' AND post_id GLOB 'booru-*'"
    ), params)?;
    Ok(())
}

fn clear_where(core: &Core, cond: &str, source: Option<&str>) -> Result<usize> {
    // Serialize selection, deletion and cancellation with worker claims.
    // Only unfinished rows in the selected scope have partial files to clean.
    let dispatch = core.paused_download_sources.lock();
    let mut conn = core.db.conn()?;
    let tx = conn.write_transaction()?;
    let cond = format!("({cond}) AND (?1 IS NULL OR ({QUEUE_SOURCE_SQL}) = ?1)");
    let parts: Vec<(i64, String, bool, Option<String>)> = tx.prepare(&format!(
        "SELECT d.id, d.dest, a.download_id IS NOT NULL, a.staging
           FROM downloads d LEFT JOIN archive_download_requests a ON a.download_id = d.id
          WHERE ({cond}) AND d.status != 'done'"
    ))?.query_map([source], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<_, _>>()?;
    remember_dismissed_booru(&tx, &cond, [source])?;
    let n = tx.execute(&format!("DELETE FROM downloads WHERE {cond}"), [source])?;
    tx.commit()?;
    for (id, dest, extract_after, stage) in parts {
        cancel_active(core, id);
        if extract_after {
            if let Some(stage) = stage { clear_archive_stage(Path::new(&stage)); }
        } else {
            let _ = std::fs::remove_file(part_path(Path::new(&dest)));
        }
    }
    drop(dispatch);
    let _ = core.app.emit("downloads-changed", ());
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::{host_of, sha256_of};
    use sha2::{Digest, Sha256};

    #[test]
    fn banner_cleanup_uses_hash_indexes_and_preserves_unrelated_rows() {
        use super::*;
        use crate::boorus::{SANKAKU_BANNER_MD5 as B, SANKAKU_BANNER_SHA256 as S};
        let tmp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&tmp.path().join("test.db")).unwrap();
        let http = Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let core = Core::new(app.handle().clone(), db, http, crate::settings::Settings::default(), crate::storage::Dirs::for_test(tmp.path()));
        let c = core.db.conn().unwrap();
        let mixed = |h: &str| format!("{}{}", h[..12].to_ascii_uppercase(), &h[12..]);
        for (id, md5, sha) in [
            ("1", B.to_string(), S.to_string()),
            ("2", mixed(B), mixed(S)),
            ("3", format!("{}8", &B[..31]), format!("{}7", &S[..63])),
        ] {
            c.execute("INSERT INTO booru_posts(booru,post_id,md5,sha256,url,fetched_at,md5_ok) VALUES ('sankaku',?1,?2,?3,'fixture',1,1)",
                      params![id,md5,sha]).unwrap();
        }
        for (column, hash, prefix) in [("md5", B, &B[..3]), ("sha256", S, &S[..10])] {
            let sql = format!("EXPLAIN QUERY PLAN UPDATE booru_posts SET {column}=NULL WHERE {column} GLOB ?1 AND {column}=?2 COLLATE NOCASE");
            let details = c.prepare(&sql).unwrap().query_map(params![format!("{prefix}*"), hash], |r| r.get::<_,String>(3)).unwrap()
                .collect::<rusqlite::Result<Vec<_>>>().unwrap();
            assert!(details.iter().any(|d| d.contains("SEARCH booru_posts USING ") && d.contains(&format!("INDEX booru_posts_{column}"))), "{details:?}");
        }
        drop(c);
        assert_eq!(clear_sankaku_banners(&core).unwrap(), 0);
        let c = core.db.conn().unwrap();
        assert_eq!(c.query_row("SELECT COUNT(*) FROM booru_posts WHERE md5 IS NULL AND sha256 IS NULL AND md5_ok IS NULL", [], |r| r.get::<_,i64>(0)).unwrap(), 2);
        assert_eq!(c.query_row("SELECT COUNT(*) FROM booru_posts WHERE post_id='3' AND md5 IS NOT NULL AND sha256 IS NOT NULL AND md5_ok=1", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn full_booru_can_hand_off_without_bypassing_holds_or_limits() {
        use super::*;
        let tmp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&tmp.path().join("test.db")).unwrap();
        let http = Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let mut settings = crate::settings::Settings::default();
        settings.max_concurrent_downloads = 2;
        settings.share_download_load = true;
        settings.boorus.sites.entry("safebooruorg".into()).or_default().enabled = true;
        let core = Core::new(app.handle().clone(), db, http, settings, crate::storage::Dirs::for_test(tmp.path()));
        let conn = core.db.conn().unwrap();
        const OWN: &str = "booru-danbooru";
        const ALT: &str = "booru-safebooruorg";
        const URL: &str = "https://cdn.donmai.us/original/synthetic.jpg";
        const COPY: &str = "https://safebooru.org/images/synthetic.jpg";
        const MD5: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mega = format!("https://mega.nz/file/abcdefgh#{}", "a".repeat(43));
        assert_eq!(crate::sources::source_of(URL, "cumst"), OWN);
        assert_eq!(crate::sources::source_of(COPY, "cumst"), ALT);
        assert_eq!(crate::sources::source_of(&mega, "cumst"), "mega");
        conn.execute("INSERT INTO downloads(id,site,service,creator_id,creator_name,post_id,url,dest,name,created_at,updated_at,md5) VALUES(1,'cumst','onlyfans','fixture','fixture','fixture',?1,'synthetic.jpg','synthetic.jpg',0,0,?2)", params![URL, MD5]).unwrap();
        core.site_slots.lock().insert(OWN.into(), (2, Instant::now()));
        let full = vec![OWN.to_string()];
        let empty = HashSet::new();
        assert!(claim_next(&core, &[], &[], &empty, &full).unwrap().is_none());
        conn.execute("INSERT INTO booru_posts(booru,post_id,md5,url,file_url,fetched_at,md5_ok) VALUES('safebooruorg','1',?1,'https://safebooru.org/index.php',?2,0,0)", params![MD5, COPY]).unwrap();
        assert!(claim_next(&core, &[], &[], &empty, &full).unwrap().is_none());
        conn.execute("UPDATE booru_posts SET md5_ok=1 WHERE booru='safebooruorg'", []).unwrap();
        let paused = HashSet::from([OWN.to_string()]);
        assert!(claim_next(&core, &[], &[OWN.into()], &paused, &full).unwrap().is_none());
        assert!(claim_next(&core, &[], &[ALT.into()], &empty, &full).unwrap().is_none());
        core.site_slots.lock().insert(ALT.into(), (2, Instant::now()));
        assert!(claim_next(&core, &[], &[], &empty, &full).unwrap().is_none());
        core.site_slots.lock().remove(ALT);
        conn.execute_batch("INSERT INTO creator_links VALUES('cumst','onlyfans','fixture','coomer','fixture',0); INSERT INTO file_mirrors VALUES('name:synthetic.jpg','coomer','onlyfans','fixture','fixture','https://coomer.st/data/synthetic.jpg',0);").unwrap();
        assert!(claim_next(&core, &[], &[OWN.into()], &empty, &full).unwrap().is_none());
        conn.execute("INSERT INTO downloads(id,site,service,creator_id,creator_name,post_id,url,dest,name,created_at,updated_at,md5,status) VALUES(2,'cumst','onlyfans','fixture','fixture','other',?1,'other.jpg','other.jpg',0,0,?2,'active')", params![COPY, MD5]).unwrap();
        assert!(claim_next(&core, &[], &[], &empty, &full).unwrap().is_none());
        conn.execute("DELETE FROM downloads WHERE id=2", []).unwrap();
        let job = claim_next(&core, &[], &[], &empty, &full).unwrap().unwrap();
        assert_eq!(job.via.as_deref(), Some(ALT));
        assert_eq!(job.url, COPY);
        assert_eq!(job.source(), ALT);
        conn.execute("UPDATE downloads SET status='queued', url=?1, md5=NULL WHERE id=1", [&mega]).unwrap();
        let job = claim_next(&core, &["cumst"], &[], &empty, &full).unwrap().unwrap();
        assert!(job.via.is_none());
        assert_eq!(job.source(), "mega");
    }

    #[test]
    fn remember_only_explicitly_removed_unfinished_booru_jobs() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE downloads(id INTEGER PRIMARY KEY, post_id TEXT, status TEXT);
             CREATE TABLE booru_follow_dismissed(queue_post_id TEXT PRIMARY KEY);
             INSERT INTO downloads VALUES(1,'booru-sankaku-a','queued'),(2,'booru-sankaku-b','done'),
                 (3,'regular-creator','failed'),(4,'booru-idolcomplex-c','failed');"
        ).unwrap();
        super::remember_dismissed_booru(&conn, "id = ?1", [1]).unwrap();
        super::remember_dismissed_booru(&conn, "status = 'failed'", []).unwrap();
        super::remember_dismissed_booru(&conn, "1 = 1", []).unwrap();
        let ids: Vec<String> = conn.prepare("SELECT queue_post_id FROM booru_follow_dismissed ORDER BY 1")
            .unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(ids, ["booru-idolcomplex-c", "booru-sankaku-a"]);
    }

    #[test]
    fn sha256_handles_multiple_reads_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        for bytes in [vec![], vec![0xDC; (1 << 20) + 19]] {
            std::fs::write(&path, &bytes).unwrap();
            assert_eq!(sha256_of(&path).unwrap(), hex::encode(Sha256::digest(&bytes)));
        }
        let error = sha256_of(&dir.path().join("missing")).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn hosts() {
        assert_eq!(
            host_of("https://n2.kemono.cr/data/a/b.png?f=x"),
            "n2.kemono.cr"
        );
    }
}

/// Offline test: a local server that drops the connection every ~700 KB.
/// The worker must reconnect with Range and finish with a valid checksum,
/// without bouncing the item back to the queue.
#[cfg(test)]
mod flaky_server_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::{MediaFile, MediaKind, Post, SiteId};

    const CUT_EVERY: usize = 700 * 1024;

    async fn flaky_server(data: Arc<Vec<u8>>, hits: Arc<AtomicUsize>, cut_every: usize) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let data = data.clone();
                hits.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                    let start = req
                        .lines()
                        .find_map(|l| l.strip_prefix("range: bytes="))
                        .and_then(|r| {
                            r.trim_end_matches('-')
                                .trim()
                                .split('-')
                                .next()?
                                .parse::<usize>()
                                .ok()
                        })
                        .unwrap_or(0);
                    let body = &data[start..];
                    let head = if start > 0 {
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                            body.len(), start, data.len() - 1, data.len()
                        )
                    } else {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                    };
                    let _ = sock.write_all(head.as_bytes()).await;
                    // Send at most `cut_every` bytes, then drop the connection.
                    let _ = sock.write_all(&body[..body.len().min(cut_every)]).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        port
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_served_empty_fails_without_an_outage() {
        let data: Arc<Vec<u8>> =
            Arc::new((0..3_000_000u32).map(|i| (i * 31 % 251) as u8).collect());
        let sha = hex::encode(Sha256::digest(&data[..]));
        let hits = Arc::new(AtomicUsize::new(0));
        // The server announces the file but never sends a byte (cum.st files
        // stored empty).
        let port = flaky_server(data.clone(), hits.clone(), 0).await;

        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into(),
            write_metadata: false,
            ..Default::default()
        };
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        crate::download::spawn_supervisor(core.clone());

        let post = Post {
            site: SiteId::Cumst,
            service: "onlyfans".into(),
            creator_id: "c1".into(),
            creator_name: Some("Tester".into()),
            id: "p1".into(),
            title: "Flaky".into(),
            text: String::new(),
            html: None,
            published: 0,
            added: 0,
            edited: None,
            files: vec![MediaFile {
                preview_only: false,
                alternates: vec![],
                url: format!("http://127.0.0.1:{port}/file.bin"),
                name: "file.bin".into(),
                kind: MediaKind::Other,
                thumb_url: None,
                thumbhash: None,
                sha256: Some(sha),
                md5: None,
                uploaded: None,
                size: Some(data.len() as i64),
                width: None,
                height: None,
                duration_ms: None,
            }],
            tags: vec![],
            is_detail: true,
            prev_id: None,
            next_id: None,
            cover_url: None,
            unlisted_files: 0,
            links: vec![],
            passwords: Vec::new(),
            skipped: Vec::new(),
            versions: Vec::new(),
            auto_tags: None,
            embed: None,
            revisions: Vec::new(),
            preview: None,
        };
        assert_eq!(core.enqueue_post(&post, "Tester", 0).unwrap(), 1);

        let t = Instant::now();
        loop {
            let row = &crate::download::list(&core, None, 1, 0).unwrap()[0];
            if row.status == "failed" {
                let err = row.error.clone().unwrap_or_default();
                assert!(err.contains("broken"), "{err}");
                break;
            }
            assert_ne!(row.status, "done", "{row:?}");
            assert!(t.elapsed() < Duration::from_secs(60), "{row:?}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // Given up after a few answers, not retried as an outage.
        assert!(hits.load(Ordering::SeqCst) <= 4, "{} requests", hits.load(Ordering::SeqCst));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resumes_after_dropped_connections() {
        let data: Arc<Vec<u8>> =
            Arc::new((0..3_000_000u32).map(|i| (i * 31 % 251) as u8).collect());
        let sha = hex::encode(Sha256::digest(&data[..]));
        let hits = Arc::new(AtomicUsize::new(0));
        let port = flaky_server(data.clone(), hits.clone(), CUT_EVERY).await;

        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into(),
            write_metadata: false,
            ..Default::default()
        };
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        crate::download::spawn_supervisor(core.clone());

        let post = Post {
            site: SiteId::Cumst,
            service: "onlyfans".into(),
            creator_id: "c1".into(),
            creator_name: Some("Tester".into()),
            id: "p1".into(),
            title: "Flaky".into(),
            text: String::new(),
            html: None,
            published: 0,
            added: 0,
            edited: None,
            files: vec![MediaFile {
                preview_only: false,
                alternates: vec![],
                url: format!("http://127.0.0.1:{port}/file.bin"),
                name: "file.bin".into(),
                kind: MediaKind::Other,
                thumb_url: None,
                thumbhash: None,
                sha256: Some(sha),
                md5: None,
                uploaded: None,
                size: Some(data.len() as i64),
                width: None,
                height: None,
                duration_ms: None,
            }],
            tags: vec![],
            is_detail: true,
            prev_id: None,
            next_id: None,
            cover_url: None,
            unlisted_files: 0,
            links: vec![],
            passwords: Vec::new(),
            skipped: Vec::new(),
            versions: Vec::new(),
            auto_tags: None,
            embed: None,
            revisions: Vec::new(),
            preview: None,
        };
        assert_eq!(core.enqueue_post(&post, "Tester", 0).unwrap(), 1);

        let t = Instant::now();
        loop {
            let row = &crate::download::list(&core, None, 1, 0).unwrap()[0];
            if row.status == "done" {
                assert_eq!(
                    row.attempts, 0,
                    "should resume within one attempt, not requeue"
                );
                assert!(
                    row.error.is_none(),
                    "error should be cleared: {:?}",
                    row.error
                );
                assert_eq!(std::fs::read(&row.dest).unwrap(), *data);
                break;
            }
            assert_ne!(row.status, "failed", "{row:?}");
            assert!(t.elapsed() < Duration::from_secs(60), "{row:?}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // 3,000,000 bytes / 700 KB per connection = 5 connections.
        assert_eq!(hits.load(Ordering::SeqCst), 5);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn keeps_to_the_speed_limit() {
        let data: Arc<Vec<u8>> =
            Arc::new((0..3_000_000u32).map(|i| (i * 31 % 251) as u8).collect());
        let sha = hex::encode(Sha256::digest(&data[..]));
        let hits = Arc::new(AtomicUsize::new(0));
        let port = flaky_server(data.clone(), hits.clone(), usize::MAX).await;

        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into(),
            write_metadata: false,
            speed_limit: 1.0,
            speed_limit_unit: "MB/s".into(),
            ..Default::default()
        };
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        crate::download::spawn_supervisor(core.clone());

        let post = Post {
            site: SiteId::Cumst,
            service: "onlyfans".into(),
            creator_id: "c1".into(),
            creator_name: Some("Tester".into()),
            id: "p1".into(),
            title: "Flaky".into(),
            text: String::new(),
            html: None,
            published: 0,
            added: 0,
            edited: None,
            files: vec![MediaFile {
                preview_only: false,
                alternates: vec![],
                url: format!("http://127.0.0.1:{port}/file.bin"),
                name: "file.bin".into(),
                kind: MediaKind::Other,
                thumb_url: None,
                thumbhash: None,
                sha256: Some(sha),
                md5: None,
                uploaded: None,
                size: Some(data.len() as i64),
                width: None,
                height: None,
                duration_ms: None,
            }],
            tags: vec![],
            is_detail: true,
            prev_id: None,
            next_id: None,
            cover_url: None,
            unlisted_files: 0,
            links: vec![],
            passwords: Vec::new(),
            skipped: Vec::new(),
            versions: Vec::new(),
            auto_tags: None,
            embed: None,
            revisions: Vec::new(),
            preview: None,
        };
        assert_eq!(core.enqueue_post(&post, "Tester", 0).unwrap(), 1);

        let t = Instant::now();
        let mut raised = false;
        loop {
            let row = &crate::download::list(&core, None, 1, 0).unwrap()[0];
            if row.status == "done" {
                assert_eq!(
                    row.attempts, 0,
                    "should resume within one attempt, not requeue"
                );
                assert!(
                    row.error.is_none(),
                    "error should be cleared: {:?}",
                    row.error
                );
                assert_eq!(std::fs::read(&row.dest).unwrap(), *data);
                // 1 MB/s for the first second, then 4 MB/s for the rest
                // (about 2 MB): roughly 1.5 s, and certainly not instant.
                let secs = t.elapsed().as_secs_f64();
                assert!((1.2..2.5).contains(&secs), "took {secs}s");
                break;
            }
            assert_ne!(row.status, "failed", "{row:?}");
            // A running download follows a new limit.
            if !raised && t.elapsed() >= Duration::from_secs(1) {
                assert_eq!(row.status, "active", "too fast for a 1 MB/s limit");
                raised = true;
                let mut s = core.settings();
                s.speed_limit = 4.0;
                core.update_settings(s).unwrap();
            }
            assert!(t.elapsed() < Duration::from_secs(60), "{row:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// Offline test: what's downloaded is remembered across queue clears and
/// sessions; complete vs partial posts; partial posts re-queue only what's missing.
#[cfg(test)]
mod library_tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::{MediaFile, MediaKind, Post, SiteId};

    /// 200 KB for any path, except paths containing "missing" (404); paths
    /// containing "slow" take a moment, so downloads overlap.
    async fn server() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    if req.lines().next().unwrap_or("").contains("missing") {
                        let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        return;
                    }
                    if req.lines().next().unwrap_or("").contains("slow") {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    // Ordinary library/deletion fixtures represent distinct
                    // attachments. Explicit dedup fixtures retain equal bytes.
                    let path = req.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("");
                    let b = match path {
                        "/a1" => 44,
                        "/a2" => 45,
                        "/b1" => 46,
                        "/different-content" => 43,
                        _ => 42,
                    };
                    let body = vec![b; 200 * 1024];
                    let _ = sock
                        .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes())
                        .await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });
        port
    }

    fn post(port: u16, id: &str, files: &[&str]) -> Post {
        Post {
            site: SiteId::Cumst,
            service: "onlyfans".into(),
            creator_id: "c1".into(),
            creator_name: Some("Tester".into()),
            id: id.into(),
            title: format!("Post {id}"),
            text: String::new(),
            html: None,
            published: 0,
            added: 0,
            edited: None,
            files: files
                .iter()
                .map(|f| MediaFile {
                    preview_only: false,
                    alternates: vec![],
                    url: format!("http://127.0.0.1:{port}/{f}"),
                    name: format!("{f}.bin"),
                    kind: MediaKind::Other,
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
                .collect(),
            tags: vec![],
            is_detail: true,
            prev_id: None,
            next_id: None,
            cover_url: None,
            unlisted_files: 0,
            links: vec![],
            passwords: Vec::new(),
            skipped: Vec::new(),
            versions: Vec::new(),
            auto_tags: None,
            embed: None,
            revisions: Vec::new(),
            preview: None,
        }
    }

    fn core_for(tmp: &std::path::Path, app: &tauri::App<crate::core::Rt>) -> Arc<Core> {
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into(),
            write_metadata: false,
            ..Default::default()
        };
        let http = Arc::new(Http::new(db.clone()).unwrap());
        Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            settings,
            crate::storage::Dirs::for_test(tmp),
        ))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn exact_downloads_share_first_verified_path_in_both_orders_and_concurrently() {
        use r2d2_sqlite::rusqlite::params;
        use sha2::Digest;
        let port = server().await;
        let root = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        // Test both arrival orders and overlapping unknown-checksum transfers.
        for (case, first, simultaneous) in [("mirror", false, false), ("booru", true, false), ("parallel", false, true)] {
            let tmp = root.path().join(case);
            std::fs::create_dir_all(&tmp).unwrap();
            let core = core_for(&tmp, &app);
            let dir = core.download_root();
            std::fs::create_dir_all(&dir).unwrap();
            let bytes = vec![42u8; 200*1024];
            let expected = hex::encode(sha2::Sha256::digest(&bytes));
            // Candidate metadata is not proof: missing, mismatched and an
            // external path all claim the right hash, but none may be reused.
            let stale = dir.join("stale.bin");
            let missing = dir.join("missing.bin");
            let outside = tmp.join("other.bin");
            std::fs::write(&stale, vec![9u8; bytes.len()]).unwrap();
            std::fs::write(&outside, &bytes).unwrap();
            {
                let conn = core.db.conn().unwrap();
                for (i,p) in [missing,stale.clone(),outside.clone()].iter().enumerate() {
                    conn.execute("INSERT INTO library_files(site,service,creator_id,post_id,url,dest,name,sha256,size,completed_at)
                        VALUES('pawchive','patreon','fixture',?1,?1,?2,'candidate.bin',?3,?4,0)",
                        params![format!("candidate{i}"),p.to_string_lossy(),expected,bytes.len() as i64]).unwrap();
                }
            }
            let enqueue = |booru: bool| {
                let conn = core.db.conn().unwrap();
                let (site,service,postid,name) = if booru {
                    ("kemono","booru","booru-danbooru-555","555.png")
                } else {
                    ("cumst","onlyfans","mirror-post","original.png")
                };
                conn.execute("INSERT INTO downloads(site,service,creator_id,creator_name,post_id,url,dest,name,created_at,updated_at)
                    VALUES(?1,?2,'fixture','Fixture',?3,?4,?5,?6,0,0)",
                    params![site,service,postid,format!("http://127.0.0.1:{port}/slow-{postid}"),dir.join(name).to_string_lossy(),name]).unwrap();
            };
            let wait_done = |n: i64| {
                let core = core.clone();
                async move {
                    let begin = Instant::now();
                    loop {
                        let done: i64 = core.db.conn().unwrap().query_row(
                            "SELECT COUNT(*) FROM library_files WHERE post_id IN ('mirror-post','booru-danbooru-555')",[],|r|r.get(0)).unwrap();
                        if done >= n { break; }
                        super::fill_slots(&core).unwrap();
                        assert!(begin.elapsed()<Duration::from_secs(20),"downloads did not finish");
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }
            };
            enqueue(first);
            if simultaneous { enqueue(!first); }
            super::fill_slots(&core).unwrap();
            if !simultaneous {
                wait_done(1).await;
                enqueue(!first);
                super::fill_slots(&core).unwrap();
            }
            wait_done(2).await;
            let rows: Vec<(i64,String,String,String)> = core.db.conn().unwrap().prepare(
                "SELECT id,dest,name,sha256 FROM library_files WHERE post_id IN ('mirror-post','booru-danbooru-555') ORDER BY id").unwrap()
                .query_map([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap()
                .collect::<r2d2_sqlite::rusqlite::Result<_>>().unwrap();
            assert_eq!(rows[0].1,rows[1].1,"{case}");
            assert_eq!(std::fs::read(&rows[0].1).unwrap(),bytes);
            assert_eq!(rows[0].3,expected);
            assert_eq!(rows[1].3,expected);
            assert_ne!(rows[0].2,rows[1].2);
            assert_ne!(rows[0].1,outside.to_string_lossy());
            assert_ne!(rows[0].1,stale.to_string_lossy());
            let queue = super::list(&core,None,10,0).unwrap();
            assert_eq!(queue.len(),2);
            assert!(queue.iter().all(|r|r.dest==rows[0].1 && r.library_id.is_some()));
            // Equal length is not identity: another real SHA-256 gets a
            // separate file even though a byte-prefix/size heuristic guesses.
            core.db.conn().unwrap().execute("INSERT INTO downloads(site,service,creator_id,creator_name,post_id,url,dest,name,created_at,updated_at)
                VALUES('cumst','onlyfans','fixture','Fixture','different',?1,?2,'different.png',0,0)",
                params![format!("http://127.0.0.1:{port}/different-content"),dir.join("different.png").to_string_lossy()]).unwrap();
            let begin = Instant::now();
            let (variant_path,variant_hash): (String,String) = loop {
                let result = core.db.conn().unwrap().query_row("SELECT dest,sha256 FROM library_files WHERE post_id='different'",[],
                    |r| Ok((r.get(0)?,r.get(1)?)));
                if let Ok(row) = result { break row; }
                super::fill_slots(&core).unwrap();
                assert!(begin.elapsed()<Duration::from_secs(20));
                tokio::time::sleep(Duration::from_millis(25)).await;
            };
            assert_ne!(variant_hash,expected);
            assert_ne!(variant_path,rows[0].1);
            assert_eq!(std::fs::read(&variant_path).unwrap(),vec![43u8;bytes.len()]);
            // Let workers finish before a user removes a completed mapping.
            let t = Instant::now();
            while !core.active.lock().is_empty() {
                assert!(t.elapsed()<Duration::from_secs(10));
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let first_path=rows[0].1.clone();
            core.delete_library_copy(rows[0].0).unwrap();
            assert_eq!(std::fs::read(&first_path).unwrap(),bytes);
            core.delete_library_copy(rows[1].0).unwrap();
            assert!(!std::path::Path::new(&first_path).exists());
            assert_eq!(std::fs::read(outside).unwrap(),bytes);
            assert!(stale.exists());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn download_after_extracted_archive_preserves_independent_member_path() {
        use r2d2_sqlite::rusqlite::params;
        let port=server().await;
        let tmp=tempfile::tempdir().unwrap();
        let app=tauri::test::mock_app();
        let core=core_for(tmp.path(),&app);
        let folder=core.download_root().join("pack");
        std::fs::create_dir_all(&folder).unwrap();
        let member=folder.join("member.png");
        let bytes=vec![42u8;200*1024];
        std::fs::write(&member,&bytes).unwrap();
        let (sha,md5)=super::hashes_of(&member).unwrap();
        let conn=core.db.conn().unwrap();
        const ID: i64 = 996_419;
        conn.execute("INSERT INTO library_files(id,site,service,creator_id,post_id,url,dest,name,completed_at,extracted_to)
            VALUES(?1,'cumst','onlyfans','c1','pack','fixture/archive',?2,'pack.zip',0,?2)",params![ID,folder.to_string_lossy()]).unwrap();
        conn.execute("INSERT INTO archive_files(archive_id,rel_path,size,sha256,md5) VALUES(?1,'member.png',?2,?3,?4)",
            params![ID,bytes.len() as i64,sha,md5]).unwrap();
        drop(conn);
        core.enqueue_post(&post(port,"loose", &["loose-fresh"]),"Tester",0).unwrap();
        super::fill_slots(&core).unwrap();
        let t=Instant::now();
        let (id,dest): (i64,String) = loop {
            if let Ok(row)=core.db.conn().unwrap().query_row("SELECT id,dest FROM library_files WHERE post_id='loose'",[],
                |r|Ok((r.get(0)?,r.get(1)?))) { break row; }
            assert!(t.elapsed()<Duration::from_secs(20),"download did not finish");
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_ne!(dest,member.to_string_lossy());
        assert_eq!(std::fs::read(&dest).unwrap(),bytes);
        #[cfg(unix)] {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(std::fs::metadata(&member).unwrap().ino(),std::fs::metadata(&dest).unwrap().ino());
        }
        while !core.active.lock().is_empty() {
            assert!(t.elapsed()<Duration::from_secs(20));
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        core.delete_library_copy(id).unwrap();
        assert_eq!(std::fs::read(&member).unwrap(),bytes);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn download_hash_verification_survives_reopening_library() {
        let port = server().await;
        let tmp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let core = core_for(tmp.path(), &app);
        let mut hashes = super::Hashes::default();
        hashes.update(&vec![42u8; 200 * 1024]);
        let (sha256, md5) = hashes.finish();
        let mut fixture = post(port, "verified", &["payload"]);
        fixture.files[0].md5 = Some(md5);
        core.enqueue_post(&fixture, "Tester", 0).unwrap();
        super::fill_slots(&core).unwrap();

        let start = Instant::now();
        let lib_id = loop {
            let details = core.file_details(fixture.site, &fixture.service, &fixture.creator_id, &fixture.id).unwrap();
            if let Some(id) = details.first().and_then(|d| d.library.as_ref()).map(|l| l.id) {
                break id;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "download did not finish");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        drop(core);
        let reopened = core_for(tmp.path(), &app);
        let details = reopened.library_file_details(lib_id).unwrap().unwrap().library.unwrap();
        assert_eq!(details.sha256.as_deref(), Some(sha256.as_str()));
        assert!(details.download_md5_verified_at.is_some());
        assert!(details.download_sha_verified_at.is_none(), "computed SHA is not an expected SHA");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pausing_one_queue_does_not_resume_other_holds() {
        use super::{fill_slots, list, queue_sources, set_source_paused};

        let port = server().await;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let core = core_for(&tmp, &app);
        let mut other = post(port, "other", &["other"]);
        other.site = SiteId::Coomer;
        core.enqueue_post(&other, "Tester", 0).unwrap();
        core.enqueue_post(&post(port, "paused", &["paused"]), "Tester", 0).unwrap();

        set_source_paused(&core, "cumst".into(), true).unwrap();
        let sources = queue_sources(&core).unwrap();
        assert!(sources.iter().any(|s| s.key == "cumst" && s.paused));
        assert!(sources.iter().any(|s| s.key == "coomer" && !s.paused));
        fill_slots(&core).unwrap();
        assert_eq!(list(&core, Some("queued"), 10, 0).unwrap()[0].site, "cumst");
        let start = Instant::now();
        while list(&core, Some("done"), 10, 0).unwrap().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        core.holds.hold("cumst", Some(60), "test");
        set_source_paused(&core, "cumst".into(), false).unwrap();
        fill_slots(&core).unwrap();
        assert_eq!(list(&core, Some("queued"), 10, 0).unwrap().len(), 1);
        assert!(core.holds.release("cumst"));

        core.settings.write().paused = true;
        fill_slots(&core).unwrap();
        assert_eq!(list(&core, Some("queued"), 10, 0).unwrap().len(), 1);
        core.settings.write().paused = false;
        fill_slots(&core).unwrap();
        assert!(list(&core, Some("queued"), 10, 0).unwrap().is_empty());
        let start = Instant::now();
        while list(&core, Some("done"), 10, 0).unwrap().len() < 2 {
            assert!(start.elapsed() < Duration::from_secs(10));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[test]
    fn clear_one_source_keeps_other_jobs_and_finished_files() {
        use super::{clear_all, part_path, queue_sources, set_source_paused};
        use std::sync::atomic::{AtomicBool, Ordering};
        use r2d2_sqlite::rusqlite::params;

        let temp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let core = core_for(temp.path(), &app);
        let conn = core.db.conn().unwrap();
        let add = |id: i64, site: &str, status: &str, via: Option<&str>, url: &str| {
            let dest = temp.path().join(format!("{id}.bin"));
            conn.execute(
                "INSERT INTO downloads(id,site,service,creator_id,creator_name,post_id,url,dest,name,status,via,created_at,updated_at)
                 VALUES(?1,?2,'patreon','fixture','fixture','fixture',?3,?4,'fixture',?5,?6,0,0)",
                params![id, site, url, dest.to_string_lossy(), status, via],
            ).unwrap();
            std::fs::write(if status == "done" { dest.clone() } else { part_path(&dest) }, b"fixture").unwrap();
            dest
        };
        let active = add(1, "cumst", "active", None, "https://example.invalid/1");
        let other = add(2, "pawchive", "active", None, "https://example.invalid/2");
        let finished = add(3, "cumst", "done", None, "https://example.invalid/3");
        let via = add(4, "pawchive", "active", Some("cumst"), "https://example.invalid/4");
        let failed = add(5, "cumst", "failed", None, "https://example.invalid/5");
        let external = add(6, "cumst", "queued", None, "https://mega.nz/file/abcdefgh#aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let only_done = add(7, "coomer", "done", None, "https://example.invalid/7");
        conn.execute("INSERT INTO library_files(site,service,creator_id,post_id,url,dest,name,completed_at)
                      VALUES('cumst','patreon','fixture','fixture','https://example.invalid/3',?1,'fixture',0)",
                     [finished.to_string_lossy().as_ref()]).unwrap();
        let flags: Vec<_> = [1, 2, 4].into_iter().map(|id| {
            let flag = Arc::new(AtomicBool::new(false));
            core.active.lock().insert(id, flag.clone());
            flag
        }).collect();
        set_source_paused(&core, "kemono".into(), true).unwrap();
        let sources = queue_sources(&core).unwrap();
        assert!(sources.iter().any(|s| s.key == "cumst" && s.total == 4 && s.work == 2));
        assert!(sources.iter().any(|s| s.key == "coomer" && s.total == 1 && s.work == 0));
        assert!(sources.iter().any(|s| s.key == "kemono" && s.paused && s.total == 0));
        assert!(clear_all(&core, Some("unknown")).is_err());
        assert_eq!(clear_all(&core, Some("cumst")).unwrap(), 4);
        assert!(flags[0].load(Ordering::Relaxed) && flags[2].load(Ordering::Relaxed));
        assert!(!flags[1].load(Ordering::Relaxed));
        assert!(!part_path(&active).exists() && !part_path(&via).exists() && !part_path(&failed).exists());
        assert!(part_path(&other).exists() && part_path(&external).exists());
        assert!(finished.exists() && only_done.exists());
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM library_files WHERE dest=?1", [finished.to_string_lossy().as_ref()], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM downloads", [], |r| r.get::<_, i64>(0)).unwrap(), 3);
        assert_eq!(clear_all(&core, Some("coomer")).unwrap(), 1);
        assert!(only_done.exists());
        assert_eq!(clear_all(&core, None).unwrap(), 2);
        assert!(!part_path(&other).exists() && !part_path(&external).exists());
        assert!(finished.exists() && only_done.exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resumed_download_waits_for_its_previous_worker() {
        use super::{fill_slots, list, pause, resume};
        use std::sync::atomic::{AtomicBool, Ordering};

        let port = server().await;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let core = core_for(&tmp, &app);
        core.enqueue_post(&post(port, "resumed", &["resumed"]), "Tester", 0).unwrap();
        let id = list(&core, Some("queued"), 10, 0).unwrap()[0].id;
        core.db.conn().unwrap().execute("UPDATE downloads SET status = 'active' WHERE id = ?1", [id]).unwrap();
        // Model a stalled worker that hasn't yet observed its cancellation.
        let previous = Arc::new(AtomicBool::new(false));
        core.active.lock().insert(id, previous.clone());
        pause(&core, id).unwrap();
        resume(&core, id).unwrap();
        assert!(previous.load(Ordering::Relaxed));
        fill_slots(&core).unwrap();
        assert_eq!(list(&core, Some("queued"), 10, 0).unwrap().len(), 1);
        assert!(Arc::ptr_eq(core.active.lock().get(&id).unwrap(), &previous));

        core.active.lock().remove(&id);
        fill_slots(&core).unwrap();
        let start = Instant::now();
        while list(&core, Some("done"), 10, 0).unwrap().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A site limited to one file at a time with a pause between files never
    /// runs two at once, and spaces them out.
    #[tokio::test(flavor = "multi_thread")]
    async fn per_site_limits_hold() {
        let port = server().await;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let core = core_for(&tmp, &app);
        core.settings.write().site_limits.insert(
            "cumst".into(),
            crate::settings::SiteLimits {
                max_files: 1,
                file_gap_ms: 400,
                api_gap_ms: 350,
            },
        );
        crate::download::spawn_supervisor(core.clone());
        let start = Instant::now();
        assert_eq!(
            core.enqueue_post(&post(port, "L", &["l1", "l2", "l3"]), "Tester", 0)
                .unwrap(),
            3
        );
        core.dl_wake.notify_one();
        let mut most = 0;
        loop {
            most = most.max(core.active.lock().len());
            let s = crate::download::summary(&core).unwrap();
            if s.done == 3 {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "downloads did not finish"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(most <= 1, "ran {most} files at once");
        assert!(
            start.elapsed() >= Duration::from_millis(800),
            "no pause between files: {:?}",
            start.elapsed()
        );
        // Link files: "<post id>" in the post folder, "<creator id>" in the creator folder.
        fn walk(dir: &std::path::Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if let Some(s) = p.file_stem() {
                    out.push(s.to_string_lossy().into_owned());
                }
            }
        }
        let mut stems = Vec::new();
        walk(&tmp.join("dl"), &mut stems);
        assert!(
            stems.iter().any(|s| s == "L"),
            "no post link file: {stems:?}"
        );
        // Named after the creator, not their id.
        assert!(
            stems.iter().any(|s| s == "Tester") && !stems.iter().any(|s| s == "c1"),
            "no creator link file: {stems:?}"
        );
    }

    /// The same post on a second site (linked creator, same post ID, same
    /// file names): files come from both sites at once, each within its own
    /// limit, and are filed under the post's own site.
    #[tokio::test(flavor = "multi_thread")]
    async fn load_is_shared_with_the_same_post_on_another_site() {
        let port = server().await;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let core = core_for(&tmp, &app);
        for site in ["cumst", "coomer"] {
            core.settings.write().site_limits.insert(
                site.into(),
                crate::settings::SiteLimits {
                    max_files: 1,
                    file_gap_ms: 300,
                    api_gap_ms: 350,
                },
            );
        }
        // The creator is "c2" on Coomer; its copy of post S has the same files
        // (and one the cum.st post doesn't list).
        let mut other = post(port, "S", &["slow1", "slow2", "slow3", "slow4", "extra"]);
        other.site = SiteId::Coomer;
        other.creator_id = "c2".into();
        for f in other.files.iter_mut() {
            f.url = f.url.replace("/s", "/coomer-s");
        }
        {
            let conn = core.db.conn().unwrap();
            for (a, a_id, b, b_id) in [
                ("cumst", "c1", "coomer", "c2"),
                ("coomer", "c2", "cumst", "c1"),
            ] {
                conn.execute(
                    "INSERT INTO creator_links (site, service, creator_id, other_site, other_id, checked_at) VALUES (?1, 'onlyfans', ?2, ?3, ?4, 0)",
                    r2d2_sqlite::rusqlite::params![a, a_id, b, b_id],
                )
                .unwrap();
            }
            crate::mirrors::record(&conn, &other).unwrap();
        }
        crate::download::spawn_supervisor(core.clone());
        let start = Instant::now();
        assert_eq!(
            core.enqueue_post(
                &post(port, "S", &["slow1", "slow2", "slow3", "slow4"]),
                "Tester",
                0
            )
            .unwrap(),
            4
        );
        core.dl_wake.notify_one();
        let mut most = 0;
        loop {
            most = most.max(core.active.lock().len());
            if crate::download::summary(&core).unwrap().done == 4 {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "downloads did not finish"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(most, 2, "both sites should download at once");
        let conn = core.db.conn().unwrap();
        let via: Vec<Option<String>> = conn
            .prepare("SELECT via FROM downloads ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert!(
            via.iter().any(|v| v.as_deref() == Some("coomer")),
            "{via:?}"
        );
        assert!(via.iter().any(|v| v.is_none()), "{via:?}");
        // All filed under the cum.st post; the extra file isn't queued. A
        // download is marked done just before it's added to the library, so
        // the last file can still be on its way in.
        let count = || -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM library_files WHERE site = 'cumst' AND post_id = 'S'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let waited = Instant::now();
        while count() < 4 && waited.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Give a stray fifth file the chance to show up before counting.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(count(), 4);
    }

    /// Another site's copy that's gone (404) is forgotten and the file comes
    /// from the post's own site, without counting as a failed attempt.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_missing_copy_falls_back_to_the_own_site() {
        let port = server().await;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let core = core_for(&tmp, &app);
        core.settings.write().site_limits.insert(
            "cumst".into(),
            crate::settings::SiteLimits {
                max_files: 1,
                file_gap_ms: 200,
                api_gap_ms: 350,
            },
        );
        let mut other = post(port, "M", &["m1", "m2", "m3"]);
        other.site = SiteId::Coomer;
        other.creator_id = "c2".into();
        for f in other.files.iter_mut() {
            f.url = f.url.replace("/m", "/missing-m");
        }
        {
            let conn = core.db.conn().unwrap();
            for (a, a_id, b, b_id) in [
                ("cumst", "c1", "coomer", "c2"),
                ("coomer", "c2", "cumst", "c1"),
            ] {
                conn.execute(
                    "INSERT INTO creator_links (site, service, creator_id, other_site, other_id, checked_at) VALUES (?1, 'onlyfans', ?2, ?3, ?4, 0)",
                    r2d2_sqlite::rusqlite::params![a, a_id, b, b_id],
                )
                .unwrap();
            }
            crate::mirrors::record(&conn, &other).unwrap();
        }
        crate::download::spawn_supervisor(core.clone());
        let start = Instant::now();
        core.enqueue_post(&post(port, "M", &["m1", "m2", "m3"]), "Tester", 0)
            .unwrap();
        core.dl_wake.notify_one();
        while crate::download::summary(&core).unwrap().done < 3 {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "downloads did not finish"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let conn = core.db.conn().unwrap();
        let (attempts, via): (i64, i64) = conn
            .query_row("SELECT SUM(attempts), COUNT(via) FROM downloads", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((attempts, via), (0, 0));
        let left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM file_mirrors WHERE site = 'coomer' AND file_key LIKE 'name:%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(left < 3, "dead copies should be forgotten");
    }

    /// Another site's copy of a file in its place: the larger one stays.
    #[tokio::test(flavor = "multi_thread")]
    async fn larger_copy_replaces_another_sites_file() {
        let port = server().await;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let core = core_for(&tmp, &app);
        // The server sends 200 KiB: more than the 10 bytes in place for
        // the first post, less than the 300 KiB for the second.
        for (id, before, kept) in [("S", 10usize, 200 * 1024u64), ("L", 300 * 1024, 300 * 1024)] {
            assert_eq!(core.enqueue_post(&post(port, id, &["f"]), "Tester", 0).unwrap(), 1);
            let conn = core.db.conn().unwrap();
            let dest: String = conn
                .query_row("SELECT dest FROM downloads WHERE post_id = ?1", [id], |r| r.get(0))
                .unwrap();
            std::fs::create_dir_all(std::path::Path::new(&dest).parent().unwrap()).unwrap();
            std::fs::write(&dest, vec![7u8; before]).unwrap();
            conn.execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, sha256, size, completed_at)
                 VALUES ('coomer', 'onlyfans', 'c2', ?1, 'http://other/f', ?2, 'f.bin', NULL, ?3, 0)",
                r2d2_sqlite::rusqlite::params![id, dest, before as i64],
            )
            .unwrap();
            drop(conn);
            if id == "S" {
                crate::download::spawn_supervisor(core.clone());
            }
            core.dl_wake.notify_one();
            let t = Instant::now();
            loop {
                let s = crate::download::summary(&core).unwrap();
                if s.queued + s.active == 0 {
                    break;
                }
                assert!(t.elapsed() < Duration::from_secs(20), "{s:?}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert_eq!(std::fs::metadata(&dest).unwrap().len(), kept, "post {id}");
            let conn = core.db.conn().unwrap();
            let sites: Vec<String> = conn
                .prepare("SELECT site FROM library_files WHERE dest = ?1 ORDER BY site")
                .unwrap()
                .query_map([&dest], |r| r.get(0))
                .unwrap()
                .flatten()
                .collect();
            // Replaced: the other site's record (of the old file) goes.
            // Kept: both sites have the file in place.
            let want: Vec<&str> = if id == "S" { vec!["cumst"] } else { vec!["coomer", "cumst"] };
            assert_eq!(sites, want, "post {id}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn downloaded_site_filter_finds_other_sources_for_the_same_file() {
        use crate::core::LibraryQuery;
        use r2d2_sqlite::rusqlite::params;

        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let core = core_for(&tmp, &app);
        let search = |source: Option<&str>, q: &str, offset: i64| {
            core.library_search(
                &LibraryQuery {
                    site: source.map(|s| format!("booru:{s}")),
                    boorus: "only".into(),
                    q: q.into(),
                    ..Default::default()
                },
                offset,
                1,
            )
            .unwrap()
        };
        let md5 = "a".repeat(32);
        let sha256 = "b".repeat(64);
        {
            let file = tmp.join("cross-source.png");
            std::fs::write(&file, b"synthetic fixture").unwrap();
            core.db.conn().unwrap().execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest,
                                            name, md5, sha256, size, completed_at)
                 VALUES ('cumst', 'onlyfans', 'fixture', 'booru-gelbooru-101',
                         'https://example.invalid/file', ?1, 'cross-source.png', ?2, ?3, 17, 1)",
                params![file.to_string_lossy(), md5, sha256],
            ).unwrap();
        }
        assert_eq!(search(Some("sankaku"), "", 0).total, Some(0));
        {
            let conn = core.db.conn().unwrap();
            for (source, id, m, s, tags) in [
                ("sankaku", "201", Some(md5.as_str()), None, r#"["cross-source-tag"]"#),
                ("sankaku", "202", None, Some(sha256.as_str()), "[]"),
                ("xbooru", "301", None, Some(sha256.as_str()), "[]"),
                ("safebooru", "401", Some("different-file"), None, "[]"),
            ] {
                conn.execute(
                    "INSERT INTO booru_posts
                     (booru, post_id, url, md5, sha256, tags, sources, via_hydrus, fetched_at)
                     VALUES (?1, ?2, 'https://example.invalid/post', ?3, ?4, ?5, '[]', 0, 1)",
                    params![source, id, m, s, tags],
                ).unwrap();
            }
        }
        let choices = core.library_boorus().unwrap();
        for source in ["gelbooru", "sankaku", "xbooru"] {
            assert!(choices.contains(&crate::boorus::Booru::parse(source).unwrap()));
            let page = search(Some(source), "", 0);
            assert_eq!(page.total, Some(1), "{source}");
            assert_eq!(page.items[0].post.id, "booru-gelbooru-101");
            assert!(!page.has_more);
        }
        assert_eq!(search(Some("safebooru"), "", 0).total, Some(0));
        assert_eq!(search(Some("sankaku"), "cross-source-tag", 0).total, Some(1));
        assert!(search(Some("sankaku"), "", 1).items.is_empty());
        assert_eq!(search(None, "", 0).total, Some(1));
        drop(core);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn library_survives_clear_and_restart() {
        let port = server().await;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let a = post(port, "A", &["a1", "a2"]);
        let b = post(port, "B", &["b1", "missing-b2"]);

        // Session 1: download both posts, then clear the whole queue.
        {
            let core = core_for(&tmp, &app);
            crate::download::spawn_supervisor(core.clone());
            assert_eq!(core.enqueue_post(&a, "Tester", 0).unwrap(), 2);
            assert_eq!(core.enqueue_post(&b, "Tester", 0).unwrap(), 2);
            let t = Instant::now();
            loop {
                let s = crate::download::summary(&core).unwrap();
                if s.queued + s.active == 0 {
                    assert_eq!((s.done, s.failed), (3, 1), "{s:?}");
                    break;
                }
                assert!(t.elapsed() < Duration::from_secs(30), "{s:?}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            crate::download::clear_all(&core, None).unwrap();
            assert!(crate::download::list(&core, None, 10, 0)
                .unwrap()
                .is_empty());
        }

        // Session 2: same database, empty queue.
        let core = core_for(&tmp, &app);
        let ids = vec!["A".to_string(), "B".to_string()];
        let states = core
            .post_download_states(SiteId::Cumst, "onlyfans", "c1", &ids)
            .unwrap();
        let st = |id: &str| states.iter().find(|s| s.post_id == id).unwrap().clone();
        assert_eq!(
            (st("A").state, st("A").done, st("A").total),
            ("complete", 2, 2)
        );
        assert_eq!(
            (st("B").state, st("B").done, st("B").total),
            ("partial", 1, 2)
        );

        // The Library page sees everything downloaded, followed or not.
        let lib = core.library_creators(None, "", "recent").unwrap();
        assert_eq!(lib.len(), 1);
        assert_eq!((lib[0].posts, lib[0].files, lib[0].followed), (2, 3, false));
        assert!(lib[0].bytes > 0);
        let search = |q: crate::core::LibraryQuery| core.library_search(&q, 0, 50).unwrap();
        let found = |q: crate::core::LibraryQuery| -> Vec<String> {
            search(q).items.into_iter().map(|p| p.post.id).collect()
        };
        use crate::core::LibraryQuery as Q;
        let posts = search(Q::default());
        assert_eq!(posts.items.len(), 2);
        let states: Vec<_> = posts
            .items
            .iter()
            .map(|p| p.state.as_ref().unwrap().state)
            .collect();
        assert!(
            states.contains(&"complete") && states.contains(&"partial"),
            "{states:?}"
        );
        assert_eq!(
            core.library_creators(None, "nomatch", "recent")
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            found(Q {
                q: "post a".into(),
                ..Default::default()
            }),
            vec!["A"]
        );
        // Filters: state, creators, file count, kinds; order by files.
        assert_eq!(
            found(Q {
                state: "complete".into(),
                ..Default::default()
            }),
            vec!["A"]
        );
        assert_eq!(
            found(Q {
                state: "partial".into(),
                ..Default::default()
            }),
            vec!["B"]
        );
        assert!(found(Q {
            exclude: vec!["cumst:onlyfans:c1".into()],
            ..Default::default()
        })
        .is_empty());
        assert_eq!(
            found(Q {
                include: vec!["cumst:onlyfans:c1".into()],
                ..Default::default()
            })
            .len(),
            2
        );
        assert!(found(Q {
            include: vec!["cumst:onlyfans:other".into()],
            ..Default::default()
        })
        .is_empty());
        assert_eq!(
            found(Q {
                min_files: Some(2),
                ..Default::default()
            }),
            vec!["A"]
        );
        assert_eq!(
            found(Q {
                sort: "files".into(),
                asc: true,
                ..Default::default()
            }),
            vec!["B", "A"]
        );
        assert!(found(Q {
            kinds: vec!["archive".into()],
            ..Default::default()
        })
        .is_empty());

        // "My creators" lists downloaded-but-not-followed creators too.
        let managed = core.managed_creators().unwrap();
        assert_eq!(managed.len(), 1);
        assert!(managed[0].subscription.is_none());
        assert_eq!(
            (
                managed[0].stats.files_on_disk,
                managed[0].stats.complete_posts
            ),
            (3, 1)
        );
        assert_eq!(managed[0].sites.len(), 1);
        // The same creator on Coomer (matched by OnlyFans ID) joins the row,
        // its files counting towards it.
        {
            let extra = tmp.join("coomer-c.bin");
            std::fs::write(&extra, b"12345").unwrap();
            let conn = core.db.conn().unwrap();
            conn.execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, size, completed_at)
                 VALUES ('coomer', 'onlyfans', 'user1', 'C', 'u-c', ?1, 'c.bin', 5, 0)",
                r2d2_sqlite::rusqlite::params![extra.to_string_lossy()],
            )
            .unwrap();
            for (a, a_id, b, b_id) in [
                ("cumst", "c1", "coomer", "user1"),
                ("coomer", "user1", "cumst", "c1"),
            ] {
                conn.execute(
                    "INSERT OR REPLACE INTO creator_links (site, service, creator_id, other_site, other_id, checked_at)
                     VALUES (?1, 'onlyfans', ?2, ?3, ?4, 1)",
                    r2d2_sqlite::rusqlite::params![a, a_id, b, b_id],
                )
                .unwrap();
            }
        }
        let managed = core.managed_creators().unwrap();
        assert_eq!(managed.len(), 1);
        let sites: Vec<_> = managed[0].sites.iter().map(|m| m.site).collect();
        assert_eq!(sites, vec![SiteId::Cumst, SiteId::Coomer]);
        assert_eq!(managed[0].stats.files_on_disk, 4);
        // Creator page "downloaded only": this creator's posts with files on disk.
        let mine = core
            .library_posts_filtered(
                Some(SiteId::Cumst),
                Some(("onlyfans", "c1")),
                "",
                "published",
                0,
                50,
            )
            .unwrap();
        assert_eq!(mine.items.len(), 2);
        let none = core
            .library_posts_filtered(
                Some(SiteId::Cumst),
                Some(("onlyfans", "other")),
                "",
                "published",
                0,
                50,
            )
            .unwrap();
        assert!(none.items.is_empty());

        // Local playback still works for post A.
        let local = core
            .local_files(SiteId::Cumst, "onlyfans", "c1", "A")
            .unwrap();
        assert_eq!(local.len(), 2);
        assert!(crate::media::dest_for_id(&core, local[0].id).is_some());

        // "Download all": complete posts are skipped, partial ones retry only what's missing.
        assert!(core.post_complete(&a).unwrap());
        assert!(!core.post_complete(&b).unwrap());
        assert_eq!(core.enqueue_post(&a, "Tester", 0).unwrap(), 0);
        assert_eq!(core.enqueue_post(&b, "Tester", 0).unwrap(), 1);
        let rows = crate::download::list(&core, None, 10, 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "missing-b2.bin");

        // A file deleted outside the app: the library is trusted (the
        // folder isn't read to show states)...
        std::fs::remove_file(&local[0].dest).unwrap();
        let state_of_a = || {
            let states = core
                .post_download_states(SiteId::Cumst, "onlyfans", "c1", &ids)
                .unwrap();
            let a = states.iter().find(|s| s.post_id == "A").unwrap();
            (a.state, a.done)
        };
        assert_eq!(state_of_a(), ("complete", 2));
        // ...until it's looked for (opened, or the library checked).
        assert!(crate::media::dest_for_id(&core, local[0].id).is_none());
        let states = core
            .post_download_states(SiteId::Cumst, "onlyfans", "c1", &ids)
            .unwrap();
        let a_state = states.iter().find(|s| s.post_id == "A").unwrap();
        assert_eq!((a_state.state, a_state.done), ("partial", 1));
        assert_eq!(core.enqueue_post(&a, "Tester", 0).unwrap(), 1);
    }

    #[tokio::test]
    async fn deleting_a_post_keeps_it_but_not_its_files() {
        let port = server().await;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let core = core_for(&tmp, &app);
        let mut s = core.settings();
        s.write_metadata = true;
        core.update_settings(s).unwrap();
        crate::download::spawn_supervisor(core.clone());
        let a = post(port, "A", &["a1", "a2"]);
        let b = post(port, "B", &["b1"]);
        core.store_posts(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(core.enqueue_post(&a, "Tester", 0).unwrap(), 2);
        assert_eq!(core.enqueue_post(&b, "Tester", 0).unwrap(), 1);
        let t = Instant::now();
        while crate::download::summary(&core).unwrap().done < 3 {
            assert!(t.elapsed() < Duration::from_secs(30));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let local = core.local_files(SiteId::Cumst, "onlyfans", "c1", "A").unwrap();
        let dir = std::path::Path::new(&local[0].dest).parent().unwrap().to_path_buf();
        assert!(dir.join("post.json").is_file());

        let r = core
            .delete_posts_content(SiteId::Cumst, "onlyfans", "c1", &["A".to_string()])
            .unwrap();
        assert_eq!((r.files, r.posts), (2, 1));
        // Files, post.json and the folder are gone; the stored post stays.
        assert!(!dir.exists());
        assert!(core.cached_post(SiteId::Cumst, "onlyfans", "c1", "A").unwrap().is_some());
        assert!(core.local_files(SiteId::Cumst, "onlyfans", "c1", "A").unwrap().is_empty());
        // The other post is untouched.
        assert_eq!(core.local_files(SiteId::Cumst, "onlyfans", "c1", "B").unwrap().len(), 1);
        // Remembered: downloading the post again fetches nothing...
        assert_eq!(core.enqueue_post(&a, "Tester", 0).unwrap(), 0);
        assert_eq!(core.deleted_count(SiteId::Cumst, "onlyfans", "c1").unwrap(), 2);
        // ...until it's allowed again.
        assert_eq!(core.undelete_post(SiteId::Cumst, "onlyfans", "c1", "A").unwrap(), 2);
        assert_eq!(core.enqueue_post(&a, "Tester", 0).unwrap(), 2);

        // Everything of the creator.
        let t = Instant::now();
        while crate::download::summary(&core).unwrap().done < 3 || crate::download::summary(&core).unwrap().queued > 0 {
            assert!(t.elapsed() < Duration::from_secs(30));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let r = core.delete_creator_content(SiteId::Cumst, "onlyfans", "c1").unwrap();
        assert_eq!(r.files, 3);
        assert!(core.library_creators(None, "", "recent").unwrap().is_empty());
    }
}

/// Offline test: original fails -> lower-quality fallback; downloading the
/// post again retries the original and replaces the fallback only once the
/// original has finished.
#[cfg(test)]
mod fallback_tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::{Alternate, MediaFile, MediaKind, Post, SiteId};

    /// "/orig.mp4" is 404 until `orig_ok` is set; anything else serves 50 KB.
    async fn server(orig_ok: Arc<AtomicBool>) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let orig_ok = orig_ok.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let line = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let is_orig = line.contains("/orig.mp4");
                    if is_orig && !orig_ok.load(Ordering::SeqCst) {
                        let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        return;
                    }
                    let body = vec![if is_orig { 1u8 } else { 2u8 }; 50 * 1024];
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });
        port
    }

    async fn settle(core: &Arc<Core>) {
        let t = Instant::now();
        loop {
            let s = crate::download::summary(core).unwrap();
            if s.queued + s.active == 0 {
                return;
            }
            assert!(t.elapsed() < Duration::from_secs(30), "{s:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn lower_quality_fallback_and_upgrade() {
        fallback_and_upgrade(false).await;
        fallback_and_upgrade(true).await;
    }

    async fn fallback_and_upgrade(reuse_original: bool) {
        let orig_ok = Arc::new(AtomicBool::new(false));
        let port = server(orig_ok.clone()).await;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into(),
            write_metadata: false,
            ..Default::default()
        };
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        crate::download::spawn_supervisor(core.clone());

        let post = Post {
            site: SiteId::Cumst,
            service: "onlyfans".into(),
            creator_id: "c1".into(),
            creator_name: None,
            id: "p1".into(),
            title: "Video".into(),
            text: String::new(),
            html: None,
            published: 0,
            added: 0,
            edited: None,
            files: vec![MediaFile {
                preview_only: false,
                alternates: vec![Alternate {
                    url: format!("http://127.0.0.1:{port}/720p.mp4"),
                    label: "720p".into(),
                    size: Some(50 * 1024),
                }],
                url: format!("http://127.0.0.1:{port}/orig.mp4"),
                name: "clip.mp4".into(),
                kind: MediaKind::Video,
                thumb_url: None,
                thumbhash: None,
                sha256: None,
                md5: None,
                uploaded: None,
                size: Some(50 * 1024),
                width: None,
                height: None,
                duration_ms: None,
            }],
            tags: vec![],
            is_detail: true,
            prev_id: None,
            next_id: None,
            cover_url: None,
            unlisted_files: 0,
            links: vec![],
            passwords: Vec::new(),
            skipped: Vec::new(),
            versions: Vec::new(),
            auto_tags: None,
            embed: None,
            revisions: Vec::new(),
            preview: None,
        };
        let ids = vec!["p1".to_string()];
        let state = |core: &Core| {
            core.post_download_states(SiteId::Cumst, "onlyfans", "c1", &ids)
                .unwrap()[0]
                .clone()
        };

        // 1. Original is 404 -> the 720p version is saved, flagged and named as such.
        assert_eq!(core.enqueue_post(&post, "Tester", 0).unwrap(), 1);
        settle(&core).await;
        let rows = crate::download::list(&core, None, 10, 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "done");
        assert_eq!(rows[0].quality.as_deref(), Some("720p"));
        assert!(
            rows[0].dest.ends_with("01 clip [LQ 720p].mp4"),
            "{}",
            rows[0].dest
        );
        let lowq_path = rows[0].dest.clone();
        assert!(std::path::Path::new(&lowq_path).is_file());
        let st = state(&core);
        assert_eq!((st.state, st.done, st.lowq), ("lowq", 1, 1));
        assert!(
            !core.post_complete(&post).unwrap(),
            "a lower-quality copy isn't complete"
        );
        let local = core
            .local_files(SiteId::Cumst, "onlyfans", "c1", "p1")
            .unwrap();
        assert_eq!(
            local[0].original_url.as_deref(),
            Some(post.files[0].url.as_str())
        );

        // 2. Downloading the post again retries the original; while it's still
        //    missing, the lower-quality copy stays.
        assert_eq!(core.enqueue_post(&post, "Tester", 0).unwrap(), 1);
        settle(&core).await;
        assert!(std::path::Path::new(&lowq_path).is_file());
        assert_eq!(state(&core).state, "lowq");
        assert_eq!(core.local_files(SiteId::Cumst, "onlyfans", "c1", "p1").unwrap()[0].dest, lowq_path);

        // 3. Original available: it downloads and replaces the 720p copy,
        // including when the exact original bytes are already in the library.
        let shared = core.download_root().join("already-saved.mp4");
        if reuse_original {
            std::fs::write(&shared, vec![1u8; 50 * 1024]).unwrap();
            let (sha, md5) = super::hashes_of(&shared).unwrap();
            core.db.conn().unwrap().execute(
                "INSERT INTO library_files(site,service,creator_id,post_id,url,dest,name,sha256,md5,size,completed_at)
                 VALUES('cumst','onlyfans','c1','other','fixture/original',?1,'already-saved.mp4',?2,?3,?4,0)",
                r2d2_sqlite::rusqlite::params![shared.to_string_lossy(), sha, md5, 50 * 1024],
            ).unwrap();
        }
        orig_ok.store(true, Ordering::SeqCst);
        assert_eq!(core.enqueue_post(&post, "Tester", 0).unwrap(), 1);
        settle(&core).await;
        let st = state(&core);
        assert_eq!((st.state, st.lowq), ("complete", 0));
        assert!(
            !std::path::Path::new(&lowq_path).exists(),
            "lower-quality copy should be removed"
        );
        let local = core
            .local_files(SiteId::Cumst, "onlyfans", "c1", "p1")
            .unwrap();
        assert_eq!(local.len(), 1);
        assert!(local[0].quality.is_none());
        if reuse_original {
            assert_eq!(local[0].dest, shared.to_string_lossy());
            assert!(shared.is_file());
        }
        assert_eq!(
            std::fs::read(&local[0].dest).unwrap()[0],
            1u8,
            "original bytes"
        );
    }
}
