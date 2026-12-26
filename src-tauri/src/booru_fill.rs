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
//! checked again after a week from the top, toward its last observed head.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::boorus::{search_posts, Booru, Family};
use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};

/// A search listed to its end is checked for new posts after this long.
const RECHECK_SECS: i64 = 7 * 86400;
/// After an error on a booru (rate limit, login, down): wait this long.
const ERROR_WAIT: Duration = Duration::from_secs(10 * 60);

const WARMUP_PAGES: i64 = 3;
const OPAQUE_CATCHUP_PAGES: i64 = 25;
const GAP_OVERLAP_IDS: i64 = 2_048;
const MAX_AUDIT_BATCH: usize = 500;

#[derive(Default)]
struct Catchup {
    head: Option<String>,
    run_head: Option<String>,
    cursor: Option<String>,
    pages: i64,
}

impl Catchup {
    fn checked_head(&self, ids: &[&str]) -> Option<String> {
        self.run_head.clone().or_else(|| ids.first().map(|id| id.to_string())).or_else(|| self.head.clone())
    }

    // None means continue; Some(false) means stop without advancing the
    // checkpoint (the provider did not offer a reliable boundary).
    fn stop(&self, numeric: bool, stable_keyset: bool, ids: &[&str], next: Option<&str>) -> Option<bool> {
        let Some(head) = self.head.as_deref() else {
            return (next.is_none() || self.pages + 1 >= WARMUP_PAGES).then_some(true);
        };
        if numeric {
            let head = head.parse::<i64>().ok()?;
            let floor = head.saturating_sub(GAP_OVERLAP_IDS);
            let crossed = ids.last().and_then(|id| id.parse::<i64>().ok()).is_some_and(|id| id <= floor);
            if crossed { return Some(true) }
            // The site can run out of older posts before the optional overlap
            // is complete. A saved exclusive cursor at/below the old head
            // means a previous page already crossed the actual checkpoint.
            let reached = self.cursor.as_deref().and_then(numeric_cursor).is_some_and(|id| id <= head);
            return next.is_none().then_some(reached);
        }
        if ids.contains(&head) {
            return Some(true);
        }
        if stable_keyset && next.is_none() {
            return Some(true); // End reached even if the previous head was deleted.
        }
        if !stable_keyset && (next.is_none() || self.pages + 1 >= OPAQUE_CATCHUP_PAGES) {
            return Some(false);
        }
        None
    }
}

/// Only use a numeric floor where the adapter already uses an ID-bounded
/// listing. An offset or opaque cursor is never a claim of ID coverage.
fn id_paging(b: Booru) -> bool {
    matches!(b.family(), Family::Danbooru | Family::E621 | Family::Rule34us | Family::Gelbooru | Family::Moebooru | Family::Shimmie)
}

fn custom_order(search: &str) -> bool {
    search.split_whitespace().any(|token| {
        let token = token.trim_start_matches(['-', '~', '+']).to_ascii_lowercase();
        ["order:", "sort:", "id:", "id<", "id>", "id="].iter().any(|prefix| token.starts_with(prefix))
    })
}

fn exclusive_cursor(b: Booru, high_exclusive: i64) -> String {
    match b.family() {
        Family::Danbooru | Family::E621 => format!("b{high_exclusive}"),
        Family::Rule34us => high_exclusive.to_string(),
        _ => format!("id:{high_exclusive}"),
    }
}

fn numeric_cursor(cursor: &str) -> Option<i64> {
    cursor.trim_start_matches("id:").trim_start_matches('b').parse().ok()
}

fn strict_id_page(ids: &[&str], cursor: Option<&str>) -> bool {
    let limit = cursor.and_then(numeric_cursor);
    let mut previous = limit;
    for id in ids {
        let Ok(id) = id.parse::<i64>() else { return false };
        if id <= 0 || previous.is_some_and(|p| id >= p) {
            return false;
        }
        previous = Some(id);
    }
    true
}


