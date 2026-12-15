//! Reads the posts of the user's favorite and followed creators in the
//! background, and of the same creators on the other sites, so every post's
//! text is kept locally (in the database) and the links they post (and the
//! unsupported link hosts among them) are known without opening every post.
//! No files are downloaded.
//!
//! Every post the app stores has its links logged (`store_posts`). Pawchive
//! lists posts with their whole text, so listing a creator is enough there;
//! Kemono and Coomer list posts without their text and cum.st cuts it
//! short, so their posts are fetched one by one, slowly, once each (a
//! post's full version is kept, so this is never repeated).
//!
//! Creators with a version rule that looks in descriptions are read first,
//! and even when the scan is off (the rule needs every post's text).

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};
use crate::sites::SiteId;

/// Pause between two requests of the scan (the sites' own request gaps
/// still apply on top).
const PACE: Duration = Duration::from_secs(4);
/// A creator's post list is read again after this long.
const RELIST_AFTER: i64 = 7 * 86400;
/// Posts fetched from one creator before moving on to the next, so every
/// creator gets its turn.
const BATCH: usize = 25;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanStatus {
    pub running: bool,
    /// Favorite and followed creators.
    pub creators: usize,
    /// Posts still to read in full.
    pub posts_left: usize,
    /// The creator being read now.
    pub current: Option<String>,
    /// Why the scan is waiting, when it is.
    pub waiting: Option<String>,
}

static STATUS: Mutex<Option<ScanStatus>> = Mutex::new(None);
/// Posts that couldn't be fetched this session (removed, ...).
static FAILED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

pub fn status() -> ScanStatus {
    STATUS.lock().clone().unwrap_or_default()
}

fn set_status(f: impl FnOnce(&mut ScanStatus)) {
    let mut s = STATUS.lock();
    f(s.get_or_insert_with(ScanStatus::default));
}

/// Wakes the scan early (a rule that needs posts' text was saved).
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Set by `wake`: the round in progress stops so a new one starts with the
/// creators whose rule needs texts.
static RESTART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn wake() {
    RESTART.store(true, std::sync::atomic::Ordering::Relaxed);
    WAKE.notify_one();
}

fn restart_asked() -> bool {
    RESTART.swap(false, std::sync::atomic::Ordering::Relaxed)
}

/// Whether there's anything to read: the scan is on, or a rule needs texts.
fn active(core: &Core) -> bool {
    core.settings().scan_creator_links || core.text_rule_creators().is_ok_and(|v| !v.is_empty())
}

/// Sites that list posts without their whole text.
fn needs_full_posts(site: SiteId) -> bool {
    !matches!(site, SiteId::Pawchive)
}

pub fn spawn(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        // Let the app start up first.
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            if core.http.network.is_paused() || !active(&core) {
                set_status(|s| *s = ScanStatus::default());
                let _ = tokio::time::timeout(Duration::from_secs(60), WAKE.notified()).await;
                continue;
            }
            let Ok(mut network) = core.http.network.enter() else { continue };
            let result = network.run(round(&core)).await
                .unwrap_or(Err(crate::error::Error::NetworkPaused));
            drop(network);
            let worked = match result {
                Ok(n) => n,
                Err(e) => {
                    log::info!("link scan: {e}");
                    0
                }
            };
            set_status(|s| s.current = None);
            if worked == 0 {
                set_status(|s| s.running = false);
                let _ = tokio::time::timeout(Duration::from_secs(600), WAKE.notified()).await;
            }
        }
    });
}

type Target = (SiteId, String, String);

