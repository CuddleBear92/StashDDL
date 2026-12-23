//! Inspect holes in the local cache only. Absence is not evidence of a
//! downloadable, hidden, deleted, or even allocated post.
use std::{io::{BufWriter, Write}, path::Path, sync::Mutex};

use r2d2_sqlite::rusqlite::Connection;
use serde::Serialize;

use crate::boorus::{Booru, Family};
use crate::error::{Error, Result};

const PAGE_SIZE: usize = 100;
const CLIPBOARD_LIMIT: u64 = 2 * 1024 * 1024;
const FILE_LIMIT: u64 = 512 * 1024 * 1024;
// Serialize expensive scans without making a second request wait in a worker.
// One scan takes O(posts) memory (8 bytes per numeric ID before allocator slack).
static SCAN: Mutex<()> = Mutex::new(());

fn supported(b: Booru) -> bool {
    b.family() != Family::Sankaku && b.def().group.is_none()
}

pub fn sites() -> Vec<String> {
    Booru::all()
        .iter()
        .copied()
        .filter(|&b| supported(b))
        .map(|b| b.key().to_owned())
        .collect()
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GapRange {
    start_id: String,
    end_id: String,
    checks: i64,
    empty_checks: i64,
    last_checked: Option<i64>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GapPage {
    ranges: Vec<GapRange>,
    next_after_id: Option<String>,
    missing_count: String,
    coverage: Vec<CoverageSpan>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct CoverageSpan {
    start_id: String,
    end_id: String,
    cached_count: String,
    missing_count: String,
}

fn coverage_spans(ids: &[u64]) -> Vec<CoverageSpan> {
    let (Some(&first), Some(&last)) = (ids.first(), ids.last()) else { return vec![] };
    // About 500k IDs per row for ordinary libraries; bounded even for
    // sparse or very large (u64) IDs. Include empty interior spans.
    let width = (last - first + 1).div_ceil(200).max(500_000);
    let mut spans = Vec::new();
    let mut low = first;
    let mut offset = 0;
    loop {
        let high = low.saturating_add(width - 1).min(last);
        let cached = ids[offset..].partition_point(|&id| id <= high);
        offset += cached;
        spans.push(CoverageSpan {
            start_id: low.to_string(),
            end_id: high.to_string(),
            cached_count: cached.to_string(),
            missing_count: (high - low + 1 - cached as u64).to_string(),
        });
        if high == last { break; }
        low = high + 1;
    }
    spans
}

fn positive_id(value: &str) -> Option<u64> {
    if !value
        .as_bytes()
        .first()
        .is_some_and(|&b| (b'1'..=b'9').contains(&b))
        || !value.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    value.parse().ok()
}

fn sorted_ids(conn: &Connection, key: &str, after: Option<u64>) -> Result<Vec<u64>> {
    let mut ids = {
        // This projection and site equality are covered by the existing
        // (booru, post_id) primary-key index. Do not read post payloads.
        let mut query = conn.prepare("SELECT post_id FROM booru_posts WHERE booru = ?1")?;
        let mut rows = query.query([key])?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next()? {
            let value = row.get_ref(0)?;
            if let Ok(value) = value.as_str() {
                if let Some(id) =
                    positive_id(value).filter(|&id| after.is_none_or(|after| id >= after))
                {
                    ids.push(id);
                }
            }
        }
        ids
    };
    ids.sort_unstable();
    Ok(ids)
}

fn scan_page(conn: &Connection, key: &str, after: Option<u64>) -> Result<GapPage> {
    let ids = sorted_ids(conn, key, after)?;
    let mut page = page_from_sorted(&ids, PAGE_SIZE);
    if after.is_none() {
        page.coverage = coverage_spans(&ids);
    }
    // Some test/legacy IDs exceed SQLite's signed numeric range. Such IDs
    // cannot have a queued audit; do not coerce them or invent history.
    let mut history = conn.prepare("SELECT COALESCE(SUM(checks),0),COALESCE(SUM(empty_checks),0),MAX(last_checked)
        FROM booru_gap_audit_history WHERE booru=?1 AND low_id<=?2 AND high_id>=?3")?;
    for gap in &mut page.ranges {
        if let (Ok(lo), Ok(hi)) = (gap.start_id.parse::<i64>(),gap.end_id.parse::<i64>()) {
            (gap.checks,gap.empty_checks,gap.last_checked) = history.query_row(r2d2_sqlite::rusqlite::params![key,lo,hi],
                |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        }
    }
    Ok(page)
}

fn missing_ranges(ids: &[u64]) -> impl Iterator<Item = (u64, u64)> + '_ {
    ids.windows(2).filter_map(|pair| {
        let (a, b) = (pair[0], pair[1]);
        (b - a > 1).then(|| (a + 1, b - 1))
    })
}

fn missing_count(ids: &[u64]) -> u64 {
    missing_ranges(ids).map(|(low, high)| high - low + 1).sum()
}

fn page_from_sorted(ids: &[u64], limit: usize) -> GapPage {
    let mut page = GapPage {
        ranges: Vec::new(),
        next_after_id: None,
        missing_count: missing_count(ids).to_string(),
        coverage: Vec::new(),
    };
    let mut last_upper = None;
    for (low, high) in missing_ranges(ids) {
        if page.ranges.len() == limit {
            page.next_after_id = last_upper.map(|id: u64| id.to_string());
            break;
        }
        page.ranges.push(GapRange {
            start_id: low.to_string(),
            end_id: high.to_string(),
            checks: 0, empty_checks: 0, last_checked: None,
        });
        // The next scan starts at this known post, retaining a real left
        // boundary. Never infer a gap at a fabricated or now-deleted cursor.
        last_upper = Some(high + 1);
    }
    page
}

fn board(booru: &str) -> Result<Booru> {
    Booru::all()
        .iter()
        .copied()
        .find(|&b| b.key() == booru && supported(b))
        .ok_or_else(|| Error::other("this booru does not have a numeric cache-gap view"))
}

pub fn page(conn: &Connection, booru: &str, after_id: Option<&str>) -> Result<GapPage> {
    let b = board(booru)?;
    let after = after_id
        .map(|id| positive_id(id).ok_or_else(|| Error::other("invalid cache-gap cursor")))
        .transpose()?;
    let _guard = SCAN
        .try_lock()
        .map_err(|_| Error::other("a cache-gap scan is already running"))?;
    scan_page(conn, b.key(), after)
}

fn write_gaps(
    out: &mut impl Write, ids: &[u64], urls: bool, post_url: impl Fn(&str) -> String,
) -> std::io::Result<()> {
    if !urls { out.write_all(b"[")?; }
    let mut first = true;
    for (low, high) in missing_ranges(ids) {
        for id in low..=high {
            if urls {
                writeln!(out, "{}", post_url(&id.to_string()))?;
            } else {
                if !first { out.write_all(b",")?; }
                write!(out, "{id}")?;
                first = false;
            }
        }
    }
    if !urls { out.write_all(b"]")?; }
    Ok(())
}

pub fn export(
    db: &crate::db::Db, booru: &str, urls: bool, expected_count: &str, path: Option<&Path>,
) -> Result<Option<String>> {
    let b = board(booru)?;
    let _guard = SCAN.try_lock().map_err(|_| Error::other("a cache-gap scan is already running"))?;
    let ids = {
        let conn = db.conn()?;
        sorted_ids(&conn, b.key(), None)?
    };
    let count = missing_count(&ids);
    if count.to_string() != expected_count {
        return Err(Error::other("the gap count changed; refresh gaps before exporting"));
    }
    // Bound output before writing. A bogus provider ID must not lead to a
    // massive allocation or fill a drive. One line/token per ID.
    let bytes_per_id = if urls { b.post_url("18446744073709551615").len() as u64 + 1 } else { 21 };
    let estimate = count.saturating_mul(bytes_per_id).saturating_add(2);
    if let Some(path) = path {
        if estimate > FILE_LIMIT {
            return Err(Error::other("the estimated export exceeds the 512 MiB file limit"));
        }
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| Error::other("choose a destination folder"))?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        {
            let mut out = BufWriter::new(tmp.as_file_mut());
            write_gaps(&mut out, &ids, urls, |id| b.post_url(id))?;
            out.flush()?;
        }
        tmp.persist_noclobber(path)
            .map_err(|e| Error::other(format!("could not save export: {}; choose a new file name", e.error)))?;
        Ok(None)
    } else {
        if estimate > CLIPBOARD_LIMIT {
            return Err(Error::other("too many gaps to copy to the clipboard; use Save as .txt"));
        }
        let mut out = Vec::new();
        write_gaps(&mut out, &ids, urls, |id| b.post_url(id))?;
        String::from_utf8(out).map(Some).map_err(|e| Error::other(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_keeps_exact_digits_and_is_not_limited_to_the_first_page() {
        let mut out = Vec::new();
        let ids: Vec<_> = (0..=110).map(|i| 9_007_199_254_740_992 + i * 2).collect();
        assert_eq!(page_from_sorted(&ids, PAGE_SIZE).ranges.len(), 100);
        assert_eq!(missing_count(&ids), 110);
        write_gaps(&mut out, &ids, false, |_| unreachable!()).unwrap();
        let json = String::from_utf8(out).unwrap();
        assert!(json.starts_with("[9007199254740993,9007199254740995,"));
        assert!(json.ends_with(",9007199254741211]"));
        assert_eq!(json.split(',').count(), 110);
        for pattern in ["https://a.example/posts/", "https://b.example/post?id="] {
            let mut out = Vec::new();
            write_gaps(&mut out, &[4, 6, 8], true, |id| format!("{pattern}{id}")).unwrap();
            assert_eq!(String::from_utf8(out).unwrap(), format!("{pattern}5\n{pattern}7\n"));
        }
        let mut out = Vec::new();
        write_gaps(&mut out, &[1], false, |_| unreachable!()).unwrap();
        assert_eq!(out, b"[]");
    }

    #[test]
    fn export_checks_snapshot_count_and_does_not_overwrite_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&dir.path().join("fixture.db")).unwrap();
        db.conn().unwrap().execute_batch(
            "INSERT INTO booru_posts(booru, post_id, url, fetched_at) VALUES ('danbooru','4','',0), ('danbooru','8','',0)"
        ).unwrap();
        assert_eq!(export(&db, "danbooru", false, "3", None).unwrap().as_deref(), Some("[5,6,7]"));
        assert!(export(&db, "danbooru", false, "4", None).is_err());
        let file = dir.path().join("gaps.txt");
        assert_eq!(export(&db, "danbooru", true, "3", Some(&file)).unwrap(), None);
        let contents = std::fs::read_to_string(&file).unwrap();
        assert_eq!(contents.lines().count(), 3);
        assert!(contents.lines().next().unwrap().ends_with("/posts/5"));
        assert!(export(&db, "danbooru", false, "3", Some(&file)).is_err());
        assert_eq!(std::fs::read_to_string(file).unwrap(), contents);
    }

    #[test]
    fn cache_gap_scan_is_site_scoped_exact_and_bounded_by_present_ids() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE booru_posts(booru TEXT, post_id TEXT, PRIMARY KEY(booru, post_id));
            CREATE TABLE booru_gap_audit_history(booru TEXT, low_id INTEGER, high_id INTEGER, checks INTEGER, empty_checks INTEGER, last_checked INTEGER);
            INSERT INTO booru_posts VALUES
                ('x','3'),('x','4'),('x','10'),('x','12'),('x','0'),('x','009'),
                ('x','6x'),('x','+6'),('y','9'),('high','9007199254740992'),
                ('high','9007199254740995'),('high','18446744073709551616');",
        )
        .unwrap();
        let g = |start: &str, end: &str| GapRange {
            start_id: start.into(),
            end_id: end.into(),
            checks: 0, empty_checks: 0, last_checked: None,
        };
        assert_eq!(
            scan_page(&conn, "x", None).unwrap().ranges,
            [g("5", "9"), g("11", "11")]
        );
        assert_eq!(
            scan_page(&conn, "x", Some(10)).unwrap().ranges,
            [g("11", "11")]
        );
        assert_eq!(scan_page(&conn, "y", None).unwrap().ranges, []);
        assert_eq!(
            scan_page(&conn, "high", None).unwrap().ranges,
            [g("9007199254740993", "9007199254740994")]
        );
        let near_max = page_from_sorted(&[u64::MAX - 3, u64::MAX - 1, u64::MAX], 100);
        assert_eq!(
            near_max.ranges,
            [g("18446744073709551613", "18446744073709551613")]
        );
    }

    #[test]
    fn coverage_includes_empty_interior_spans_and_exact_counts() {
        let spans = coverage_spans(&[1, 2, 1_000_001, 1_000_002]);
        assert_eq!(spans.len(), 3);
        assert_eq!((&*spans[0].start_id, &*spans[0].end_id, &*spans[0].cached_count, &*spans[0].missing_count),
            ("1", "500000", "2", "499998"));
        assert_eq!((&*spans[1].cached_count, &*spans[1].missing_count), ("0", "500000"));
        assert_eq!((&*spans[2].cached_count, &*spans[2].missing_count), ("2", "0"));
        let huge = coverage_spans(&[1, u64::MAX]);
        assert!(huge.len() <= 200);
        assert_eq!(huge.last().unwrap().end_id, u64::MAX.to_string());
        assert_eq!(huge.iter().map(|s| s.cached_count.parse::<u64>().unwrap()).sum::<u64>(), 2);
        assert!(coverage_spans(&[]).is_empty());
    }

    #[test]
    fn cursor_is_only_present_when_another_range_exists() {
        let ids = [10, 12, 21, 24, 25, 30];
        let first = page_from_sorted(&ids, 2);
        assert_eq!(first.next_after_id.as_deref(), Some("21"));
        let rest = page_from_sorted(&ids[2..], 2);
        assert_eq!(rest.next_after_id, None);
        assert_eq!(rest.ranges.len(), 2);
        assert_eq!(rest.ranges[0].start_id, "22");
    }
}
