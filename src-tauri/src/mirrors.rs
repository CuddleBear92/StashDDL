//! Load sharing between sites. The same creator's post on several sites
//! (same platform post ID, linked creators) often has the same files,
//! identified by SHA-256 or, without one, by name (the sites keep the
//! creator's original files; a hash, when known, is still checked after
//! the download). Each such copy is a "mirror": the download queue
//! picks, per file, whichever site has a free slot and the least load, so
//! files come from several sites' servers at once instead of all from one.
//!
//! Only files on the sites' own servers count; a linked file (MEGA, Drive,
//! ...) is the same download whichever post links it, and is matched by its
//! link instead. A post on another site may list fewer files (a lower tier
//! shared there), so mirrors are per file, never per post.
//!
//! Which sites' file servers work right now comes from the site check (the
//! Settings "Check" button, also run by itself for a site that failed) and
//! from downloads themselves.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;
use tauri::Emitter;

use crate::core::Core;
use crate::db::now;
use crate::error::Result;
use crate::sites::{kemono, onlyhaven, Family, Post, SiteId};

/// A post on another site is looked up again after this long.
const RECHECK_AFTER: i64 = 7 * 86400;
/// A site whose file servers failed is checked again after this long.
const RECHECK_BAD_AFTER: i64 = 10 * 60;

/// What's known about a site's file servers.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteHealth {
    pub site: SiteId,
    /// Files download from it.
    pub files_ok: bool,
    pub checked_at: i64,
    /// What the check or download said.
    pub detail: String,
    /// From the site check (else from a download).
    pub checked: bool,
}

#[derive(Default)]
pub struct Mirrors {
    health: Mutex<HashMap<SiteId, SiteHealth>>,
    /// Posts whose files may be on other sites too, to look up.
    wanted: Mutex<VecDeque<(SiteId, String, String, String)>>,
    queued: Mutex<HashSet<String>>,
    checking: Mutex<HashSet<SiteId>>,
}

impl Mirrors {
    pub fn set_health(&self, site: SiteId, ok: bool, detail: String, checked: bool) {
        let mut h = self.health.lock();
        let prev = h.get(&site).map(|x| x.files_ok);
        h.insert(
            site,
            SiteHealth {
                site,
                files_ok: ok,
                checked_at: now(),
                detail,
                checked,
            },
        );
        if prev != Some(ok) {
            log::info!(
                "{} file servers: {}",
                site.label(),
                if ok { "working" } else { "not working" }
            );
        }
    }

    /// Known not to work (unknown counts as working).
    pub fn is_bad(&self, site: SiteId) -> bool {
        self.health.lock().get(&site).is_some_and(|h| !h.files_ok)
    }

    pub fn health(&self) -> Vec<SiteHealth> {
        let mut v: Vec<SiteHealth> = self.health.lock().values().cloned().collect();
        v.sort_by_key(|h| h.site.as_str());
        v
    }

    /// Look this post up on the other sites (once per session; the table
    /// remembers lookups across restarts).
    pub fn want(&self, site: SiteId, service: &str, creator_id: &str, post_id: &str) {
        let key = format!("{}:{service}:{post_id}", site.as_str());
        if self.queued.lock().insert(key) {
            self.wanted.lock().push_back((
                site,
                service.to_string(),
                creator_id.to_string(),
                post_id.to_string(),
            ));
        }
    }
}

/// Keys a file is found by: its SHA-256, and its name.
pub fn keys(sha256: Option<&str>, name: &str) -> Vec<String> {
    let mut k = Vec::new();
    if let Some(h) = sha256.filter(|h| h.len() == 64) {
        k.push(h.to_ascii_lowercase());
    }
    let n = name.trim().to_lowercase();
    if !n.is_empty() {
        k.push(format!("name:{n}"));
    }
    k
}

/// Note where the post's site-hosted files are.
pub fn record(conn: &r2d2_sqlite::rusqlite::Connection, p: &Post) -> Result<()> {
    let mut st = conn.prepare_cached(crate::mirror_store::RECORD)?;
    let own: Vec<_> = p
        .files
        .iter()
        .filter(|f| crate::external::detect(&f.url).is_none())
        .collect();
    for f in &own {
        // A name the post has twice can't tell its files apart.
        let twice = own
            .iter()
            .filter(|g| g.name.eq_ignore_ascii_case(&f.name))
            .count()
            > 1;
        for key in keys(f.sha256.as_deref(), &f.name) {
            if key.starts_with("name:") {
                if p.is_preview_attachment(f) {
                    // A legacy name-only entry may have been stored before this
                    // source exposed its preview flag. Exact hashes still qualify.
                    conn.execute(
                        "DELETE FROM file_mirrors WHERE file_key = ?1 AND site = ?2
                           AND service = ?3 AND creator_id = ?4 AND post_id = ?5",
                        params![key, p.site.as_str(), p.service, p.creator_id, p.id],
                    )?;
                    continue;
                }
                if twice { continue; }
            }
            st.execute(params![
                key,
                p.site.as_str(),
                p.service,
                p.creator_id,
                p.id,
                f.url,
                now()
            ])?;
        }
    }
    Ok(())
}

