//! User-queued bounded listings for boards whose canonical IDs are opaque.
//! A worker step makes at most one metadata request, using the normal Booru pace.
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;

use crate::boorus::{self, Booru, BooruAccount, BooruPost};
use crate::core::Core;
use crate::error::{Error, Result};

const WIDTH: i64 = 500;
const MAX_PAGES: i64 = 500;
const MAX_QUEUED: usize = 500;
// The API has returned UTC-day data in earlier checks, but its exact timezone
// is not documented. Wait until noon UTC before treating yesterday as closed:
// even UTC-12 has then reached midnight. Do not infer this from the PC's zone.
fn scan_today(now: DateTime<Utc>) -> NaiveDate {
    (now - chrono::Duration::hours(12)).date_naive()
}

pub(crate) const SITES: [&str; 2] = ["sankaku", "idolcomplex"];

#[derive(Debug, PartialEq)]
enum Window {
    Ids { low: i64, high: i64 },
    Day { start: i64, end: i64 },
}

impl Window {
    fn parse(board: &str, key: &str, today: NaiveDate) -> Result<Self> {
        match board {
            "sankaku" => {
                let low = key
                    .parse::<i64>()
                    .ok()
                    .filter(|&low| {
                        low > 0
                            && low <= i64::MAX - WIDTH
                            && (low - 1) % WIDTH == 0
                            && low.to_string() == key
                    })
                    .ok_or_else(|| {
                        Error::other("Choose a 500-ID window starting at 1, 501, 1001, …")
                    })?;
                Ok(Self::Ids {
                    low,
                    high: low + WIDTH - 1,
                })
            }
            "idolcomplex" => {
                let day = NaiveDate::parse_from_str(key, "%Y-%m-%d")
                    .ok()
                    .filter(|d| d.format("%Y-%m-%d").to_string() == key && *d < today)
                    .ok_or_else(|| Error::other("Choose an upload day past the safe completion cutoff."))?;
                let start = day.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp();
                Ok(Self::Day {
                    start,
                    end: start + 86400,
                })
            }
            _ => Err(Error::other("This site does not use cache scan windows.")),
        }
    }

    fn tag(&self, key: &str) -> String {
        match self {
            Self::Ids { low, high } => format!("id_range:{low}..{high}"),
            Self::Day { .. } => format!("date:{key}T00:00"),
        }
    }
}

fn rows(value: &Value) -> Result<&[Value]> {
    value.as_array().map(Vec::as_slice).ok_or_else(|| Error::other(match value {
        Value::Null => "The site returned no JSON post list.",
        Value::String(body) if body.trim_start().starts_with('<') => {
            "The site returned a web page instead of a JSON post list."
        }
        Value::Object(_) => "The site returned a JSON object instead of a post list.",
        _ => "The site did not return a complete JSON post page.",
    }))
}

struct LegacyPost {
    id: i64,
    md5: Option<String>,
    created: Option<i64>,
}

fn legacy_page(value: &Value, low: i64, high: i64, floor: Option<i64>) -> Result<Vec<LegacyPost>> {
    let mut previous = floor.unwrap_or(high + 1);
    rows(value)?
        .iter()
        .map(|row| {
            let id = row["id"]
                .as_i64()
                .filter(|id| (low..=high).contains(id) && *id < previous)
                .ok_or_else(|| {
                    Error::other("Sankaku returned a repeated or out-of-range numeric ID.")
                })?;
            previous = id;
            let md5 = row["md5"]
                .as_str()
                .filter(|m| m.len() == 32 && m.bytes().all(|c| c.is_ascii_hexdigit()))
                .map(str::to_ascii_lowercase);
            let created = row["created_at"]
                .as_str()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.timestamp());
            Ok(LegacyPost { id, md5, created })
        })
        .collect()
}

fn canonical(row: &Value, b: Booru) -> Result<BooruPost> {
    let post = boorus::parse_sankaku(b, row).filter(|p| {
        p.id.bytes().all(|c| c.is_ascii_alphanumeric())
            && p.id.bytes().any(|c| c.is_ascii_alphabetic())
    });
    post.ok_or_else(|| Error::other("The API did not provide a canonical post ID."))
}

fn match_legacy(value: &Value, b: Booru, md5: &str, created: i64) -> Result<Option<BooruPost>> {
    let batch = rows(value)?;
    if batch.len() >= 30 {
        return Ok(None);
    }
    let mut found = None;
    for row in batch {
        let post = canonical(row, b)?;
        if post.md5.as_deref() == Some(md5) && post.created == Some(created) {
            if found.as_ref().is_some_and(|p: &BooruPost| p.id != post.id) {
                return Ok(None);
            }
            found = Some(post);
        }
    }
    Ok(found)
}

