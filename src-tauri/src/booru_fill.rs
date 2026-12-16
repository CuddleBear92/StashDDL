//! Fill the booru cache slowly while the boorus are idle (Settings →
//! Boorus, off by default): every post of My creators' booru searches,
//! then each booru's whole gallery, with their MD5s, file links and tags.
//! The cache lets downloads take a file from another booru that has it
//! (by MD5) and the merged lists match files without asking.
//!
//! One page per booru every 10–15 seconds (random), like a person paging
//! through. Boorus cap how deep a search pages by page number (Gelbooru:
//! pid 20000 posts), so on those each page asks for the posts below the
//! lowest post id seen so far ("id:<N"): always the first page of a
//! narrower search, never a deep one. A search listed to its end is
//! checked again after a week from the top, until posts already cached.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::boorus::{search_posts, Booru, Family};
use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};

/// A search listed to its end is checked for new posts after this long.
const RECHECK_SECS: i64 = 7 * 86400;
/// After an error on a booru (rate limit, login, down): wait this long.
const ERROR_WAIT: Duration = Duration::from_secs(10 * 60);

/// 10–15 seconds, varied.
fn page_gap() -> Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    Duration::from_millis(10_000 + (nanos as u64 % 5_000))
}

/// The search for the posts below a post id, for the boorus that page by
/// page number (capped) and whose search can say that. Danbooru and e621
/// page by post id already ("b<id>", no tag used up), rule34.us too, and
/// Sankaku by its keyset cursor: those keep their own cursor.
fn below(b: Booru, search: &str, id: &str) -> Option<String> {
    let s = search.trim();
    let join = |f: String| if s.is_empty() { f } else { format!("{s} {f}") };
    match b.family() {
        Family::Gelbooru | Family::Moebooru => Some(join(format!("id:<{id}"))),
        Family::Shimmie => Some(join(format!("id<{id}"))),
        _ => None,
    }
}

/// Resume from the saved floor, not a page number calculated using a
/// different limit. Existing ID cursors switch sizes on their next request.
fn fill_request(b: Booru, search: &str, cursor: Option<&str>) -> (String, Option<String>) {
    match cursor {
        Some(c) if c.starts_with("id:") => (below(b, search, &c[3..]).unwrap_or_else(|| search.to_string()), None),
        Some(c) => (search.to_string(), Some(c.to_string())),
        None => (search.to_string(), None),
    }
}

fn fill_cursor_advances(previous: Option<&str>, next: Option<&str>) -> bool {
    let id = |c: &str| c.strip_prefix("id:").and_then(|id| id.parse::<i64>().ok());
    match (previous, next) {
        (Some(p), Some(n)) => match (id(p), id(n)) {
            (Some(p), Some(n)) => n < p,
            _ => p != n,
        },
        _ => true,
    }
}

#[cfg(test)]
#[test]
fn cache_checkpoints_survive_page_size_changes() {
    let sakuga = Booru::parse("sakugabooru").unwrap();
    let danbooru = Booru::parse("danbooru").unwrap();
    let paheal = Booru::parse("paheal").unwrap();
    assert_eq!(fill_request(sakuga, "landscape", Some("id:900")), ("landscape id:<900".into(), None));
    assert_eq!(fill_request(danbooru, "", Some("b900")), ("".into(), Some("b900".into())));
    assert_eq!(fill_request(paheal, "", Some("id:900")), ("id<900".into(), None));
    assert!(fill_cursor_advances(Some("id:900"), Some("id:899")));
    assert!(!fill_cursor_advances(Some("id:900"), Some("id:900")));
    assert!(!fill_cursor_advances(Some("id:900"), Some("id:901")));
    assert!(fill_cursor_advances(Some("b900"), None));
}