/// The same file in the same post on the creator's other sites:
/// (site, url), from what's been seen.
pub fn mirrors_of(
    conn: &r2d2_sqlite::rusqlite::Connection,
    site: &str,
    service: &str,
    creator_id: &str,
    post_id: &str,
    sha256: Option<&str>,
    name: &str,
) -> Result<Vec<(SiteId, String)>> {
    let mut st = conn.prepare_cached(crate::mirror_store::LOOKUP)?;
    let mut out: Vec<(SiteId, String)> = Vec::new();
    // A file whose hash is known is only taken from a copy with the same
    // hash: one of the same name may be another (smaller) encoding.
    let mut ks = keys(sha256, name);
    if ks.len() > 1 && sha256.is_some_and(|h| h.len() == 64) {
        ks.truncate(1);
    }
    for key in ks {
        let rows = st
            .query_map(params![site, service, creator_id, post_id, key], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (s, u) in rows {
            if let Ok(s) = SiteId::parse(&s) {
                if !out.iter().any(|(x, _)| *x == s) {
                    out.push((s, u));
                }
            }
        }
    }
    Ok(out)
}

/// A copy that didn't work (removed, or not the same file after all).
pub fn forget(conn: &r2d2_sqlite::rusqlite::Connection, url: &str, site: &str, post_id: &str) {
    let _ = conn.execute(
        crate::mirror_store::FORGET,
        params![url, site, post_id],
    );
}

/// Background work: look queued posts up on the other sites, and check
/// sites whose file servers failed again after a while.
pub fn spawn(core: Arc<Core>) {
    let c = core.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            if c.http.network.is_paused() {
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
            let next = c.mirrors.wanted.lock().pop_front();
            match next {
                Some((site, service, creator_id, post_id)) => {
                    if c.settings().share_download_load {
                        if let Err(e) = find(&c, site, &service, &creator_id, &post_id).await {
                            log::info!("mirrors of post {post_id}: {e}");
                        }
                    }
                }
                None => tokio::time::sleep(Duration::from_secs(3)).await,
            }
        }
    });
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if !core.http.network.is_paused() { recheck_bad_sites(&core).await; }
        }
    });
}

/// Look one post up on the creator's other sites; its files there are
/// recorded as mirrors (when the post is stored).
async fn find(
    core: &Arc<Core>,
    site: SiteId,
    service: &str,
    creator_id: &str,
    post_id: &str,
) -> Result<()> {
    // Only while something of the post still waits in the queue.
    let waiting: i64 = core.db.conn()?.query_row(
        "SELECT COUNT(*) FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4
           AND status = 'queued'",
        params![site.as_str(), service, creator_id, post_id],
        |r| r.get(0),
    )?;
    if waiting == 0 {
        return Ok(());
    }
    let mut found = 0;
    for to in crate::crosssite::sister_sites(site, service) {
        if !core.settings().site_enabled(to) {
            continue;
        }
        let checked: Option<i64> = core
            .db
            .conn()?
            .query_row(
                "SELECT checked_at FROM mirror_checks WHERE site = ?1 AND service = ?2 AND post_id = ?3 AND other_site = ?4",
                params![site.as_str(), service, post_id, to.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        if checked.is_some_and(|at| now() - at < RECHECK_AFTER) {
            continue;
        }
        let Ok(Some(c)) = core.counterpart(site, service, creator_id, to).await else {
            continue;
        };
        let post = match to.family() {
            Family::Kemono => kemono::post(&core.http, to, service, &c.id, post_id).await,
            Family::OnlyHaven => onlyhaven::post(&core.http, to, service, &c.id, post_id).await,
        };
        match post {
            Ok(p) => {
                found += p.files.len();
                core.store_post_data(&p)?;
            }
            Err(crate::error::Error::NotFound) => {}
            Err(e) => {
                log::info!("post {post_id} on {}: {e}", to.label());
                continue; // tried again next time
            }
        }
        core.db.conn()?.execute(
            "INSERT OR REPLACE INTO mirror_checks (site, service, post_id, other_site, checked_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![site.as_str(), service, post_id, to.as_str(), now()],
        )?;
    }
    if found > 0 {
        core.dl_wake.notify_one();
    }
    Ok(())
}

/// Sites whose file servers failed: check them again every so often while
/// downloads wait, so they're used again once they work.
async fn recheck_bad_sites(core: &Arc<Core>) {
    let waiting: i64 = core
        .db
        .conn()
        .ok()
        .and_then(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM downloads WHERE status = 'queued'",
                [],
                |r| r.get(0),
            )
            .ok()
        })
        .unwrap_or(0);
    if waiting == 0 {
        return;
    }
    let due: Vec<SiteId> = core
        .mirrors
        .health()
        .into_iter()
        .filter(|h| !h.files_ok && now() - h.checked_at >= RECHECK_BAD_AFTER)
        .map(|h| h.site)
        .filter(|s| core.settings().site_enabled(*s))
        .collect();
    for site in due {
        if !core.mirrors.checking.lock().insert(site) {
            continue;
        }
        let c = core.clone();
        tauri::async_runtime::spawn(async move {
            let r = crate::health::check_site(&c, site).await;
            c.mirrors.checking.lock().remove(&site);
            log::info!(
                "{}: checked again, {}",
                site.label(),
                if r.ok { "working" } else { "still not working" }
            );
            c.dl_wake.notify_one();
        });
    }
}

impl Core {
    pub fn emit_health(&self) {
        let _ = self.app.emit("site-health", ());
    }
}