/// Browse and queued scans use the same checked upload-day endpoint.
pub(crate) async fn browse_day(
    http: &crate::http::Http, b: Booru, acct: &BooruAccount, day: &str, cursor: Option<&str>,
) -> Result<(Vec<BooruPost>, Option<String>)> {
    let window = Window::parse(b.key(), day, Utc::now().date_naive())?;
    let Window::Day { start, end } = window else {
        return Err(Error::other("Upload-day browse requires Idol Complex."));
    };
    let (rows, next) = boorus::complex_keyset_page(http, b, acct, &window.tag(day), cursor).await?;
    let posts = rows.iter().map(|row| {
        let post = canonical(row, b)?;
        if !post.created.is_some_and(|t| (start..end).contains(&t)) {
            return Err(Error::other("Idol Complex returned a post outside the requested UTC day."));
        }
        Ok(post)
    }).collect::<Result<Vec<_>>>()?;
    Ok((posts, next))
}

/// Browse one numeric window without changing scanner coverage.
pub(crate) async fn browse_legacy(
    http: &crate::http::Http, b: Booru, acct: &BooruAccount, range: &str, cursor: Option<&str>,
) -> Result<(Vec<BooruPost>, Option<String>)> {
    let (low, high) = range.split_once("..").unwrap_or((range, range));
    let (low, expected) = low.parse::<i64>().ok().zip(high.parse::<i64>().ok())
        .filter(|(lo, hi)| *lo > 0 && *hi >= *lo && *hi < i64::MAX && hi - lo < WIDTH)
        .ok_or_else(|| Error::other("Choose up to 500 numeric IDs in a legacy range."))?;
    let (page, floor) = if let Some(cursor) = cursor {
        let (page, floor) = cursor.split_once(':')
            .and_then(|(p, f)| Some((p.parse::<i64>().ok()?, f.parse::<i64>().ok()?)))
            .filter(|(p, f)| (2..=MAX_PAGES).contains(p) && (low..=expected).contains(f))
            .ok_or_else(|| Error::other("Invalid legacy browse cursor."))?;
        (page, Some(floor))
    } else { (1, None) };
    let tag = if low == expected { format!("id_range:{low}") } else { format!("id_range:{low}..{expected}") };
    let value = boorus::complex_scan_page(http, b, acct, &tag, page, None, true).await?;
    let listed = legacy_page(&value, low, expected, floor)?;
    let next = listed.last().filter(|p| p.id > low && page < MAX_PAGES)
        .map(|p| format!("{}:{}", page + 1, p.id));
    let mut posts = Vec::new();
    for item in listed {
        if let (Some(md5), Some(created)) = (item.md5, item.created) {
            let response = boorus::complex_scan_page(http, b, acct, &format!("md5:{md5}"), 1, Some(30), false).await?;
            if let Some(post) = match_legacy(&response, b, &md5, created)? {
                if !posts.iter().any(|p: &BooruPost| p.id == post.id) {
                    posts.push(post);
                }
            }
        }
    }
    Ok((posts, next))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScanRow {
    key: String,
    state: String,
    page: i64,
    seen: i64,
    cached: i64,
    problem: Option<String>,
    manual_reviewed: bool,
    checks: i64,
    empty_checks: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScanStatus {
    enabled: bool,
    windows: Vec<ScanRow>,
    latest_completed_day: String,
    next_day_cutoff: i64,
}

pub(crate) fn status(core: &Core, board: &str) -> Result<ScanStatus> {
    let b = board_for_scan(board)?;
    let conn = core.db.conn()?;
    let windows = status_rows(&conn, board)?;
    let enabled = core.settings().boorus.cache_fill_account(b).is_some();
    let today = scan_today(Utc::now());
    Ok(ScanStatus {
        enabled, windows,
        latest_completed_day: today.pred_opt().unwrap().to_string(),
        next_day_cutoff: today.succ_opt().unwrap().and_hms_opt(12, 0, 0).unwrap().and_utc().timestamp(),
    })
}

fn status_rows(conn: &Connection, board: &str) -> Result<Vec<ScanRow>> {
    let mut stmt = conn.prepare(
        "WITH recent AS (
             SELECT window, MAX(touched) AS touched, MAX(active) AS active FROM (
                 SELECT window, queued_at AS touched, state='queued' AS active
                   FROM booru_scan_windows WHERE booru=?1
                 UNION ALL
                 SELECT window, reviewed_at AS touched, 0 AS active
                   FROM booru_scan_manual_reviews WHERE booru=?1
             ) GROUP BY window ORDER BY active DESC, touched DESC, window DESC LIMIT 1000
         )
         SELECT r.window, COALESCE(w.state,'unscanned'), COALESCE(w.page,1),
                (SELECT COUNT(*) FROM booru_scan_posts p WHERE p.booru=?1 AND p.window=r.window),
                (SELECT COUNT(*) FROM booru_scan_posts p WHERE p.booru=?1 AND p.window=r.window AND p.post_id IS NOT NULL),
                w.problem, m.window IS NOT NULL, COALESCE(w.checks,0), COALESCE(w.empty_checks,0)
         FROM recent r
         LEFT JOIN booru_scan_windows w ON w.booru=?1 AND w.window=r.window
         LEFT JOIN booru_scan_manual_reviews m ON m.booru=?1 AND m.window=r.window
         ORDER BY r.active DESC, r.touched DESC, r.window DESC",
    )?;
    let windows = stmt
        .query_map([board], |r| {
            Ok(ScanRow {
                key: r.get(0)?,
                state: r.get(1)?,
                page: r.get(2)?,
                seen: r.get(3)?,
                cached: r.get(4)?,
                problem: r.get(5)?,
                manual_reviewed: r.get(6)?,
                checks: r.get(7)?,
                empty_checks: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(windows)
}

pub(crate) fn mark_reviewed(core: &Core, board: &str, key: &str, reviewed: bool) -> Result<()> {
    board_for_scan(board)?;
    let conn = core.db.conn()?;
    set_manual_review(
        &conn, board, key, reviewed, scan_today(Utc::now()), crate::db::now(),
    )
}

fn set_manual_review(
    conn: &Connection, board: &str, key: &str, reviewed: bool, today: NaiveDate, now: i64,
) -> Result<()> {
    Window::parse(board, key, today)?;
    if reviewed {
        conn.execute(
            "INSERT OR IGNORE INTO booru_scan_manual_reviews(booru,window,reviewed_at) VALUES (?1,?2,?3)",
            params![board,key,now],
        )?;
    } else {
        conn.execute(
            "DELETE FROM booru_scan_manual_reviews WHERE booru=?1 AND window=?2",
            params![board,key],
        )?;
    }
    Ok(())
}

fn board_for_scan(board: &str) -> Result<Booru> {
    Booru::parse(board)
        .filter(|b| SITES.contains(&b.key()))
        .ok_or_else(|| Error::other("This site does not use cache scan windows."))
}

pub(crate) fn set_queued(core: &Core, board: &str, key: &str, queued: bool, rescan: bool) -> Result<()> {
    let b = board_for_scan(board)?;
    if !queued {
        core.db.conn()?.execute(
            "UPDATE booru_scan_windows SET state='paused' WHERE booru=?1 AND window=?2 AND state='queued'",
            params![board, key],
        )?;
        return Ok(());
    }
    if rescan {
        Window::parse(board, key, scan_today(Utc::now()))?;
        if core.settings().boorus.cache_fill_account(b).is_none() {
            return Err(Error::other("Enable background cache filling for this Booru first."));
        }
        let mut conn = core.db.conn()?;
        let tx = conn.write_transaction()?;
        rescan_window(&tx, board, key, crate::db::now())?;
        tx.commit()?;
        return Ok(());
    }
    enqueue_range(core, b, board, key, key).map(|_| ())
}

pub(crate) fn queue_range(core: &Core, board: &str, start: &str, end: &str) -> Result<usize> {
    enqueue_range(core, board_for_scan(board)?, board, start, end)
}

fn enqueue_range(core: &Core, b: Booru, board: &str, start: &str, end: &str) -> Result<usize> {
    let keys = range_keys(board, start, end, scan_today(Utc::now()))?;
    if core.settings().boorus.cache_fill_account(b).is_none() {
        return Err(Error::other(
            "Enable background cache filling for this Booru first.",
        ));
    }
    let mut conn = core.db.conn()?;
    let tx = conn.write_transaction()?;
    let added = queue_keys(&tx, board, &keys, crate::db::now())?;
    tx.commit()?;
    Ok(added)
}

fn range_keys(board: &str, start: &str, end: &str, today: NaiveDate) -> Result<Vec<String>> {
    let first = Window::parse(board, start, today)?;
    let last = Window::parse(board, end, today)?;
    let size = |lo: i64, hi: i64, width: i64| {
        if lo > hi {
            return Err(Error::other("The last scan window must not precede the first."));
        }
        let count = (hi - lo) / width + 1;
        if count > MAX_QUEUED as i64 {
            return Err(Error::other("Choose at most 500 scan windows at a time."));
        }
        Ok(count)
    };
    match (first, last) {
        (Window::Ids { low: lo, .. }, Window::Ids { low: hi, .. }) => {
            Ok((0..size(lo, hi, WIDTH)?).map(|i| (lo + i * WIDTH).to_string()).collect())
        }
        (Window::Day { start: lo, .. }, Window::Day { start: hi, .. }) => {
            (0..size(lo, hi, 86400)?).map(|i| {
                DateTime::<Utc>::from_timestamp(lo + i * 86400, 0)
                    .map(|day| day.format("%Y-%m-%d").to_string())
                    .ok_or_else(|| Error::other("Choose a valid UTC day range."))
            }).collect()
        }
        _ => Err(Error::other("Scan windows use different range types.")),
    }
}

fn queue_keys(
    tx: &rusqlite::Transaction<'_>, board: &str, keys: &[String], now: i64,
) -> Result<usize> {
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM booru_scan_windows WHERE booru=?1 AND state='queued'",
        [board], |r| r.get(0),
    )?;
    // A completed enumeration may have unresolved legacy IDs. Retry only
    // those mappings, not the legacy pages already read successfully.
    let mut reset_unresolved = tx.prepare_cached(
        "UPDATE booru_scan_posts SET checked=0 WHERE booru=?1 AND window=?2 AND post_id IS NULL AND md5 IS NOT NULL AND created IS NOT NULL
         AND EXISTS(SELECT 1 FROM booru_scan_windows WHERE booru=?1 AND window=?2 AND state='partial' AND listed=1)",
    )?;
    let mut enqueue = tx.prepare_cached(
        "INSERT INTO booru_scan_windows(booru,window,queued_at) VALUES (?1,?2,?3)
         ON CONFLICT(booru,window) DO UPDATE SET state='queued', problem=NULL, queued_at=MAX(excluded.queued_at,queued_at+1)
         WHERE state NOT IN ('scanned','queued')",
    )?;
    let mut added = 0;
    for key in keys {
        reset_unresolved.execute(params![board, key])?;
        added += enqueue.execute(params![board, key, now])?;
        if count + added as i64 > MAX_QUEUED as i64 {
            return Err(Error::other("This site's queue would exceed 500 windows. Pause some or let them finish first."));
        }
    }
    Ok(added)
}

// Reset only coverage receipts, never cached posts. A new queue timestamp also
// invalidates an older in-flight request, even if it was on page one.
fn rescan_window(tx: &rusqlite::Transaction<'_>, board: &str, key: &str, now: i64) -> Result<()> {
    let active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM booru_scan_windows WHERE booru=?1 AND window=?2 AND state='queued')",
        params![board, key], |r| r.get(0),
    )?;
    if !active {
        // Reuse the existing queue cap (including completed windows which
        // ordinary bulk enqueue intentionally ignores).
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM booru_scan_windows WHERE booru=?1 AND state='queued'",
            [board], |r| r.get(0),
        )?;
        if count >= MAX_QUEUED as i64 {
            return Err(Error::other("This site's queue is full. Pause some windows first."));
        }
    }
    tx.execute(
        "INSERT INTO booru_scan_windows(booru,window,queued_at) VALUES (?1,?2,?3)
         ON CONFLICT(booru,window) DO UPDATE SET state='queued', page=1, listed=0, floor=NULL,
           cursor=NULL, problem=NULL, queued_at=MAX(excluded.queued_at,queued_at+1)",
        params![board, key, now],
    )?;
    tx.execute("DELETE FROM booru_scan_posts WHERE booru=?1 AND window=?2", params![board,key])?;
    Ok(())
}

struct Work {
    key: String,
    page: i64,
    listed: bool,
    floor: Option<i64>,
    cursor: Option<String>,
    queued_at: i64,
}

fn same_step(conn: &Connection, b: Booru, work: &Work) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM booru_scan_windows WHERE booru=?1 AND window=?2 AND page=?3 AND queued_at=?4 AND state='queued')",
        params![b.key(),work.key,work.page,work.queued_at], |r| r.get(0),
    )?)
}