#[cfg(test)]
#[test]
fn catchup_waits_for_the_checkpoint_and_survives_a_resume() {
    let initial = Catchup { head: Some("9000".into()), ..Catchup::default() };
    // Other cached rows are irrelevant; only the previous observed head is trusted.
    assert_eq!(initial.stop(true, false, &["11000", "8990"], Some("b8990")), None);
    assert_eq!(initial.checked_head(&["11000", "8990"]).as_deref(), Some("11000"));
    let resumed = Catchup { head: initial.head, run_head: Some("11000".into()),
        cursor: Some("b8990".into()), pages: 1 };
    assert!(strict_id_page(&["8950", "7000"], resumed.cursor.as_deref()));
    assert_eq!(resumed.stop(true, false, &["8950", "7000"], Some("b7000")), None);
    assert_eq!(resumed.stop(true, false, &["6952", "6930"], Some("b6930")), Some(true));
    assert_eq!(resumed.stop(true, false, &[], None), Some(true));
    let short = Catchup { head: Some("9000".into()), cursor: Some("b9001".into()), ..Catchup::default() };
    assert_eq!(short.stop(true, false, &[], None), Some(false));
    assert_eq!(resumed.checked_head(&["6952", "6930"]).as_deref(), Some("11000"));
    assert!(!strict_id_page(&["8990", "8950"], resumed.cursor.as_deref()));
    assert!(!strict_id_page(&["8950", "8980"], resumed.cursor.as_deref()));
    assert!(!strict_id_page(&["8950", "8950"], resumed.cursor.as_deref()));
}

#[cfg(test)]
#[test]
fn warmup_and_opaque_attempts_are_bounded() {
    let state = Catchup { pages: WARMUP_PAGES - 1, ..Catchup::default() };
    assert_eq!(state.stop(true, false, &["8800"], Some("b8800")), Some(true));
    let state = Catchup { head: Some("C8".into()), pages: OPAQUE_CATCHUP_PAGES - 1, ..Catchup::default() };
    assert_eq!(state.stop(false, false, &["B2", "A1"], Some("opaque")), Some(false));
    assert_eq!(state.stop(false, false, &["B2", "C8"], Some("opaque")), Some(true));
    assert_eq!(state.stop(false, true, &["B2", "A1"], Some("opaque")), None);
    assert_eq!(state.stop(false, true, &[], None), Some(true));
    assert!(custom_order("artist:example order:score"));
    assert!(custom_order("artist:example SORT:asc"));
    assert!(!custom_order("artist:my_sort"));

}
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

