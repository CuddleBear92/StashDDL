//! Saved, on-demand counts. Polling Settings never traverses the cache.
use std::collections::BTreeMap;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::{
    core::Core,
    error::{Error, Result},
};

const KEY: &str = "booru_cache_stats_v1";
static COUNTING: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HashCounts {
    pub unique_files: u64,
    pub posts_without_md5: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CacheCounts {
    pub posts: u64,
    pub hashes: HashCounts,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CacheSnapshot {
    pub counted_at: i64,
    pub total: CacheCounts,
    pub sites: BTreeMap<String, CacheCounts>,
}

pub(crate) fn read(core: &Core) -> Result<Option<CacheSnapshot>> {
    let raw = core.db.get_setting(KEY)?;
    Ok(raw
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok()))
}

fn count(conn: &Connection, counted_at: i64, mut progress: impl FnMut(u64)) -> Result<CacheSnapshot> {
    let mut st = conn.prepare(
        "SELECT CASE WHEN typeof(md5)='text' AND length(md5) = 32 AND md5 NOT GLOB '*[^0-9A-Fa-f]*'
                       THEN lower(md5) END AS hash, booru, COUNT(*)
         FROM booru_posts GROUP BY 1, 2 ORDER BY 1, 2",
    )?;
    let mut rows = st.query([])?;
    let mut snapshot = CacheSnapshot {
        counted_at,
        ..CacheSnapshot::default()
    };
    let mut last = [0; 32];
    let mut next_report = 100_000;
    while let Some(r) = rows.next()? {
        let board_value = r.get_ref(1)?;
        let board = board_value
            .as_str()
            .map_err(|_| Error::other("Invalid Booru key in the cache."))?;
        if !snapshot.sites.contains_key(board) {
            snapshot
                .sites
                .insert(board.to_owned(), CacheCounts::default());
        }
        let site = snapshot.sites.get_mut(board).unwrap();
        let posts = r.get::<_, i64>(2)? as u64;
        site.posts += posts;
        snapshot.total.posts += posts;
        if let Ok(hash) = r.get_ref(0)?.as_str() {
            site.hashes.unique_files += 1;
            if hash.as_bytes() != last {
                snapshot.total.hashes.unique_files += 1;
                last.copy_from_slice(hash.as_bytes());
            }
        } else {
            site.hashes.posts_without_md5 += posts;
            snapshot.total.hashes.posts_without_md5 += posts;
        }
        if snapshot.total.posts >= next_report {
            progress(snapshot.total.posts);
            next_report = snapshot.total.posts + 100_000;
        }
    }
    progress(snapshot.total.posts);
    Ok(snapshot)
}

pub(crate) fn recount(core: &Core) -> Result<CacheSnapshot> {
    let _lock = COUNTING
        .try_lock()
        .map_err(|_| Error::other("A Booru cache count is already running."))?;
    let _work = core
        .update_gate
        .begin_work()
        .ok_or_else(|| Error::other("An update is waiting."))?;
    let job = crate::activity::start("booru-cache-stats", "Counting Booru cache posts and files");
    job.detail("Reading and sorting local metadata");
    let counted_at = crate::db::now();
    let path = core
        .db
        .conn()?
        .path()
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| Error::other("Could not locate the Booru database."))?;
    let snapshot = {
        // Independent reader: spill the grouped sort to disk without
        // changing pooled connections or taking a SQLite write lock.
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "temp_store", 1)?;
        count(&conn, counted_at, |rows| {
            job.detail("Counting grouped posts");
            job.progress(rows, 0);
        })?
    };
    job.detail("Saving the count");
    core.db
        .set_setting(KEY, &serde_json::to_string(&snapshot)?)?;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    #[test]
    fn normalizes_md5s_and_deduplicates_across_boards_without_counting_missing_hashes() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE booru_posts(booru TEXT, md5 TEXT)")
            .unwrap();
        let a = "0123456789abcdef0123456789abcdef";
        let b = "fedcba9876543210fedcba9876543210";
        let upper = a.to_ascii_uppercase();
        for (site, hash) in [
            ("a", Some(a)),
            ("a", Some(upper.as_str())),
            ("b", Some(a)),
            ("b", Some(b)),
            ("b", Some("xyz")),
            ("a", None),
        ] {
            conn.execute(
                "INSERT INTO booru_posts VALUES (?1,?2)",
                params![site, hash],
            )
            .unwrap();
        }
        let mut progress = Vec::new();
        let got = count(&conn, 42, |posts| progress.push(posts)).unwrap();
        assert_eq!(progress.last(), Some(&6));
        assert_eq!(
            got.total,
            CacheCounts {
                posts: 6,
                hashes: HashCounts {
                    unique_files: 2,
                    posts_without_md5: 2
                }
            }
        );
        assert_eq!(got.sites["a"].hashes.unique_files, 1);
        assert_eq!(got.sites["b"].hashes.unique_files, 2);
        assert_eq!(
            serde_json::from_str::<CacheSnapshot>(&serde_json::to_string(&got).unwrap()).unwrap(),
            got
        );
    }
}