#[cfg(test)]
#[test]
fn crawl_sites_default_to_all_and_scope_counts_without_erasing_cursors() {
    let danbooru = Booru::parse("danbooru").unwrap();
    let e621 = Booru::parse("e621").unwrap();
    let mut settings: crate::boorus::BooruSettings = serde_json::from_str(
        r#"{"cacheFill":true,"sites":{"danbooru":{"enabled":true},"e621":{"enabled":true}}}"#,
    ).unwrap();
    assert!(settings.cache_fill_sites.is_none());
    assert_eq!(settings.cache_fill_active(), settings.active());
    let original = settings.active();
    settings.cache_fill_sites = Some(vec!["danbooru".into()]);
    assert_eq!(settings.cache_fill_active(), vec![danbooru]);
    assert!(settings.cache_fill_account(danbooru).is_some());
    assert!(settings.cache_fill_account(e621).is_none());
    assert_eq!(settings.active(), original);
    let conn = r2d2_sqlite::rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE booru_fill(booru TEXT, done_at INTEGER, pages INTEGER, cursor TEXT);
        INSERT INTO booru_fill VALUES ('danbooru', 1, 4, NULL), ('e621', NULL, 3, '123');").unwrap();
    assert_eq!(crawl_counts(&conn, &settings.cache_fill_active()).unwrap(), (1, 1, 4));
    let explicit_none: crate::boorus::BooruSettings = serde_json::from_value(
        serde_json::json!({"cacheFill": true, "cacheFillSites": []}),
    ).unwrap();
    assert_eq!(explicit_none.cache_fill_sites, Some(vec![]));
    assert_eq!(crawl_counts(&conn, &explicit_none.cache_fill_active()).unwrap(), (0, 0, 0));
    assert_eq!(crawl_counts(&conn, &[danbooru, e621]).unwrap(), (1, 2, 7));
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FillStatus {
    pub on: bool,
    /// Searches listed to their end, and all known.
    pub done: i64,
    pub searches: i64,
    /// Booru posts in the cache.
    pub posts: i64,
    pub pages: i64,
}

// Only the current creator walk is transient. Completed totals use the same
// persisted membership/index timestamp as an interactive gallery walk.
struct CreatorWalk {
    service: String,
    id: String,
    search: String,
    checked_at: i64,
    cursor: Option<String>,
    pages: i64,
}

fn crawl_counts(
    conn: &r2d2_sqlite::rusqlite::Connection,
    sites: &[Booru],
) -> Result<(i64, i64, i64)> {
    let keys = serde_json::to_string(&sites.iter().map(|b| b.key()).collect::<Vec<_>>())?;
    Ok(conn.query_row(
        "SELECT COUNT(done_at), COUNT(*), COALESCE(SUM(pages), 0)
         FROM booru_fill WHERE booru IN (SELECT value FROM json_each(?1))",
        [keys],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?)
}

impl Core {
    pub fn booru_fill_status(&self) -> Result<FillStatus> {
        let (on, sites) = {
            let settings = self.settings.read();
            (settings.boorus.cache_fill, settings.boorus.cache_fill_active())
        };
        let conn = self.db.conn()?;
        let (done, searches, pages) = crawl_counts(&conn, &sites)?;
        // Posts are the entire local cache, including manual lookups and shared packs.
        let posts = conn.query_row("SELECT COUNT(*) FROM booru_posts", [], |r| r.get(0))?;
        Ok(FillStatus { on, done, searches, posts, pages })
    }

    /// Searches listed to their end, and all known, for the selected crawl sites.
    fn fill_counts(&self) -> Result<(u64, u64)> {
        let sites = self.settings.read().boorus.cache_fill_active();
        let conn = self.db.conn()?;
        let (done, searches, _) = crawl_counts(&conn, &sites)?;
        Ok((done as u64, searches as u64))
    }

    /// The searches to fill on a booru, in order: My creators' searches,
    /// then the whole gallery ("").
    fn fill_searches(&self, b: Booru) -> Result<Vec<String>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT DISTINCT search FROM booru_creators
             WHERE booru = ?1 AND search IS NOT NULL AND search != '' AND COALESCE(count, 1) > 0
             ORDER BY checked_at DESC",
        )?;
        let mut out: Vec<String> = st.query_map([b.key()], |r| r.get(0))?.flatten().collect();
        out.push(String::new());
        Ok(out)
    }

    /// Fill totals the Rule34.xyz API does not give us, within the idle cache's page budget.
    async fn fill_creator_count_step(&self, b: Booru, walk: &mut Option<CreatorWalk>) -> Result<bool> {
        if walk.is_none() {
            *walk = self.db.conn()?.query_row(
                "SELECT c.service, c.creator_id, c.search, c.checked_at FROM booru_creators c
                 WHERE c.booru = ?1 AND c.count IS NULL AND c.indexed_at IS NULL AND COALESCE(c.search, '') <> ''
                   AND (EXISTS (SELECT 1 FROM booru_follows f WHERE f.service = c.service AND f.creator_id = c.creator_id)
                     OR EXISTS (SELECT 1 FROM subscriptions s WHERE s.site IN ('kemono','coomer','cumst','pawchive')
                        AND s.service = c.service AND s.creator_id = c.creator_id AND s.enabled <> 0)
                     OR EXISTS (SELECT 1 FROM library_files l WHERE l.site IN ('kemono','coomer','cumst','pawchive')
                        AND l.service = c.service AND l.creator_id = c.creator_id))
                 ORDER BY c.checked_at DESC, c.service, c.creator_id LIMIT 1",
                [b.key()],
                |r| Ok(CreatorWalk {
                    service: r.get(0)?,
                    id: r.get(1)?,
                    search: r.get(2)?,
                    checked_at: r.get(3)?,
                    cursor: None,
                    pages: 0,
                }),
            ).optional()?;
        }
        let Some(w) = walk.as_mut() else { return Ok(false) };
        let acct = self.settings.read().boorus.cache_fill_account(b);
        let Some(acct) = acct else { return Ok(false) };
        let (posts, next) = search_posts(&self.http, b, &acct, &w.search, w.cursor.as_deref()).await?;
        if next.is_some() && next == w.cursor {
            return Err(crate::error::Error::other("Rule34.xyz creator search did not advance"));
        }
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        // A creator's search may have changed while the HTTP request was in flight.
        let current: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM booru_creators WHERE service = ?1 AND creator_id = ?2 AND booru = ?3
               AND search = ?4 AND checked_at = ?5 AND count IS NULL AND indexed_at IS NULL)",
            params![w.service, w.id, b.key(), w.search, w.checked_at],
            |r| r.get(0),
        )?;
        if !current {
            *walk = None;
            return Ok(true); // Already used this site's request slot.
        }
        let at = now();
        {
            let mut link = tx.prepare_cached(
                "INSERT OR IGNORE INTO booru_creator_posts (service, creator_id, booru, post_id, seen_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for post in &posts {
                crate::boorus::save_post(&tx, post, None)?;
                link.execute(params![w.service, w.id, b.key(), post.id, at])?;
            }
        }
        if next.is_none() {
            tx.execute(
                "UPDATE booru_creators SET indexed_at = ?4 WHERE service = ?1 AND creator_id = ?2 AND booru = ?3",
                params![w.service, w.id, b.key(), at],
            )?;
            // The general cache got the same full walk, so don't request it again.
            tx.execute(
                "INSERT INTO booru_fill (booru, search, cursor, done_at, pages, updated_at) VALUES (?1, ?2, NULL, ?3, ?4, ?3)
                 ON CONFLICT(booru, search) DO UPDATE SET cursor = NULL, done_at = excluded.done_at,
                   pages = booru_fill.pages + excluded.pages, updated_at = excluded.updated_at",
                params![b.key(), w.search, at, w.pages + 1],
            )?;
        }
        tx.commit()?;
        if next.is_none() {
            *walk = None;
        } else {
            w.cursor = next;
            w.pages += 1;
        }
        Ok(true)
    }

    /// One page of the next search due on the booru. Returns whether it
    /// asked the booru.
    async fn fill_step(&self, b: Booru) -> Result<bool> {
        let searches = self.fill_searches(b)?;
        let due = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare_cached(
                "SELECT cursor, done_at FROM booru_fill WHERE booru = ?1 AND search = ?2",
            )?;
            let mut due = None;
            for s in searches {
                let row: Option<(Option<String>, Option<i64>)> =
                    st.query_row(params![b.key(), s], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                match row {
                    None => {
                        due = Some((s, None, false));
                        break;
                    }
                    Some((cursor, None)) => {
                        due = Some((s, cursor, false));
                        break;
                    }
                    // Listed to the end a while ago: from the top again.
                    Some((cursor, Some(at))) if now() - at > RECHECK_SECS => {
                        due = Some((s, cursor, true));
                        break;
                    }
                    _ => {}
                }
            }
            due
        };
        let Some((search, cursor, recheck)) = due else { return Ok(false) };
        let acct = self.settings.read().boorus.cache_fill_account(b);
        let Some(acct) = acct else { return Ok(false) };
        let (q, native) = fill_request(b, &search, cursor.as_deref());
        let (posts, next) = search_posts(&self.http, b, &acct, &q, native.as_deref()).await?;
        let lowest = posts.iter().filter_map(|p| p.id.parse::<i64>().ok()).min();
        let next_cursor = match (below(b, &search, "0"), lowest) {
            _ if posts.is_empty() => None,
            (Some(_), Some(id)) => Some(format!("id:{id}")),
            _ => next,
        };
        if !fill_cursor_advances(cursor.as_deref(), next_cursor.as_deref()) {
            return Err(crate::error::Error::other(format!("{} cache fill did not advance", b.host())));
        }
        // Commit each fetched page and its resume cursor together. Don't
        // keep one writer transaction open across requests or page gaps.
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        let mut known = 0;
        {
            let mut seen = tx.prepare_cached("SELECT 1 FROM booru_posts WHERE booru = ?1 AND post_id = ?2")?;
            for p in &posts {
                if seen.exists(params![b.key(), p.id])? {
                    known += 1;
                }
                crate::boorus::save_post(&tx, p, None)?;
            }
        }
        // The end: nothing more, or (checking again) posts already cached.
        let end = next_cursor.is_none() || (recheck && known > 0);
        tx.execute(
            "INSERT INTO booru_fill (booru, search, cursor, done_at, pages, updated_at)
             VALUES (?1, ?2, ?3, ?4, 1, ?5)
             ON CONFLICT(booru, search) DO UPDATE SET cursor = excluded.cursor, done_at = excluded.done_at,
               pages = pages + 1, updated_at = excluded.updated_at",
            params![b.key(), search, if end { None } else { next_cursor }, end.then(now), now()],
        )?;
        tx.commit()?;
        log::debug!("{}: cache fill “{}”: {} posts{}", b.host(), search, posts.len(), if end { ", done" } else { "" });
        Ok(true)
    }
}

