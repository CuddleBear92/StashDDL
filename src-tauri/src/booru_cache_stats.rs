//! Saved, on-demand counts. Polling Settings never traverses the cache.
use std::collections::BTreeMap;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::{
    core::Core,
    error::{Error, Result},
};

const KEY: &str = "booru_cache_stats_v1";
const LIVE_KEY: &str = "booru_cache_stats_live_v1";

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
    #[serde(default)]
    pub live: bool,
    pub total: CacheCounts,
    pub sites: BTreeMap<String, CacheCounts>,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Delta {
    posts: i64,
    files: i64,
    missing: i64,
}

type Deltas = BTreeMap<String, Delta>;

#[derive(Serialize, Deserialize)]
struct Baseline {
    snapshot: CacheSnapshot,
    marker: Deltas,
}

fn installed(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='booru_cache_count_deltas')",
        [],
        |row| row.get(0),
    )
}

fn install_tracking(conn: &Connection) -> rusqlite::Result<()> {
    fn event(row: &str, posts: i64, exclude: &str, global: &str) -> String {
        format!(include_str!("booru_cache_live.sql"),
            row = row, posts = posts, exclude = exclude, global = global)
    }
    let inserted = event("NEW", 1, "NEW.rowid", "1");
    let deleted = event("OLD", -1, "NULL", "1");
    let changed = "lower(OLD.md5) IS NOT lower(NEW.md5)";
    let remove_old = event("OLD", -1, "NULL", changed);
    let add_new = event("NEW", 1, "NEW.rowid", changed);
    // The existing MD5 index covers canonical values. This small partial
    // index keeps legacy case variants exact without another full index.
    // Keep all triggers attached to booru_posts so its existing compactor
    // can capture, drop and restore them along with the table.
    conn.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS booru_posts_live_legacy_md5
             ON booru_posts (lower(md5)) WHERE md5 <> lower(md5);
         CREATE TABLE IF NOT EXISTS booru_cache_count_deltas (
             booru TEXT PRIMARY KEY NOT NULL, posts INTEGER NOT NULL,
             files INTEGER NOT NULL, missing INTEGER NOT NULL
         ) WITHOUT ROWID;
         CREATE TRIGGER IF NOT EXISTS booru_cache_count_insert AFTER INSERT ON booru_posts BEGIN
             {inserted}
         END;
         CREATE TRIGGER IF NOT EXISTS booru_cache_count_delete AFTER DELETE ON booru_posts BEGIN
             {deleted}
         END;
         CREATE TRIGGER IF NOT EXISTS booru_cache_count_update AFTER UPDATE OF booru, md5 ON booru_posts
         WHEN OLD.booru <> NEW.booru OR {changed} BEGIN
             {remove_old}
             {add_new}
         END;"
    ))
}

fn deltas(conn: &Connection) -> rusqlite::Result<Deltas> {
    let mut stmt = conn.prepare("SELECT booru, posts, files, missing FROM booru_cache_count_deltas")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get(0)?,
            Delta { posts: row.get(1)?, files: row.get(2)?, missing: row.get(3)? },
        ))
    })?;
    rows.collect()
}

fn merge_deltas(mut baseline: Baseline, current: Deltas) -> Option<CacheSnapshot> {
    // These are signed, cumulative changes. A recount and its marker are
    // read from one WAL snapshot, so even manual writes during a recount
    // are reflected exactly once after it finishes.
    for (board, after) in current {
        let before = baseline.marker.get(&board).copied().unwrap_or_default();
        let target = if board.is_empty() {
            &mut baseline.snapshot.total
        } else {
            baseline.snapshot.sites.entry(board).or_default()
        };
        target.posts = target.posts.checked_add_signed(after.posts.checked_sub(before.posts)?)?;
        target.hashes.unique_files = target.hashes.unique_files
            .checked_add_signed(after.files.checked_sub(before.files)?)?;
        target.hashes.posts_without_md5 = target.hashes.posts_without_md5
            .checked_add_signed(after.missing.checked_sub(before.missing)?)?;
    }
    baseline.snapshot.sites.retain(|_, counts| counts.posts > 0);
    baseline.snapshot.live = true;
    Some(baseline.snapshot)
}

fn saved_setting<T: serde::de::DeserializeOwned>(conn: &Connection, key: &str) -> Result<Option<T>> {
    let raw = conn.query_row("SELECT value FROM settings WHERE key=?1", [key], |row| {
        row.get::<_, String>(0)
    }).optional()?;
    Ok(raw.and_then(|json| serde_json::from_str(&json).ok()))
}

