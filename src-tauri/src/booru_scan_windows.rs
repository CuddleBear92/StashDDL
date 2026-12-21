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
                    .ok_or_else(|| Error::other("Choose a completed upload day (UTC)."))?;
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
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| Error::other("The site did not return a complete JSON post page."))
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScanRow {
    key: String,
    state: String,
    page: i64,
    seen: i64,
    cached: i64,
    problem: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScanStatus {
    enabled: bool,
    windows: Vec<ScanRow>,
}

pub(crate) fn status(core: &Core, board: &str) -> Result<ScanStatus> {
    let b = board_for_scan(board)?;
    let conn = core.db.conn()?;
    let mut stmt = conn.prepare(
        "SELECT w.window, w.state, w.page, COUNT(p.source_id), COUNT(p.post_id), w.problem
         FROM (SELECT * FROM booru_scan_windows WHERE booru=?1
               ORDER BY queued_at DESC,window DESC LIMIT 100) w LEFT JOIN booru_scan_posts p
           ON p.booru=w.booru AND p.window=w.window
         GROUP BY w.booru,w.window ORDER BY w.queued_at DESC,w.window DESC",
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
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let enabled = core.settings().boorus.cache_fill_account(b).is_some();
    Ok(ScanStatus { enabled, windows })
}

fn board_for_scan(board: &str) -> Result<Booru> {
    Booru::parse(board)
        .filter(|b| SITES.contains(&b.key()))
        .ok_or_else(|| Error::other("This site does not use cache scan windows."))
}

pub(crate) fn set_queued(core: &Core, board: &str, key: &str, queued: bool) -> Result<()> {
    let b = board_for_scan(board)?;
    if !queued {
        core.db.conn()?.execute(
            "UPDATE booru_scan_windows SET state='paused' WHERE booru=?1 AND window=?2 AND state='queued'",
            params![board, key],
        )?;
        return Ok(());
    }
    Window::parse(board, key, Utc::now().date_naive())?;
    if core.settings().boorus.cache_fill_account(b).is_none() {
        return Err(Error::other(
            "Enable background cache filling for this Booru first.",
        ));
    }
    let mut conn = core.db.conn()?;
    let tx = conn.write_transaction()?;
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM booru_scan_windows WHERE booru=?1 AND state='queued' AND window<>?2",
        params![board, key],
        |r| r.get(0),
    )?;
    if count >= 25 {
        return Err(Error::other("This site's queue is full (25 windows)."));
    }
    // A completed enumeration may have unresolved legacy IDs. Retry only
    // those mappings, not the legacy pages already read successfully.
    tx.execute(
        "UPDATE booru_scan_posts SET checked=0 WHERE booru=?1 AND window=?2 AND post_id IS NULL AND md5 IS NOT NULL AND created IS NOT NULL
         AND EXISTS(SELECT 1 FROM booru_scan_windows WHERE booru=?1 AND window=?2 AND state='partial' AND listed=1)",
        params![board,key],
    )?;
    tx.execute(
        "INSERT INTO booru_scan_windows(booru,window,queued_at) VALUES (?1,?2,?3)
         ON CONFLICT(booru,window) DO UPDATE SET state='queued', problem=NULL, queued_at=excluded.queued_at
         WHERE state NOT IN ('scanned','queued')",
        params![board,key,crate::db::now()],
    )?;
    tx.commit()?;
    Ok(())
}

struct Work {
    key: String,
    page: i64,
    listed: bool,
    floor: Option<i64>,
}

fn same_step(conn: &Connection, b: Booru, work: &Work) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM booru_scan_windows WHERE booru=?1 AND window=?2 AND page=?3 AND state='queued')",
        params![b.key(),work.key,work.page], |r| r.get(0),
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

fn ingest_day(conn: &Connection, b: Booru, work: &Work, posts: &[BooruPost]) -> Result<()> {
    for p in posts {
        if conn.execute(
            "INSERT OR IGNORE INTO booru_scan_posts(booru,window,source_id,post_id,checked) VALUES (?1,?2,?3,?3,1)",
            params![b.key(),work.key,p.id],
        )? == 0 {
            return Err(Error::other("Idol Complex repeated a post across pages; coverage is incomplete."));
        }
        cache_if_needed(conn, p)?;
    }
    conn.execute(
        "UPDATE booru_scan_windows SET page=page+1, listed=?3,
           state=CASE WHEN ?3 THEN 'scanned' ELSE state END WHERE booru=?1 AND window=?2",
        params![b.key(), work.key, posts.is_empty()],
    )?;
    Ok(())
}

async fn step(core: &Core, b: Booru, acct: &BooruAccount, work: &Work) -> Result<()> {
    if work.listed {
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
                  ELSE 'scanned' END WHERE booru=?1 AND window=?2 AND state='queued'",
                params![b.key(),work.key],
            )?;
        }
        return Ok(());
    }
    if work.page > MAX_PAGES {
        return Err(Error::other(
            "Stopped at the scan page limit. This window is not complete.",
        ));
    }
    let window = Window::parse(b.key(), &work.key, Utc::now().date_naive())?;
    let legacy = matches!(window, Window::Ids { .. });
    let value = boorus::complex_scan_page(
        &core.http,
        b,
        acct,
        &window.tag(&work.key),
        work.page,
        None,
        legacy,
    )
    .await?;
    let mut conn = core.db.conn()?;
    let tx = conn.write_transaction()?;
    if same_step(&tx, b, work)? {
        match window {
            Window::Ids { low, high } => {
                ingest_legacy(&tx, b, work, &legacy_page(&value, low, high, work.floor)?)?
            }
            Window::Day { start, end } => {
                let posts = rows(&value)?
                    .iter()
                    .map(|row| {
                        let post = canonical(row, b)?;
                        if !post.created.is_some_and(|t| (start..end).contains(&t)) {
                            return Err(Error::other(
                                "Idol Complex returned a post outside the requested UTC day.",
                            ));
                        }
                        Ok(post)
                    })
                    .collect::<Result<Vec<_>>>()?;
                ingest_day(&tx, b, work, &posts)?;
            }
        }
    }
    tx.commit()?;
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
            "SELECT window,page,listed,floor FROM booru_scan_windows
         WHERE booru=?1 AND state='queued' ORDER BY queued_at DESC,window DESC LIMIT 1",
            [b.key()],
            |r| {
                Ok(Work {
                    key: r.get(0)?,
                    page: r.get(1)?,
                    listed: r.get(2)?,
                    floor: r.get(3)?,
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
                 WHERE booru=?1 AND window=?2 AND page=?3 AND state='queued'",
                params![b.key(), work.key, work.page, error.to_string()],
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
        };
        let post = canonical(&json!({"id":"Abc1","created_at":{"s":1796918752}}), b).unwrap();
        let tx = conn.transaction().unwrap();
        ingest_day(&tx, b, &work, &[post.clone()]).unwrap();
        tx.commit().unwrap();
        assert!(!same_step(&conn, b, &work).unwrap());
        work.page = 2;
        let tx = conn.transaction().unwrap();
        assert!(ingest_day(&tx, b, &work, &[post]).is_err());
        tx.rollback().unwrap();
        assert!(same_step(&conn, b, &work).unwrap());
        let tx = conn.transaction().unwrap();
        ingest_day(&tx, b, &work, &[]).unwrap();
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