fn ingest_legacy(conn: &Connection, b: Booru, work: &Work, posts: &[LegacyPost]) -> Result<()> {
    for p in posts {
        conn.execute(
            "INSERT INTO booru_scan_posts(booru,window,source_id,md5,created,checked) VALUES (?1,?2,?3,?4,?5,?6)",
            params![b.key(),work.key,p.id.to_string(),p.md5,p.created,p.md5.is_none() || p.created.is_none()],
        )?;
    }
    let floor = posts.last().map(|p| p.id);
    conn.execute(
        "UPDATE booru_scan_windows SET page=page+1, floor=COALESCE(?3,floor), listed=?4 WHERE booru=?1 AND window=?2",
        params![b.key(),work.key,floor,posts.is_empty()],
    )?;
    Ok(())
}

// A listing can omit media or tags we already know. Do not replace a
// richer cached record just to record that this window encountered it.
fn cache_if_needed(conn: &Connection, p: &BooruPost) -> Result<()> {
    let cached: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM booru_posts WHERE booru=?1 AND post_id=?2 AND NOT via_hydrus)",
        params![p.booru.key(), p.id],
        |r| r.get(0),
    )?;
    if !cached {
        boorus::save_post(conn, p, None)?;
    }
    Ok(())
}

fn ingest_day(conn: &Connection, b: Booru, work: &Work, posts: &[BooruPost], next: Option<&str>) -> Result<()> {
    for p in posts {
        if conn.execute(
            "INSERT INTO booru_scan_posts(booru,window,source_id,post_id,checked) VALUES (?1,?2,?3,?3,1)
            ON CONFLICT(booru,window,source_id) DO UPDATE SET checked=1
              WHERE checked=0 AND post_id=excluded.post_id",
            params![b.key(),work.key,p.id],
        )? == 0 {
            return Err(Error::other("Idol Complex repeated a post across pages; coverage is incomplete."));
        }
        cache_if_needed(conn, p)?;
    }
    let omitted: bool = next.is_none() && conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM booru_scan_posts WHERE booru=?1 AND window=?2 AND checked=0)",
        params![b.key(), work.key], |r| r.get(0),
    )?;
    conn.execute(
        "UPDATE booru_scan_windows SET page=page+1, listed=?3, cursor=?4,
           state=CASE WHEN ?5 THEN 'partial' WHEN ?3 THEN 'scanned' ELSE state END,
           checks=checks+CASE WHEN ?3 THEN 1 ELSE 0 END,
           empty_checks=empty_checks+CASE WHEN ?3 AND NOT EXISTS(SELECT 1 FROM booru_scan_posts WHERE booru=?1 AND window=?2) THEN 1 ELSE 0 END,
           problem=CASE WHEN ?5 THEN 'The new listing omitted previously seen posts; review this day manually or resume.' ELSE NULL END
           WHERE booru=?1 AND window=?2",
        params![b.key(), work.key, next.is_none() && !omitted, next, omitted],
    )?;
    Ok(())
}

