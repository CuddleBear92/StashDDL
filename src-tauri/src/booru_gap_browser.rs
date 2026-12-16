//! Inspect holes in the local cache only. Absence is not evidence of a
//! downloadable, hidden, deleted, or even allocated post.
use std::sync::Mutex;

use r2d2_sqlite::rusqlite::Connection;
use serde::Serialize;

use crate::boorus::{Booru, Family};
use crate::error::{Error, Result};

const PAGE_SIZE: usize = 100;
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
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GapPage {
    ranges: Vec<GapRange>,
    next_after_id: Option<String>,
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

fn scan_page(conn: &Connection, key: &str, after: Option<u64>) -> Result<GapPage> {
    let ids = {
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
    Ok(group_page(ids, PAGE_SIZE))
}

fn group_page(mut ids: Vec<u64>, limit: usize) -> GapPage {
    ids.sort_unstable();
    let mut page = GapPage {
        ranges: Vec::new(),
        next_after_id: None,
    };
    let mut last_upper = None;
    for pair in ids.windows(2) {
        let (prev, next) = (pair[0], pair[1]);
        if next - prev <= 1 {
            continue;
        }
        if page.ranges.len() == limit {
            page.next_after_id = last_upper.map(|id: u64| id.to_string());
            break;
        }
        page.ranges.push(GapRange {
            start_id: (prev + 1).to_string(),
            end_id: (next - 1).to_string(),
        });
        // The next scan starts at this known post, retaining a real left
        // boundary. Never infer a gap at a fabricated or now-deleted cursor.
        last_upper = Some(next);
    }
    page
}

pub fn page(conn: &Connection, booru: &str, after_id: Option<&str>) -> Result<GapPage> {
    let b = Booru::all()
        .iter()
        .copied()
        .find(|&b| b.key() == booru && supported(b))
        .ok_or_else(|| Error::other("this booru does not have a numeric cache-gap view"))?;
    let after = after_id
        .map(|id| positive_id(id).ok_or_else(|| Error::other("invalid cache-gap cursor")))
        .transpose()?;
    let _guard = SCAN
        .try_lock()
        .map_err(|_| Error::other("a cache-gap scan is already running"))?;
    scan_page(conn, b.key(), after)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_gap_scan_is_site_scoped_exact_and_bounded_by_present_ids() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE booru_posts(booru TEXT, post_id TEXT, PRIMARY KEY(booru, post_id));
            INSERT INTO booru_posts VALUES
                ('x','3'),('x','4'),('x','10'),('x','12'),('x','0'),('x','009'),
                ('x','6x'),('x','+6'),('y','9'),('high','9007199254740992'),
                ('high','9007199254740995'),('high','18446744073709551616');",
        )
        .unwrap();
        let g = |start: &str, end: &str| GapRange {
            start_id: start.into(),
            end_id: end.into(),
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
        let near_max = group_page(vec![u64::MAX, u64::MAX - 3, u64::MAX - 1], 100);
        assert_eq!(
            near_max.ranges,
            [g("18446744073709551613", "18446744073709551613")]
        );
    }

    #[test]
    fn cursor_is_only_present_when_another_range_exists() {
        let ids = vec![30, 10, 12, 21, 25, 24];
        let first = group_page(ids.clone(), 2);
        assert_eq!(first.next_after_id.as_deref(), Some("21"));
        let rest = group_page(ids.into_iter().filter(|&id| id >= 21).collect(), 2);
        assert_eq!(rest.next_after_id, None);
        assert_eq!(rest.ranges.len(), 2);
        assert_eq!(rest.ranges[0].start_id, "22");
    }
}