/// The background filler: a page per booru when due, while it's on.
pub fn spawn(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(90)).await;
        let mut next: HashMap<Booru, Instant> = HashMap::new();
        let mut next_verify = Instant::now();
        let mut creator_walk = None;
        // Shown in the status panel while pages are being read.
        let mut job: Option<crate::activity::Running> = None;
        let mut last_page: Option<Instant> = None;
        let mut counted = Instant::now() - Duration::from_secs(3600);
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if core.http.network.is_paused() {
                job = None;
                continue;
            }
            let settings = core.settings().boorus;
            if settings.verify_mismatches && Instant::now() >= next_verify {
                let Some(_work) = core.update_gate.begin_work() else { continue };
                let wait = match crate::booru_verify::step(&core, settings.active()).await {
                    Ok(true) => Duration::from_secs(5 * 60),
                    Ok(false) => Duration::from_secs(60),
                    Err(Error::NetworkPaused) => Duration::ZERO,
                    Err(e) => {
                        log::warn!("idle booru verification paused: {e}");
                        ERROR_WAIT
                    }
                };
                next_verify = Instant::now() + wait;
            }
            let (cache_fill, sites) = {
                let settings = core.settings.read();
                (settings.boorus.cache_fill, settings.boorus.cache_fill_active())
            };
            if !cache_fill {
                creator_walk = None;
                next.clear();
                job = None;
                continue;
            }
            next.retain(|site, _| sites.contains(site));
            if sites.is_empty() {
                job = None;
                last_page = None;
                continue;
            }
            if last_page.is_some_and(|t| t.elapsed() > Duration::from_secs(60)) {
                job = None;
                last_page = None;
            }
            if let Some(j) = &job {
                if counted.elapsed() > Duration::from_secs(60) {
                    counted = Instant::now();
                    if let Ok((done, all)) = core.fill_counts() {
                        j.progress(done, all);
                    }
                }
            }
            for b in sites {
                if core.settings.read().boorus.cache_fill_account(b).is_none() {
                    continue;
                }
                if next.get(&b).is_some_and(|at| *at > Instant::now()) {
                    continue;
                }
                // Not while its files download or it's resting.
                let busy = core.site_slots.lock().get(&b.source_key()).is_some_and(|x| x.0 > 0);
                if busy || crate::boorus::is_resting(b) {
                    next.insert(b, Instant::now() + page_gap());
                    continue;
                }
                let Some(_work) = core.update_gate.begin_work() else { break };
                let step = if b.family() == Family::Rule34xyz {
                    match core.fill_creator_count_step(b, &mut creator_walk).await {
                        Ok(false) => core.fill_step(b).await,
                        result => result,
                    }
                } else {
                    core.fill_step(b).await
                };
                let wait = match step {
                    Ok(true) => {
                        last_page = Some(Instant::now());
                        let j = job.get_or_insert_with(|| {
                            counted = Instant::now() - Duration::from_secs(3600);
                            crate::activity::start("booru-fill", "Filling the booru cache")
                        });
                        j.detail(b.host());
                        page_gap()
                    }
                    // Everything listed: look again in an hour.
                    Ok(false) => Duration::from_secs(3600),
                    Err(Error::NetworkPaused) => Duration::ZERO,
                    Err(e) => {
                        log::info!("{}: cache fill paused: {e}", b.host());
                        ERROR_WAIT
                    }
                };
                next.insert(b, Instant::now() + wait);
            }
        }
    });
}