async fn step(core: &Core, b: Booru, acct: &BooruAccount, work: &Work) -> Result<()> {
    if work.listed && b.key() == "sankaku" {
        let pending: Option<(String, String, i64)> = core
            .db
            .conn()?
            .query_row(
                "SELECT source_id,md5,created FROM booru_scan_posts
             WHERE booru=?1 AND window=?2 AND checked=0 ORDER BY source_id LIMIT 1",
                params![b.key(), work.key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((id, md5, created)) = pending {
            let v = boorus::complex_scan_page(
                &core.http,
                b,
                acct,
                &format!("md5:{md5}"),
                1,
                Some(30),
                false,
            )
            .await?;
            let post = match_legacy(&v, b, &md5, created)?;
            let mut conn = core.db.conn()?;
            let tx = conn.write_transaction()?;
            if same_step(&tx, b, work)? {
                if let Some(p) = &post {
                    cache_if_needed(&tx, p)?;
                }
                tx.execute("UPDATE booru_scan_posts SET checked=1, post_id=?4 WHERE booru=?1 AND window=?2 AND source_id=?3",
                    params![b.key(),work.key,id,post.map(|p|p.id)])?;
            }
            tx.commit()?;
        } else {
            core.db.conn()?.execute(
                "UPDATE booru_scan_windows SET state=CASE
                  WHEN EXISTS(SELECT 1 FROM booru_scan_posts WHERE booru=?1 AND window=?2 AND post_id IS NULL) THEN 'partial'
                  ELSE 'scanned' END,
                  checks=checks+CASE WHEN NOT EXISTS(SELECT 1 FROM booru_scan_posts WHERE booru=?1 AND window=?2 AND post_id IS NULL) THEN 1 ELSE 0 END,
                  empty_checks=empty_checks+CASE WHEN NOT EXISTS(SELECT 1 FROM booru_scan_posts WHERE booru=?1 AND window=?2) THEN 1 ELSE 0 END
                  WHERE booru=?1 AND window=?2 AND state='queued' AND queued_at=?3",
                params![b.key(),work.key,work.queued_at],
            )?;
        }
        return Ok(());
    }
    if work.page > MAX_PAGES {
        return Err(Error::other(
            "Stopped at the scan page limit. This window is not complete.",
        ));
    }
    let window = Window::parse(b.key(), &work.key, scan_today(Utc::now()))?;
    match window {
        Window::Ids { low, high } => {
            let value = boorus::complex_scan_page(
                &core.http, b, acct, &window.tag(&work.key), work.page, None, true,
            ).await?;
            let posts = legacy_page(&value, low, high, work.floor)?;
            let mut conn = core.db.conn()?;
            let tx = conn.write_transaction()?;
            if same_step(&tx, b, work)? {
                ingest_legacy(&tx, b, work, &posts)?;
            }
            tx.commit()?;
        }
        Window::Day { .. } => {
            // Restart incomplete numbered-page scans with a fresh cursor, but
            // retain old receipts: independently re-confirm every previously
            // seen post before marking the day scanned. Cached posts and
            // manual reviews are untouched.
            if work.page > 1 && work.cursor.is_none() {
                let mut conn = core.db.conn()?;
                let tx = conn.write_transaction()?;
                if same_step(&tx, b, work)? {
                    tx.execute("UPDATE booru_scan_posts SET checked=0 WHERE booru=?1 AND window=?2",
                        params![b.key(), work.key])?;
                    tx.execute("UPDATE booru_scan_windows SET page=1, listed=0, problem=NULL WHERE booru=?1 AND window=?2",
                        params![b.key(), work.key])?;
                }
                tx.commit()?;
                return Ok(());
            }
            let (posts, next) = browse_day(&core.http, b, acct, &work.key, work.cursor.as_deref()).await?;
            let mut conn = core.db.conn()?;
            let tx = conn.write_transaction()?;
            if same_step(&tx, b, work)? {
                ingest_day(&tx, b, work, &posts, next.as_deref())?;
            }
            tx.commit()?;
        }
    }
    Ok(())
}

pub(crate) async fn fill_step(core: &Core, b: Booru) -> Result<bool> {
    if !SITES.contains(&b.key()) {
        return Ok(false);
    }
    let Some(acct) = core.settings().boorus.cache_fill_account(b) else {
        return Ok(false);
    };
    let work = core
        .db
        .conn()?
        .query_row(
            "SELECT window,page,listed,floor,cursor,queued_at FROM booru_scan_windows
         WHERE booru=?1 AND state='queued' AND (?1!='idolcomplex' OR window<?2)
         ORDER BY queued_at DESC,length(window) DESC,window DESC LIMIT 1",
            params![b.key(),scan_today(Utc::now()).to_string()],
            |r| {
                Ok(Work {
                    key: r.get(0)?,
                    page: r.get(1)?,
                    listed: r.get(2)?,
                    floor: r.get(3)?,
                    cursor: r.get(4)?,
                    queued_at: r.get(5)?,
                })
            },
        )
        .optional()?;
    let Some(work) = work else { return Ok(false) };
    if let Err(error) = step(core, b, &acct, &work).await {
        if !matches!(error, Error::NetworkPaused) {
            // Keep the last committed cursor. The user can resume explicitly.
            core.db.conn()?.execute(
                "UPDATE booru_scan_windows SET state='partial',problem=?4
                 WHERE booru=?1 AND window=?2 AND page=?3 AND state='queued' AND queued_at=?5",
                params![b.key(), work.key, work.page, error.to_string(), work.queued_at],
            )?;
        }
        return Err(error);
    }
    Ok(true)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScanPost {
    source_id: String,
    post_id: Option<String>,
    checked: bool,
}

pub(crate) fn posts(
    core: &Core,
    board: &str,
    key: &str,
    after: Option<&str>,
) -> Result<Vec<ScanPost>> {
    board_for_scan(board)?;
    let conn = core.db.conn()?;
    let mut stmt = conn.prepare(
        "SELECT source_id, post_id, checked FROM booru_scan_posts
         WHERE booru=?1 AND window=?2 AND source_id>?3
         ORDER BY source_id LIMIT 100",
    )?;
    let posts = stmt
        .query_map(params![board, key, after.unwrap_or("")], |r| {
            Ok(ScanPost {
                source_id: r.get(0)?,
                post_id: r.get(1)?,
                checked: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(posts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unexpected_post_pages_fail_closed_without_echoing_site_data() {
        for (value, message) in [
            (Value::Null, "no JSON post list"),
            (json!("<html>private body</html>"), "a web page"),
            (json!({"error": "private body"}), "a JSON object"),
        ] {
            let err = rows(&value).unwrap_err().to_string();
            assert!(err.contains(message), "{err}");
            assert!(!err.contains("private body"));
            assert!(legacy_page(&value, 1, 500, None).is_err());
        }
        assert!(legacy_page(&json!([]), 1, 500, None).unwrap().is_empty());
    }

    #[test]
    fn bulk_windows_are_canonical_inclusive_and_bounded() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        assert_eq!(range_keys("sankaku","501","1501",today).unwrap(), ["501","1001","1501"]);
        assert_eq!(range_keys("sankaku","1","249501",today).unwrap().len(), 500);
        assert!(range_keys("sankaku","1","250001",today).is_err());
        assert!(range_keys("sankaku","1","500",today).is_err());
        assert!(range_keys("sankaku","0001","501",today).is_err());
        assert!(range_keys("sankaku","501","1",today).is_err());
        let leap = range_keys("idolcomplex","2024-01-01","2024-12-31",today).unwrap();
        assert_eq!(leap.len(), 366);
        assert_eq!(leap[59], "2024-02-29");
        assert_eq!(leap.last().unwrap(), "2024-12-31");
        assert_eq!(range_keys("idolcomplex","2025-01-01","2025-12-31",today).unwrap().len(), 365);
        assert!(range_keys("idolcomplex","2025-02-29","2025-03-01",today).is_err());
        assert!(range_keys("idolcomplex","2026-01-01","2026-12-21",today).is_err());
        assert!(range_keys("idolcomplex","2025-12-31","2025-01-01",today).is_err());
    }

    #[test]
    fn bulk_queue_keeps_existing_work_and_never_partially_enqueues() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&dir.path().join("bulk.db")).unwrap();
        let mut conn = db.conn().unwrap();
        let leap = range_keys("idolcomplex","2024-01-01","2024-12-31",today).unwrap();
        let tx = conn.transaction().unwrap();
        assert_eq!(queue_keys(&tx,"idolcomplex",&leap,100).unwrap(), 366);
        assert_eq!(queue_keys(&tx,"idolcomplex",&leap,101).unwrap(), 0);
        tx.commit().unwrap();
        assert_eq!(status_rows(&conn, "idolcomplex").unwrap().len(), 366);

        conn.execute_batch("INSERT INTO booru_scan_windows (booru,window,queued_at,state,page,listed,floor)
          VALUES ('sankaku','1',1,'scanned',9,1,2), ('sankaku','250001',1,'partial',4,1,250050);
          INSERT INTO booru_scan_posts(booru,window,source_id,md5,created,checked)
          VALUES ('sankaku','250001','250050','test',5,1);").unwrap();
        let initial = range_keys("sankaku","1","249501",today).unwrap();
        let tx = conn.transaction().unwrap();
        assert_eq!(queue_keys(&tx,"sankaku",&initial,101).unwrap(), 499);
        tx.commit().unwrap();
        let extra = range_keys("sankaku","250001","250501",today).unwrap();
        let tx = conn.transaction().unwrap();
        assert!(queue_keys(&tx,"sankaku",&extra,102).is_err());
        tx.rollback().unwrap();
        assert_eq!(conn.query_row("SELECT state FROM booru_scan_windows WHERE booru='sankaku' AND window='250001'",
            [], |r| r.get::<_, String>(0)).unwrap(), "partial");
        assert_eq!(conn.query_row("SELECT checked FROM booru_scan_posts WHERE booru='sankaku' AND window='250001'",
            [], |r| r.get::<_, i64>(0)).unwrap(), 1);

        let tx = conn.transaction().unwrap();
        assert_eq!(queue_keys(&tx,"sankaku",&extra[..1],103).unwrap(), 1);
        assert_eq!(queue_keys(&tx,"sankaku",&extra[..1],104).unwrap(), 0);
        tx.commit().unwrap();
        let saved: (i64, bool, i64, i64) = conn.query_row(
            "SELECT page,listed,floor,queued_at FROM booru_scan_windows WHERE booru='sankaku' AND window='250001'",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
        ).unwrap();
        assert_eq!(saved, (4, true, 250050, 103));
        assert_eq!(conn.query_row("SELECT checked FROM booru_scan_posts WHERE booru='sankaku' AND window='250001'",
            [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT state FROM booru_scan_windows WHERE booru='sankaku' AND window='1'",
            [], |r| r.get::<_, String>(0)).unwrap(), "scanned");
    }

    #[test]
    fn rescan_restarts_coverage_without_deleting_cached_posts_or_accepting_stale_work() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&dir.path().join("rescan.db")).unwrap();
        let mut conn = db.conn().unwrap();
        let b = Booru::parse("idolcomplex").unwrap();
        conn.execute_batch("INSERT INTO booru_scan_windows(booru,window,queued_at,state,page,listed,cursor)
          VALUES ('idolcomplex','2026-12-10',100,'scanned',8,1,'old-cursor');
          INSERT INTO booru_scan_posts(booru,window,source_id,post_id,checked)
          VALUES ('idolcomplex','2026-12-10','Abc1','Abc1',1);").unwrap();
        let post = canonical(&json!({"id":"Abc1","created_at":{"s":1796918752}}), b).unwrap();
        cache_if_needed(&conn, &post).unwrap();
        let tx = conn.transaction().unwrap();
        rescan_window(&tx, "idolcomplex", "2026-12-10", 100).unwrap();
        tx.commit().unwrap();
        let first = Work { key: "2026-12-10".into(), page: 1, listed: false, floor: None, cursor: None, queued_at: 101 };
        assert!(same_step(&conn, b, &first).unwrap());
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM booru_scan_posts", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM booru_posts", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
        let tx = conn.transaction().unwrap();
        rescan_window(&tx, "idolcomplex", "2026-12-10", 100).unwrap();
        tx.commit().unwrap();
        assert!(!same_step(&conn, b, &first).unwrap());
    }

    #[test]
    fn upload_day_eligibility_uses_a_single_absolute_cutoff() {
        for (instant, expected) in [
            ("2026-12-23T11:59:59Z", "2026-12-22"),
            ("2026-12-23T12:00:00Z", "2026-12-23"),
            ("2026-12-23T13:00:00+01:00", "2026-12-23"),
            ("2026-12-23T04:00:00-08:00", "2026-12-23"),
        ] {
            let now = DateTime::parse_from_rfc3339(instant).unwrap().with_timezone(&Utc);
            assert_eq!(scan_today(now).to_string(), expected);
        }
    }

    #[test]
    fn numeric_bounds_and_repeat_are_checked_before_advancing() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        assert_eq!(
            Window::parse("sankaku", "501", today).unwrap().tag("501"),
            "id_range:501..1000"
        );
        assert!(Window::parse("sankaku", "500", today).is_err());
        assert!(Window::parse("idolcomplex", "2026-12-21", today).is_err());
        assert!(Window::parse("idolcomplex", "2026-12-20", today).is_ok());
        let first = legacy_page(&json!([{"id":1000},{"id":960}]), 501, 1000, None).unwrap();
        assert_eq!(first.len(), 2);
        assert!(legacy_page(&json!([{"id":960}]), 501, 1000, Some(960)).is_err());
        assert!(legacy_page(&json!([{"id":500}]), 501, 1000, Some(960)).is_err());
        assert!(legacy_page(&json!({"message":"page limited"}), 501, 1000, None).is_err());
        assert!(legacy_page(&json!([]), 501, 1000, Some(960))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn legacy_lookup_requires_canonical_identity_at_the_same_timestamp() {
        let b = Booru::parse("sankaku").unwrap();
        let md5 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let a = json!({"id":"Abc1","md5":md5,"created_at":{"s":100}});
        let other = json!({"id":"Abc2","md5":md5,"created_at":{"s":105}});
        let duplicate = json!({"id":"Abc3","md5":md5,"created_at":{"s":100}});
        assert_eq!(
            match_legacy(&json!([a.clone(), other]), b, md5, 100)
                .unwrap()
                .unwrap()
                .id,
            "Abc1"
        );
        assert!(match_legacy(&json!([a, duplicate]), b, md5, 100)
            .unwrap()
            .is_none());
        assert!(match_legacy(
            &json!([{"id":42,"md5":md5,"created_at":{"s":100}}]),
            b,
            md5,
            100
        )
        .is_err());
    }

    #[test]
    fn manual_review_is_persistent_and_does_not_change_scan_progress() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("review.db");
        {
            let db = crate::db::Db::open(&path).unwrap();
            let conn = db.conn().unwrap();
            // Simulate an existing profile that predates manual review.
            conn.execute_batch("DROP TABLE booru_scan_manual_reviews;
                INSERT INTO booru_scan_windows(booru,window,queued_at,state,page,listed,floor,problem)
                 VALUES ('sankaku','1',1,'partial',3,1,92,'Resume later'),
                        ('sankaku','1001',1,'queued',2,0,1100,NULL),
                        ('sankaku','1501',1,'scanned',3,1,NULL,NULL);
                INSERT INTO booru_scan_posts(booru,window,source_id,post_id,checked)
                 VALUES ('sankaku','1','92','Abc1',1);").unwrap();
        }
        {
            let db = crate::db::Db::open(&path).unwrap();
            let conn = db.conn().unwrap();
            for key in ["1", "501", "1001", "1501"] {
                for _ in 0..2 {
                    set_manual_review(&conn, "sankaku", key, true, today, 2).unwrap();
                }
            }
            assert!(set_manual_review(&conn, "sankaku", "500", true, today, 2).is_err());
            assert!(set_manual_review(&conn, "idolcomplex", "2026-12-21", true, today, 2).is_err());
            assert!(set_manual_review(&conn, "danbooru", "1", true, today, 2).is_err());
            set_manual_review(&conn, "idolcomplex", "2026-12-20", true, today, 2).unwrap();
            assert_eq!(status_rows(&conn,"idolcomplex").unwrap().len(), 1);
        }
        let db = crate::db::Db::open(&path).unwrap();
        let conn = db.conn().unwrap();
        let rows = status_rows(&conn, "sankaku").unwrap();
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().all(|r| r.manual_reviewed));
        let partial = rows.iter().find(|r| r.key == "1").unwrap();
        assert_eq!((partial.state.as_str(), partial.page, partial.seen, partial.cached,
                    partial.problem.as_deref()), ("partial", 3, 1, 1, Some("Resume later")));
        assert!(rows.iter().any(|r| r.key == "501" && r.state == "unscanned" && r.seen == 0));
        assert!(rows.iter().any(|r| r.key == "1001" && r.state == "queued" && r.page == 2));
        assert!(rows.iter().any(|r| r.key == "1501" && r.state == "scanned"));
        for key in ["1", "501", "1001", "1501"] {
            set_manual_review(&conn, "sankaku", key, false, today, 3).unwrap();
        }
        let restored = status_rows(&conn, "sankaku").unwrap();
        assert_eq!(restored.len(), 3);
        assert!(restored.iter().all(|r| !r.manual_reviewed && r.key != "501"));
        let progress: (i64, bool, i64) = conn.query_row(
            "SELECT page,listed,floor FROM booru_scan_windows WHERE booru='sankaku' AND window='1'",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        ).unwrap();
        assert_eq!(progress, (3, true, 92));
    }

    #[test]
    fn day_cursor_cannot_mark_prior_numbered_receipts_complete_if_omitted() {
        let b = Booru::parse("idolcomplex").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&dir.path().join("scanned.db")).unwrap();
        let mut conn = db.conn().unwrap();
        conn.execute_batch("INSERT INTO booru_scan_windows(booru,window,queued_at) VALUES ('idolcomplex','2026-12-10',1);
            INSERT INTO booru_scan_posts(booru,window,source_id,post_id,checked) VALUES ('idolcomplex','2026-12-10','Abc1','Abc1',0);").unwrap();
        let work = Work { key: "2026-12-10".into(), page: 1, listed: false, floor: None, cursor: None, queued_at: 1 };
        let tx = conn.transaction().unwrap();
        ingest_day(&tx, b, &work, &[], None).unwrap();
        tx.commit().unwrap();
        assert_eq!(conn.query_row("SELECT state FROM booru_scan_windows", [], |r| r.get::<_, String>(0)).unwrap(), "partial");
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM booru_scan_posts", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn commits_unique_day_pages_and_marks_complete_only_after_end() {
        let b = Booru::parse("idolcomplex").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&dir.path().join("scanned.db")).unwrap();
        let mut conn = db.conn().unwrap();
        conn.execute("INSERT INTO booru_scan_windows(booru,window,queued_at) VALUES ('idolcomplex','2026-12-10',1)",[]).unwrap();
        let mut work = Work {
            key: "2026-12-10".into(),
            page: 1,
            listed: false,
            floor: None,
            cursor: None,
            queued_at: 1,
        };
        let post = canonical(&json!({"id":"Abc1","created_at":{"s":1796918752}}), b).unwrap();
        let tx = conn.transaction().unwrap();
        ingest_day(&tx, b, &work, &[post.clone()], Some("next-page")).unwrap();
        tx.commit().unwrap();
        assert!(!same_step(&conn, b, &work).unwrap());
        work.page = 2;
        work.cursor = Some("next-page".into());
        assert_eq!(conn.query_row("SELECT cursor FROM booru_scan_windows", [], |r| r.get::<_, String>(0)).unwrap(), "next-page");
        let tx = conn.transaction().unwrap();
        assert!(ingest_day(&tx, b, &work, &[post], Some("next-next")).is_err());
        tx.rollback().unwrap();
        assert!(same_step(&conn, b, &work).unwrap());
        let tx = conn.transaction().unwrap();
        ingest_day(&tx, b, &work, &[], None).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            conn.query_row("SELECT state FROM booru_scan_windows", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "scanned"
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM booru_posts", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
}