pub(crate) fn read(core: &Core) -> Result<Option<CacheSnapshot>> {
    let mut conn = core.db.conn()?;
    let tx = conn.transaction()?;
    if let Some(baseline) = saved_setting::<Baseline>(&tx, LIVE_KEY)? {
        if installed(&tx)? {
            if let Some(snapshot) = merge_deltas(baseline, deltas(&tx)?) {
                return Ok(Some(snapshot));
            }
        }
    }
    saved_setting(&tx, KEY)
}

fn count(conn: &Connection, counted_at: i64, mut progress: impl FnMut(u64)) -> Result<CacheSnapshot> {
    let mut st = conn.prepare(
        "SELECT CASE WHEN typeof(md5)='text' AND length(md5) = 32 AND length(CAST(md5 AS BLOB)) = 32 AND md5 NOT GLOB '*[^0-9A-Fa-f]*'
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
    job.detail("Waiting for background cache fill");
    let _fill_pause = crate::booru_fill::pause_for_recount();
    let path = {
        let mut conn = core.db.conn()?;
        if !installed(&conn)? {
            job.detail("Preparing live count tracking");
            let tx = conn.write_transaction()?;
            install_tracking(&tx)?;
            // A database rebuilt by an older client may have copied settings
            // without copying the optional tracking schema and counters.
            tx.execute("DELETE FROM settings WHERE key=?1", [LIVE_KEY])?;
            tx.commit()?;
        }
        conn.path()
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| Error::other("Could not locate the Booru database."))?
    };
    job.detail("Reading and sorting local metadata");
    let baseline = {
        let mut conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "temp_store", 1)?;
        let tx = conn.transaction()?;
        let marker = deltas(&tx)?;
        let snapshot = count(&tx, crate::db::now(), |rows| {
            job.detail("Counting grouped posts");
            job.progress(rows, 0);
        })?;
        Baseline { snapshot, marker }
    };
    job.detail("Saving the count");
    let mut conn = core.db.conn()?;
    let tx = conn.write_transaction()?;
    for (key, value) in [
        (KEY, serde_json::to_string(&baseline.snapshot)?),
        (LIVE_KEY, serde_json::to_string(&baseline)?),
    ] {
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
    }
    let snapshot = merge_deltas(baseline, deltas(&tx)?)
        .ok_or_else(|| Error::other("The live count could not be reconciled."))?;
    tx.commit()?;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    #[test]
    fn live_deltas_match_recount_across_wal_writes_reopen_and_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.db");
        let mut writer = Connection::open(&path).unwrap();
        writer.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE booru_posts(booru TEXT, post_id TEXT, md5 TEXT, PRIMARY KEY(booru, post_id));
             CREATE INDEX booru_posts_md5 ON booru_posts(md5);",
        ).unwrap();
        let hash = "0123456789abcdef0123456789abcdef";
        let other = "1123456789abcdef0123456789abcdef";
        let uppercase = hash.to_ascii_uppercase();
        writer.execute("INSERT INTO booru_posts VALUES ('a','1',?1),('a','2',NULL)", [&uppercase]).unwrap();
        install_tracking(&writer).unwrap();
        let mut reader = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let tx = reader.transaction().unwrap();
        let marker = deltas(&tx).unwrap(); // Anchor the recount before later writes.
        writer.execute("INSERT INTO booru_posts VALUES ('b','1',?1)", [hash]).unwrap();
        writer.execute("UPDATE booru_posts SET md5=?1 WHERE post_id='2'", [other]).unwrap();
        writer.execute("UPDATE booru_posts SET booru='c' WHERE booru='a' AND post_id='1'", []).unwrap();
        writer.execute("DELETE FROM booru_posts WHERE booru='b'", []).unwrap();
        {
            let rolled_back = writer.transaction().unwrap();
            rolled_back.execute("INSERT INTO booru_posts VALUES ('c','3','bad')", []).unwrap();
        }
        let snapshot = count(&tx, 42, |_| {}).unwrap();
        assert_eq!(snapshot.total.posts, 2);
        assert_eq!(snapshot.total.hashes.unique_files, 1);
        tx.commit().unwrap();
        drop(writer);
        let reopened = Connection::open(&path).unwrap();
        let updated = merge_deltas(Baseline { snapshot, marker }, deltas(&reopened).unwrap()).unwrap();
        let mut expected = count(&reopened, 42, |_| {}).unwrap();
        expected.live = true;
        assert_eq!(updated, expected);
        assert_eq!(updated.total.hashes.unique_files, 2);
        assert_eq!(updated.total.hashes.posts_without_md5, 0);
    }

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