/// The creators to read: followed first, then site favorites, each followed
/// by the same creator on the other sites (as matched so far), on enabled
/// sites and not blacklisted.
fn targets(core: &Core) -> Result<Vec<Target>> {
    let settings = core.settings();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    // Creators whose version rule reads descriptions: every copy, first.
    for (site, service, id) in core.text_rule_creators()? {
        for (s, cid) in core.creator_group(site, &service, &id)? {
            if settings.site_enabled(s)
                && !core.is_blacklisted(s, &service, &cid)
                && seen.insert((s, service.clone(), cid.clone()))
            {
                out.push((s, service.clone(), cid));
            }
        }
    }
    let conn = core.db.conn()?;
    let mut st = conn.prepare(
        "SELECT site, service, creator_id FROM subscriptions
         UNION ALL SELECT site, service, creator_id FROM site_favorites WHERE kind = 'creator'",
    )?;
    let mut mirrors = conn.prepare_cached(
        "SELECT other_site, other_id FROM creator_links
         WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND other_id IS NOT NULL",
    )?;
    let own: Vec<(String, String, String)> = if settings.scan_creator_links {
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .filter_map(|r| r.ok())
            .collect()
    } else {
        Vec::new()
    };
    for (site, service, id) in own {
        let linked: Vec<(String, String)> = mirrors
            .query_map(params![site, service, id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(|r| r.ok())
            .collect();
        for (s, cid) in std::iter::once((site, id)).chain(linked) {
            let Ok(s) = SiteId::parse(&s) else {
                continue;
            };
            if settings.site_enabled(s)
                && !core.is_blacklisted(s, &service, &cid)
                && seen.insert((s, service.clone(), cid.clone()))
            {
                out.push((s, service.clone(), cid));
            }
        }
    }
    Ok(out)
}

/// The creator's posts not yet read in full, newest first.
fn posts_to_read(
    core: &Core,
    site: SiteId,
    service: &str,
    creator_id: &str,
) -> Result<Vec<String>> {
    if !needs_full_posts(site) {
        return Ok(Vec::new());
    }
    let conn = core.db.conn()?;
    let mut st = conn.prepare_cached(
        "SELECT id FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND has_detail = 0
         ORDER BY published DESC",
    )?;
    let failed = FAILED.lock();
    let ids = st
        .query_map(params![site.as_str(), service, creator_id], |r| {
            r.get::<_, String>(0)
        })?
        .filter_map(|r| r.ok())
        .filter(|id| {
            !failed
                .as_ref()
                .is_some_and(|f| f.contains(&format!("{}:{service}:{id}", site.as_str())))
        })
        .collect();
    Ok(ids)
}

/// One pass over all creators; the number of requests made.
async fn round(core: &Arc<Core>) -> Result<usize> {
    RESTART.store(false, std::sync::atomic::Ordering::Relaxed);
    let targets = targets(core)?;
    let left: usize = targets
        .iter()
        .map(|(s, sv, id)| {
            posts_to_read(core, *s, sv, id)
                .map(|v| v.len())
                .unwrap_or(0)
        })
        .sum();
    set_status(|s| {
        s.running = true;
        s.creators = targets.len();
        s.posts_left = left;
        s.waiting = None;
    });
    let mut worked = 0;
    let mut seen: HashSet<Target> = targets.iter().cloned().collect();
    // Creators whose version rule needs texts are read through, not in batches.
    let urgent: HashSet<Target> = core
        .text_rule_creators()?
        .into_iter()
        .flat_map(|(s, sv, id)| {
            core.creator_group(s, &sv, &id)
                .unwrap_or_default()
                .into_iter()
                .map(move |(s2, id2)| (s2, sv.clone(), id2))
        })
        .collect();
    let mut queue: VecDeque<Target> = targets.into();
    while let Some((site, service, creator_id)) = queue.pop_front() {
        if !active(core) {
            break;
        }
        if restart_asked() {
            return Ok(worked.max(1));
        }
        // The same creator on the other sites (looked up once, misses again
        // after a few days): read right after this one.
        for c in core.counterparts(site, &service, &creator_id).await {
            let t = (c.site, c.service, c.id);
            if !core.is_blacklisted(t.0, &t.1, &t.2) && seen.insert(t.clone()) {
                set_status(|s| s.creators += 1);
                queue.push_front(t);
            }
        }
        let name = core
            .local_creator(site, &service, &creator_id)
            .ok()
            .flatten()
            .map(|c| c.name)
            .unwrap_or_else(|| creator_id.clone());
        set_status(|s| s.current = Some(format!("{name} ({})", site.label())));
        // The post list, when it hasn't been read for a while.
        let listed: Option<i64> = core
            .db
            .conn()?
            .query_row(
                "SELECT listed_at FROM link_scans WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![site.as_str(), service, creator_id],
                |r| r.get(0),
            )
            .optional()?;
        if listed.is_none_or(|at| now() - at >= RELIST_AFTER) {
            worked += 1;
            match core
                .all_creator_posts(site, &service, &creator_id, Some(30 * 86400), |_| {})
                .await
            {
                Ok(_) => {
                    core.db.conn()?.execute(
                        "INSERT OR REPLACE INTO link_scans (site, service, creator_id, listed_at) VALUES (?1, ?2, ?3, ?4)",
                        params![site.as_str(), service, creator_id, now()],
                    )?;
                }
                Err(e) => {
                    if backoff(&e).await {
                        return Ok(worked);
                    }
                    log::info!("link scan: posts of {name}: {e}");
                    continue;
                }
            }
            tokio::time::sleep(PACE).await;
        }
        for post_id in posts_to_read(core, site, &service, &creator_id)?
            .into_iter()
            .take(if urgent.contains(&(site, service.clone(), creator_id.clone())) { usize::MAX } else { BATCH })
        {
            if !active(core) {
                break;
            }
            if RESTART.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            worked += 1;
            match core
                .fetch_post_detail(site, &service, &creator_id, &post_id)
                .await
            {
                Ok(()) => set_status(|s| s.posts_left = s.posts_left.saturating_sub(1)),
                Err(e) => {
                    if backoff(&e).await {
                        return Ok(worked);
                    }
                    FAILED
                        .lock()
                        .get_or_insert_with(HashSet::new)
                        .insert(format!("{}:{service}:{post_id}", site.as_str()));
                    set_status(|s| s.posts_left = s.posts_left.saturating_sub(1));
                }
            }
            tokio::time::sleep(PACE).await;
        }
    }
    Ok(worked)
}

/// A site asking us to slow down: wait a while (true), else false.
async fn backoff(e: &Error) -> bool {
    let limited = matches!(e, Error::SourceLimit { .. })
        || matches!(
            e,
            Error::Api {
                status: 429 | 503,
                ..
            }
        );
    if limited {
        set_status(|s| {
            s.waiting = Some("the site asked to slow down; trying again in 10 minutes".into())
        });
        tokio::time::sleep(Duration::from_secs(600)).await;
        set_status(|s| s.waiting = None);
    }
    limited
}