fn next_fill_cursor(b: Booru, search: &str, ids: &[&str], native: Option<String>) -> Option<String> {
    let lowest = ids.iter().filter_map(|id| id.parse::<i64>().ok()).min();
    match (below(b, search, "0"), lowest) {
        _ if ids.is_empty() && native.is_none() => None,
        (Some(_), Some(id)) => Some(format!("id:{id}")),
        _ => native,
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
    pub pages: i64,
    pub audit_sites: Vec<String>,
    pub gap_sites: Vec<String>,
    pub audits: Vec<GapAuditStatus>,
    pub catchup_unverified: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GapAuditStatus {
    booru: String,
    low_id: i64,
    high_id: i64,
    next_below: i64,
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

fn enqueue_audit(conn: &r2d2_sqlite::rusqlite::Connection, booru: &str, low: i64, high: i64, cursor: &str) -> Result<()> {
    let duplicate: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM booru_gap_audit_queue WHERE booru=?1 AND low_id<=?2 AND high_id>=?3)",
        params![booru, low, high], |r| r.get(0),
    )?;
    if duplicate {
        return Err(Error::other("this range is already covered by the queue"));
    }
    insert_audit(conn, booru, low, high, cursor)
}

fn insert_audit(conn: &r2d2_sqlite::rusqlite::Connection, booru: &str, low: i64, high: i64, cursor: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO booru_gap_audit_queue(booru, low_id, high_id, cursor, matched) VALUES (?1, ?2, ?3, ?4, 0)",
        params![booru, low, high, cursor],
    )?;
    Ok(())
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GapAuditRange {
    low_id: i64,
    high_id: i64,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GapAuditBatch {
    added: usize,
    already_queued: usize,
    invalid: usize,
    queue_full: usize,
}

fn valid_audit_range(low: i64, high: i64) -> bool {
    low >= 1 && high >= low && high < (1i64 << 53) - 1
}

fn enqueue_audits(conn: &r2d2_sqlite::rusqlite::Connection, b: Booru, ranges: &[GapAuditRange]) -> Result<GapAuditBatch> {
    if ranges.len() > MAX_AUDIT_BATCH {
        return Err(Error::other("submit at most 500 ranges at a time"));
    }
    let mut stmt = conn.prepare("SELECT low_id, high_id FROM booru_gap_audit_queue WHERE booru=?1")?;
    let mut covered = stmt.query_map([b.key()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut selected = Vec::new();
    let mut report = GapAuditBatch::default();
    for &GapAuditRange { low_id: low, high_id: high } in ranges {
        if !valid_audit_range(low, high) {
            report.invalid += 1;
        } else if covered.iter().any(|&(a, z)| a <= low && high <= z) {
            report.already_queued += 1;
        } else {
            covered.push((low, high));
            selected.push((low, high));
        }
    }
    report.added = selected.len();
    // The worker takes newest first. Insert in reverse so the first loaded
    // eligible range in the batch runs first, without changing worker pacing.
    for (low, high) in selected.into_iter().rev() {
        insert_audit(conn, b.key(), low, high, &exclusive_cursor(b, high + 1))?;
    }
    Ok(report)
}

fn next_audit(conn: &r2d2_sqlite::rusqlite::Connection, booru: &str) -> Result<Option<(i64, i64, i64, String)>> {
    Ok(conn.query_row(
        "SELECT id, low_id, high_id, cursor FROM booru_gap_audit_queue WHERE booru=?1 ORDER BY id DESC LIMIT 1",
        [booru], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ).optional()?)
}

fn record_audit_page(conn: &r2d2_sqlite::rusqlite::Connection, id: i64, next: Option<&str>) -> Result<()> {
    if let Some(cursor) = next {
        conn.execute("UPDATE booru_gap_audit_queue SET cursor=?2 WHERE id=?1", params![id, cursor])?;
    } else {
        conn.execute("DELETE FROM booru_gap_audit_queue WHERE id=?1", [id])?;
    }
    Ok(())
}

// Only a complete, successfully parsed traversal is counted. If a legacy
// in-flight queue item predates matched tracking, its empty result is unknown.
// The old job ID also prevents cleared or replaced work from being counted.
fn finish_audit_page(conn: &r2d2_sqlite::rusqlite::Connection, id: i64, next: Option<&str>, matched: bool, checked_at: i64) -> Result<()> {
    if matched {
        conn.execute("UPDATE booru_gap_audit_queue SET matched=1 WHERE id=?1", [id])?;
    }
    if next.is_none() {
        let job: Option<(String,i64,i64,Option<bool>)> = conn.query_row(
            "SELECT booru,low_id,high_id,matched FROM booru_gap_audit_queue WHERE id=?1",
            [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
        ).optional()?;
        if let Some((booru,lo,hi,found)) = job {
            record_completed_gap_check(conn,&booru,lo,hi,found == Some(false),checked_at)?;
        }
    }
    record_audit_page(conn, id, next)
}

pub(crate) fn record_completed_gap_check(
    conn: &r2d2_sqlite::rusqlite::Connection, booru: &str, low: i64, high: i64, empty: bool, checked_at: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO booru_gap_audit_history(booru,low_id,high_id,checks,empty_checks,last_checked)
         VALUES (?1,?2,?3,1,?4,?5)
         ON CONFLICT(booru,low_id,high_id) DO UPDATE SET checks=checks+1,
            empty_checks=empty_checks+excluded.empty_checks,last_checked=excluded.last_checked",
        params![booru,low,high,empty,checked_at],
    )?;
    Ok(())
}

fn prioritize_audits(
    conn: &r2d2_sqlite::rusqlite::Connection,
    sites: &mut [Booru],
    idle: &mut HashSet<Booru>,
    next: &mut HashMap<Booru, Instant>,
) -> Result<()> {
    let mut stmt = conn.prepare("SELECT booru, MAX(priority) FROM (
          SELECT booru, id AS priority FROM booru_gap_audit_queue
          UNION ALL SELECT booru, queued_at FROM booru_scan_windows WHERE state='queued'
         ) GROUP BY booru")?;
    let newest = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<std::result::Result<HashMap<_, _>, _>>()?;
    sites.sort_by_key(|b| std::cmp::Reverse(newest.get(b.key()).copied().unwrap_or(0)));
    for &b in sites.iter() {
        if newest.contains_key(b.key()) && idle.remove(&b) {
            // Wake only a site waiting after an empty scheduler step.
            // Preserve per-page pacing and error/busy deadlines.
            next.remove(&b);
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn audit_queue_prioritizes_new_ranges_without_overwriting_the_inflight_job() {
    let path = tempfile::NamedTempFile::new().unwrap();
    let conn = r2d2_sqlite::rusqlite::Connection::open(path.path()).unwrap();
    conn.execute_batch(include_str!("schema.sql")).unwrap();
    enqueue_audit(&conn, "danbooru", 1, 100, "b101").unwrap();
    let old = next_audit(&conn, "danbooru").unwrap().unwrap();
    assert!(enqueue_audit(&conn, "danbooru", 1, 100, "b101").is_err());
    // A new request arrives while the old request is waiting on HTTP.
    enqueue_audit(&conn, "danbooru", 200, 300, "b301").unwrap();
    let new = next_audit(&conn, "danbooru").unwrap().unwrap();
    assert!(new.0 > old.0);
    assert_eq!(new.1, 200);
    record_audit_page(&conn, old.0, Some("b72")).unwrap();
    assert_eq!(next_audit(&conn, "danbooru").unwrap().unwrap(), new);
    drop(conn);
    let conn = r2d2_sqlite::rusqlite::Connection::open(path.path()).unwrap();
    assert_eq!(next_audit(&conn, "danbooru").unwrap().unwrap(), new);
    record_audit_page(&conn, new.0, None).unwrap();
    assert_eq!(next_audit(&conn, "danbooru").unwrap().unwrap(), (old.0, 1, 100, "b72".into()));
    for i in 1..50 {
        enqueue_audit(&conn, "danbooru", 1000+i, 1000+i, "b2000").unwrap();
    }
    enqueue_audit(&conn, "danbooru", 9000, 9000, "b9001").unwrap();
    enqueue_audit(&conn, "e621", 1, 100, "b101").unwrap();
    let mut sites = [Booru::parse("danbooru").unwrap(), Booru::parse("e621").unwrap()];
    let (danbooru, e621) = (sites[0], sites[1]);
    let mut idle = HashSet::from([e621]);
    let mut next = HashMap::from([(e621, Instant::now()), (danbooru, Instant::now())]);
    prioritize_audits(&conn, &mut sites, &mut idle, &mut next).unwrap();
    assert_eq!(sites[0].key(), "e621");
    assert!(!next.contains_key(&e621));
    assert!(next.contains_key(&danbooru));
}

#[cfg(test)]
#[test]
fn bulk_gap_enqueue_filters_ranges_supports_more_than_25_and_preserves_order() {
    let mut conn = r2d2_sqlite::rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(include_str!("schema.sql")).unwrap();
    let b = Booru::parse("danbooru").unwrap();
    enqueue_audit(&conn, b.key(), 1, 10, "b11").unwrap();
    for i in 0..50 {
        enqueue_audit(&conn, b.key(), 50 + i, 50 + i, "b100").unwrap();
    }
    enqueue_audit(&conn, "e621", 200, 300, "b301").unwrap();
    let range = |low_id, high_id| GapAuditRange { low_id, high_id };
    let tx = conn.transaction().unwrap();
    let report = enqueue_audits(&tx, b, &[
        range(2, 9), range(101, 111), range(102, 109), range(400, 500),
        range(600, 70000), range(10, 1), range(i64::MIN, i64::MAX),
        range(1, (1i64 << 53) - 1),
    ]).unwrap();
    assert_eq!((report.added, report.already_queued, report.invalid, report.queue_full), (3, 2, 3, 0));
    tx.commit().unwrap();
    let first = next_audit(&conn, b.key()).unwrap().unwrap();
    assert_eq!((first.1, first.2, first.3.as_str()), (101, 111, "b112"));
    record_audit_page(&conn, first.0, None).unwrap();
    let second = next_audit(&conn, b.key()).unwrap().unwrap();
    assert_eq!((second.1, second.2, second.3.as_str()), (400, 500, "b501"));
    assert!(enqueue_audits(&conn, b, &[range(800, 900); MAX_AUDIT_BATCH + 1]).is_err());
    assert_eq!(next_audit(&conn, "e621").unwrap().unwrap().1, 200);
    assert_eq!(conn.query_row("SELECT COUNT(*) FROM booru_gap_audit_queue WHERE booru=?1", [b.key()], |r| r.get::<_, i64>(0)).unwrap(), 53);
    conn.execute("DELETE FROM booru_gap_audit_queue WHERE booru=?1", [b.key()]).unwrap();
    enqueue_audit(&conn, b.key(), 400, 500, "b501").unwrap();
    let requeued = next_audit(&conn, b.key()).unwrap().unwrap();
    assert_ne!(second.0, requeued.0);
    record_audit_page(&conn, second.0, None).unwrap();
    assert_eq!(next_audit(&conn, b.key()).unwrap().unwrap(), requeued);
    assert_eq!(next_audit(&conn, "e621").unwrap().unwrap().1, 200);
}

#[cfg(test)]
#[test]
fn only_completed_gap_audits_count_and_empty_is_preserved_across_pages() {
    let conn = r2d2_sqlite::rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(include_str!("schema.sql")).unwrap();
    let b = "danbooru";
    enqueue_audit(&conn,b,1,100,"b101").unwrap();
    let id = next_audit(&conn,b).unwrap().unwrap().0;
    finish_audit_page(&conn,id,Some("b50"),true,1).unwrap();
    assert_eq!(conn.query_row("SELECT COUNT(*) FROM booru_gap_audit_history",[],|r| r.get::<_,i64>(0)).unwrap(),0);
    finish_audit_page(&conn,id,None,false,2).unwrap();
    enqueue_audit(&conn,b,1,100,"b101").unwrap();
    let id2 = next_audit(&conn,b).unwrap().unwrap().0;
    finish_audit_page(&conn,id2,None,false,3).unwrap();
    finish_audit_page(&conn,id2,None,false,4).unwrap();
    assert_eq!(conn.query_row("SELECT checks,empty_checks,last_checked FROM booru_gap_audit_history",[],|r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?))).unwrap(),(2,1,3));
    enqueue_audit(&conn,b,1,100,"b101").unwrap();
    let cleared = next_audit(&conn,b).unwrap().unwrap().0;
    conn.execute("DELETE FROM booru_gap_audit_queue WHERE id=?1",[cleared]).unwrap();
    finish_audit_page(&conn,cleared,None,false,5).unwrap();
    assert_eq!(conn.query_row("SELECT checks FROM booru_gap_audit_history",[],|r| r.get::<_,i64>(0)).unwrap(),2);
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
        let audit_sites = sites.iter().copied().filter(|&b| on && id_paging(b)).map(|b| b.key().to_owned()).collect();
        let mut rows = conn.prepare("SELECT booru, low_id, high_id, cursor FROM booru_gap_audit_queue ORDER BY id DESC")?;
        let audits = rows.query_map([], |r| {
            let cursor: String = r.get(3)?;
            Ok(GapAuditStatus { booru: r.get(0)?, low_id: r.get(1)?, high_id: r.get(2)?,
                next_below: numeric_cursor(&cursor).unwrap_or_default() })
        })?.collect::<std::result::Result<_, _>>()?;
        let mut rows = conn.prepare("SELECT DISTINCT booru FROM booru_catchup WHERE unverified<>0 ORDER BY booru")?;
        let catchup_unverified = rows.query_map([], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
        Ok(FillStatus { on, done, searches, pages, audit_sites, gap_sites: crate::booru_gap_browser::sites(), audits, catchup_unverified })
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

    pub fn queue_booru_gap_check(&self, booru: &str, low_id: i64, high_id: i64) -> Result<()> {
        let b = Booru::parse(booru).filter(|&b| id_paging(b))
            .ok_or_else(|| Error::other("this booru does not support a bounded ID check"))?;
        if !valid_audit_range(low_id, high_id) {
            return Err(Error::other("choose a valid positive range of post IDs"));
        }
        if self.settings().boorus.cache_fill_account(b).is_none() {
            return Err(Error::other("enable background cache filling for this booru first"));
        }
        let cursor = exclusive_cursor(b, high_id + 1);
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        enqueue_audit(&tx, b.key(), low_id, high_id, &cursor)?;
        tx.commit()?;
        Ok(())
    }

    pub fn queue_booru_gap_checks(&self, booru: &str, ranges: &[GapAuditRange]) -> Result<GapAuditBatch> {
        let b = Booru::parse(booru).filter(|&b| id_paging(b))
            .ok_or_else(|| Error::other("this booru does not support a bounded ID check"))?;
        if self.settings().boorus.cache_fill_account(b).is_none() {
            return Err(Error::other("enable background cache filling for this booru first"));
        }
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        let report = enqueue_audits(&tx, b, ranges)?;
        tx.commit()?;
        Ok(report)
    }

    pub fn clear_booru_gap_queue(&self, booru: &str) -> Result<usize> {
        let b = Booru::parse(booru).ok_or_else(|| Error::other("Unknown Booru."))?;
        let conn = self.db.conn()?;
        if crate::booru_scan_windows::SITES.contains(&b.key()) {
            // Keep existing coverage/cursors for a deliberate later resume.
            Ok(conn.execute("UPDATE booru_scan_windows SET state='paused' WHERE booru=?1 AND state='queued'", [b.key()])?)
        } else if id_paging(b) {
            Ok(conn.execute("DELETE FROM booru_gap_audit_queue WHERE booru=?1", [b.key()])?)
        } else {
            Err(Error::other("This Booru does not support gap checks."))
        }
    }

    async fn fill_audit_step(&self, b: Booru) -> Result<bool> {
        let audit = {
            let conn = self.db.conn()?;
            next_audit(&conn, b.key())?
        };
        let Some((id, low, high, cursor)) = audit else { return Ok(false) };
        let Some(acct) = self.settings().boorus.cache_fill_account(b) else { return Ok(false) };
        let (q, native) = fill_request(b, "", Some(&cursor));
        let (posts, native_next) = search_posts(&self.http, b, &acct, &q, native.as_deref()).await?;
        let ids: Vec<_> = posts.iter().map(|p| p.id.as_str()).collect();
        if !strict_id_page(&ids, Some(&cursor)) {
            return Err(Error::other("booru listing was not ordered inside the requested ID range"));
        }
        if ids.is_empty() && native_next.is_some() {
            return Err(Error::other("booru returned an incomplete ID-range page"));
        }
        let lowest = ids.last().and_then(|id| id.parse::<i64>().ok());
        let db = self.db.clone();
        tauri::async_runtime::spawn_blocking(move || -> Result<()> {
            let mut conn = db.conn()?;
            let tx = conn.write_transaction()?;
            for p in &posts {
                if p.id.parse::<i64>().is_ok_and(|id| (low..=high).contains(&id)) {
                    crate::boorus::save_post(&tx, p, None)?;
                }
            }
            // An adapter can receive a short page at its own per-request limit.
            // Continue from the observed floor, rather than treating short as done.
            let next = lowest.filter(|&floor| floor > low).map(|floor| exclusive_cursor(b, floor));
            let matched = posts.iter().any(|p| p.id.parse::<i64>().is_ok_and(|id| (low..=high).contains(&id)));
            finish_audit_page(&tx, id, next.as_deref(), matched, now())?;
            tx.commit()?;
            Ok(())
        }).await.map_err(|e| Error::other(e.to_string()))??;
        Ok(true)
    }

    async fn fill_catchup_step(&self, b: Booru, search: &str) -> Result<bool> {
        let state = self.db.conn()?.query_row(
            "SELECT head, run_head, cursor, pages FROM booru_catchup WHERE booru = ?1 AND search = ?2",
            params![b.key(), search], |r| Ok(Catchup { head: r.get(0)?, run_head: r.get(1)?, cursor: r.get(2)?, pages: r.get(3)? }),
        ).optional()?.unwrap_or_default();
        let Some(acct) = self.settings().boorus.cache_fill_account(b) else { return Ok(false) };
        let (q, native) = fill_request(b, search, state.cursor.as_deref());
        let (posts, native_next) = search_posts(&self.http, b, &acct, &q, native.as_deref()).await?;
        let ids: Vec<_> = posts.iter().map(|p| p.id.as_str()).collect();
        let numeric = id_paging(b);
        if numeric && !strict_id_page(&ids, state.cursor.as_deref()) {
            return Err(Error::other("booru catch-up listing was not strictly descending"));
        }
        if numeric && ids.is_empty() && native_next.is_some() {
            return Err(Error::other("booru returned an incomplete catch-up page"));
        }
        let next = if numeric {
            ids.last().and_then(|id| id.parse::<i64>().ok()).map(|id| exclusive_cursor(b, id))
        } else {
            next_fill_cursor(b, search, &ids, native_next)
        };
        if !fill_cursor_advances(state.cursor.as_deref(), next.as_deref()) {
            return Err(Error::other("booru catch-up cursor did not advance"));
        }
        let stop = state.stop(numeric, b.family() == Family::Sankaku, &ids, next.as_deref());
        let run_head = state.checked_head(&ids);
        let db = self.db.clone();
        let search = search.to_owned();
        tauri::async_runtime::spawn_blocking(move || -> Result<()> {
            let mut conn = db.conn()?;
            let tx = conn.write_transaction()?;
            for p in &posts {
                crate::boorus::save_post(&tx, p, None)?;
            }
            match stop {
                Some(advance) => {
                    let head = if advance { run_head } else { state.head };
                    tx.execute(
                        "INSERT INTO booru_catchup(booru, search, head, unverified) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(booru, search) DO UPDATE SET head=excluded.head, run_head=NULL, cursor=NULL, pages=0, unverified=excluded.unverified",
                        params![b.key(), search, head, !advance],
                    )?;
                    tx.execute(
                        "UPDATE booru_fill SET done_at=?3, updated_at=?3, pages=pages+1 WHERE booru=?1 AND search=?2",
                        params![b.key(), search, now()],
                    )?;
                    if !advance {
                        log::info!("{}: cache catch-up could not confirm its previous checkpoint", b.host());
                    }
                }
                None => {
                    tx.execute(
                        "INSERT INTO booru_catchup(booru, search, run_head, cursor, pages) VALUES (?1, ?2, ?3, ?4, 1)
                         ON CONFLICT(booru, search) DO UPDATE SET run_head=excluded.run_head, cursor=excluded.cursor, pages=booru_catchup.pages+1",
                        params![b.key(), search, run_head, next],
                    )?;
                    tx.execute("UPDATE booru_fill SET pages=pages+1 WHERE booru=?1 AND search=?2",
                        params![b.key(), search])?;
                }
            }
            tx.commit()?;
            Ok(())
        }).await.map_err(|e| Error::other(e.to_string()))??;
        Ok(true)
    }

    /// One page of the next search due on the booru. Returns whether it
    /// asked the booru.
    async fn fill_step(&self, b: Booru) -> Result<bool> {
        if crate::booru_scan_windows::fill_step(self, b).await? || self.fill_audit_step(b).await? {
            return Ok(true);
        }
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
                    Some((cursor, Some(at))) if now() - at > RECHECK_SECS && !custom_order(&s) => {
                        due = Some((s, cursor, true));
                        break;
                    }
                    _ => {}
                }
            }
            due
        };
        let Some((search, cursor, recheck)) = due else { return Ok(false) };
        if recheck {
            return self.fill_catchup_step(b, &search).await;
        }
        let acct = self.settings.read().boorus.cache_fill_account(b);
        let Some(acct) = acct else { return Ok(false) };
        let (q, native) = fill_request(b, &search, cursor.as_deref());
        let (posts, next) = search_posts(&self.http, b, &acct, &q, native.as_deref()).await?;
        let ids: Vec<_> = posts.iter().map(|p| p.id.as_str()).collect();
        let next_cursor = next_fill_cursor(b, &search, &ids, next);
        if !fill_cursor_advances(cursor.as_deref(), next_cursor.as_deref()) {
            return Err(crate::error::Error::other(format!("{} cache fill did not advance", b.host())));
        }
        let head = if cursor.is_none() && !custom_order(&search) && (!id_paging(b) || strict_id_page(&ids, None)) {
            ids.first().map(|id| (*id).to_owned())
        } else { None };
        let db = self.db.clone();
        // Keep SQLite's write wait off the async runtime. The outer page
        // permit and update-work guard remain held until this worker joins.
        tauri::async_runtime::spawn_blocking(move || -> Result<()> {
            // Commit each fetched page and its resume cursor together. Don't
            // keep one writer transaction open across requests or page gaps.
            let mut conn = db.conn()?;
            let tx = conn.write_transaction()?;
            for p in &posts {
                crate::boorus::save_post(&tx, p, None)?;
            }
            if let Some(head) = head {
                tx.execute(
                    "INSERT OR IGNORE INTO booru_catchup(booru, search, head) VALUES (?1, ?2, ?3)",
                    params![b.key(), search, head],
                )?;
            }
            let end = next_cursor.is_none();
            tx.execute(
                "INSERT INTO booru_fill (booru, search, cursor, done_at, pages, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5)
                 ON CONFLICT(booru, search) DO UPDATE SET cursor = excluded.cursor, done_at = excluded.done_at,
                   pages = pages + 1, updated_at = excluded.updated_at",
                params![b.key(), search, if end { None } else { next_cursor }, end.then(now), now()],
            )?;
            tx.commit()?;
            log::debug!("{}: cache fill “{}”: {} posts{}", b.host(), search, posts.len(), if end { ", done" } else { "" });
            Ok(())
        }).await.map_err(|e| Error::other(e.to_string()))??;
        Ok(true)
    }
}

// Hold one permit through the fetch and commit of one automatic fill page.
// Recount waits for that page instead of interrupting its cursor transaction.
static FILL_PAGE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Wait for any in-flight automatic page and pause fill until this guard drops.
/// Call only from the blocking recount worker, never from the async runtime.
pub(crate) fn pause_for_recount() -> tokio::sync::MutexGuard<'static, ()> {
    FILL_PAGE.blocking_lock()
}

/// The background filler: a page per booru when due, while it's on.
pub fn spawn(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(90)).await;
        let mut next: HashMap<Booru, Instant> = HashMap::new();
        let mut idle = HashSet::new();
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
                idle.clear();
                job = None;
                continue;
            }
            if FILL_PAGE.try_lock().is_err() {
                job = None;
                continue;
            }
            next.retain(|site, _| sites.contains(site));
            idle.retain(|site| sites.contains(site));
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
            let mut sites = sites;
            if let Ok(conn) = core.db.conn() {
                if let Err(e) = prioritize_audits(&conn, &mut sites, &mut idle, &mut next) {
                    log::debug!("could not prioritize queued booru audits: {e}");
                }
            }
            for b in sites {
                if core.settings.read().boorus.cache_fill_account(b).is_none() {
                    continue;
                }
                if next.get(&b).is_some_and(|at| *at > Instant::now()) {
                    continue;
                }
                idle.remove(&b);
                // Not while its files download or it's resting.
                let busy = core.site_slots.lock().get(&b.source_key()).is_some_and(|x| x.0 > 0);
                if busy || crate::boorus::is_resting(b) {
                    next.insert(b, Instant::now() + page_gap());
                    continue;
                }
                let Ok(page) = FILL_PAGE.try_lock() else {
                    job = None;
                    break;
                };
                let Some(_work) = core.update_gate.begin_work() else { break };
                let step = if b.family() == Family::Rule34xyz {
                    match core.fill_creator_count_step(b, &mut creator_walk).await {
                        Ok(false) => core.fill_step(b).await,
                        result => result,
                    }
                } else {
                    core.fill_step(b).await
                };
                drop(page);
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
                    Ok(false) => {
                        idle.insert(b);
                        Duration::from_secs(3600)
                    }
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

#[cfg(test)]
mod pause_tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn recount_drains_current_fill_page_and_resumes_on_drop() {
        let page = FILL_PAGE.try_lock().unwrap();
        let (acquired, ready) = mpsc::channel();
        let (resume, done) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _pause = pause_for_recount();
            acquired.send(()).unwrap();
            done.recv_timeout(Duration::from_secs(5)).unwrap();
        });

        assert!(ready.try_recv().is_err());
        drop(page);
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        // The automatic worker must skip rather than block during recount.
        assert!(FILL_PAGE.try_lock().is_err());
        resume.send(()).unwrap();
        worker.join().unwrap();
        assert!(FILL_PAGE.try_lock().is_ok());
    }
}
