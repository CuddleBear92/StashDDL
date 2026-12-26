use std::path::{Path, PathBuf};
use std::sync::Arc;

use r2d2::{Pool, PooledConnection};
use r2d2_sqlite::rusqlite::{self, params, OptionalExtension};
use r2d2_sqlite::SqliteConnectionManager;

use crate::error::Result;

/// A pooled connection that notes where it was taken: one kept for long
/// (others may be waiting for it) is logged with that place when it's
/// handed back.
pub struct Conn {
    inner: PooledConnection<SqliteConnectionManager>,
    at: std::time::Instant,
    caller: &'static std::panic::Location<'static>,
    hold: u64,
}

impl std::ops::Deref for Conn {
    type Target = PooledConnection<SqliteConnectionManager>;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl std::ops::DerefMut for Conn {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl Conn {
    /// For transactions that read before writing: take the write lock before
    /// opening a snapshot. A deferred snapshot that becomes stale cannot
    /// become a writer, regardless of busy_timeout.
    pub(crate) fn write_transaction(&mut self) -> rusqlite::Result<rusqlite::Transaction<'_>> {
        self.inner.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        crate::activity::db_returned(self.hold);
        let held = self.at.elapsed();
        if held > std::time::Duration::from_secs(3) {
            log::warn!("database connection held {:.1} s by {}", held.as_secs_f64(), self.caller);
        }
    }
}

/// Connections in the pool. Background work (downloads, Hydrus, scans)
/// can take many at once; the pages need some left over.
const POOL_SIZE: u32 = 32;

const SCHEMA: &str = include_str!("schema.sql");
const SCHEMA_VERSION: i64 = 33;

const PRAGMAS: &str = "
    PRAGMA journal_mode = WAL;
    PRAGMA synchronous = NORMAL;
    PRAGMA foreign_keys = ON;
    PRAGMA busy_timeout = 10000;
    PRAGMA temp_store = MEMORY;
    PRAGMA cache_size = -16000;
    PRAGMA mmap_size = 268435456;
    PRAGMA journal_size_limit = 67108864;
";

/// SQL functions the queries use. `dl_source(url, site)`: where a queued
/// file downloads from: an external host ("mega"), a booru, or the post's
/// site's own servers (see `sources::source_of`).
pub(crate) fn add_functions(c: &rusqlite::Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    c.create_scalar_function(
        "dl_source",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let url: String = ctx.get(0)?;
            let site: String = ctx.get(1)?;
            Ok(crate::sources::source_of(&url, &site))
        },
    )
}

#[cfg(test)]
mod function_tests {
    #[test]
    fn dl_source_is_where_the_file_comes_from() {
        let c = super::rusqlite::Connection::open_in_memory().unwrap();
        super::add_functions(&c).unwrap();
        let src = |u: &str| -> String { c.query_row("SELECT dl_source(?1, 'kemono')", [u], |r| r.get(0)).unwrap() };
        assert_eq!(src("https://mega.nz/file/abc#key"), "mega");
        assert_eq!(src("https://n4.kemono.cr/data/aa/bb/x.png"), "kemono");
    }
}

#[derive(Clone)]
pub struct Db {
    pool: Pool<SqliteConnectionManager>,
    path: Arc<PathBuf>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Self::open_for_maintenance(path)?;
        db.migrate()?;
        Ok(db)
    }

    pub(crate) fn open_for_maintenance(path: &Path) -> Result<Self> {
        let manager = SqliteConnectionManager::file(path).with_init(|c| {
            c.execute_batch(PRAGMAS)?;
            add_functions(c)
        });
        let pool = Pool::builder()
            .max_size(POOL_SIZE)
            .min_idle(Some(4))
            .connection_timeout(std::time::Duration::from_secs(60))
            .build(manager)?;
        Ok(Db { pool, path: Arc::new(path.to_owned()) })
    }

    /// The exporter has its own single-job gate. Keep its potentially
    /// lengthy scans off the foreground pool, initialising the same SQLite
    /// policy without running migrations or creating another database.
    pub(crate) fn export_connection(&self) -> Result<rusqlite::Connection> {
        let conn = rusqlite::Connection::open_with_flags(
            self.path.as_path(), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.execute_batch(PRAGMAS)?;
        add_functions(&conn)?;
        Ok(conn)
    }

    #[track_caller]
    pub fn conn(&self) -> Result<Conn> {
        let caller = std::panic::Location::caller();
        let asked = std::time::Instant::now();
        crate::activity::db_wait(true);
        let got = self.pool.get();
        crate::activity::db_wait(false);
        let inner = got.map_err(|e| {
            let s = self.pool.state();
            log::warn!("no free database connection for {caller} ({} in use): {e}", s.connections - s.idle_connections);
            e
        })?;
        let waited = asked.elapsed();
        if waited > std::time::Duration::from_secs(2) {
            log::warn!("waited {:.1} s for a database connection at {caller}", waited.as_secs_f64());
        }
        let hold = crate::activity::db_taken(caller);
        Ok(Conn { inner, at: std::time::Instant::now(), caller, hold })
    }

    /// Copy the write-ahead log (`stashddl.db-wal`) into the database.
    /// `truncate` also empties the log file, which needs a moment with no
    /// one reading: it waits up to `wait_ms` for that, else copies what it
    /// can. Returns (log pages, pages copied).
    pub fn checkpoint(&self, truncate: bool, wait_ms: u32) -> Result<(i64, i64)> {
        let c = self.conn()?;
        c.execute_batch(&format!("PRAGMA busy_timeout = {wait_ms};"))?;
        let mode = if truncate { "TRUNCATE" } else { "PASSIVE" };
        let r = c.query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |r| {
            Ok((r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
        });
        let _ = c.execute_batch("PRAGMA busy_timeout = 10000;");
        Ok(r?)
    }

    /// Keep the log small while the app runs: what's in it is copied into
    /// the database every few minutes without waiting for readers or
    /// blocking writers. SQLite reuses checkpointed space; trim on exit.
    pub fn spawn_checkpoints(&self) {
        let db = self.clone();
        std::thread::spawn(move || {
            loop {
                match db.checkpoint(false, 0) {
                    Ok((log, done)) => log::debug!("database checkpoint: {done}/{log} pages"),
                    Err(e) => log::info!("database checkpoint: {e}"),
                }
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        });
    }

    fn migrate(&self) -> Result<()> {
        let conn = self.conn()?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        conn.execute_batch(SCHEMA)?;
        add_typed_column_if_missing(&conn, "booru_scan_windows", "cursor", "TEXT")?;
        add_typed_column_if_missing(&conn, "booru_gap_audit_queue", "matched", "INTEGER")?;
        add_typed_column_if_missing(&conn, "booru_scan_windows", "checks", "INTEGER NOT NULL DEFAULT 0")?;
        add_typed_column_if_missing(&conn, "booru_scan_windows", "empty_checks", "INTEGER NOT NULL DEFAULT 0")?;
        // Preserve the single pending range from the unpublished prototype.
        // Move and remove it atomically so completed work cannot reappear.
        if conn.query_row("SELECT EXISTS(SELECT 1 FROM booru_gap_audit)", [], |r| r.get::<_, bool>(0))? {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch("INSERT OR IGNORE INTO booru_gap_audit_queue(booru, low_id, high_id, cursor)
                SELECT booru, low_id, high_id, cursor FROM booru_gap_audit;
                DELETE FROM booru_gap_audit;")?;
            tx.commit()?;
        }

        if version < 2 {
            // v2: build the library from downloads that already finished, so
            // nothing downloaded before the library existed is forgotten.
            conn.execute_batch(
                "INSERT OR IGNORE INTO library_files
                   (site, service, creator_id, post_id, url, dest, name, sha256, size, completed_at)
                 SELECT site, service, creator_id, post_id, url, dest, name, sha256, total_bytes, updated_at
                 FROM downloads WHERE status = 'done';
                 INSERT OR IGNORE INTO library_posts (site, service, creator_id, post_id, file_count, updated_at)
                 SELECT site, service, creator_id, post_id, COUNT(*), MAX(updated_at)
                 FROM downloads GROUP BY site, service, creator_id, post_id;",
            )?;
        }
        if version < 3 {
            // v3: lower-quality fallbacks (cum.st video variants).
            //   downloads.fallbacks     JSON list of {url, label, size} to try if the original fails
            //   *.quality               NULL = original, else e.g. "720p"
            //   *.original_url          the original file a lower-quality copy stands in for
            for (table, column) in [
                ("downloads", "fallbacks"),
                ("downloads", "quality"),
                ("downloads", "original_url"),
                ("library_files", "quality"),
                ("library_files", "original_url"),
            ] {
                add_column_if_missing(&conn, table, column)?;
            }
        }
        if version < 4 && version > 0 {
            // v4: MEGA folders listed before files with several share keys
            // were read correctly may be missing files; list them again.
            conn.execute(
                "DELETE FROM external_links WHERE link LIKE 'https://mega.nz/%'",
                [],
            )?;
        }
        if version < 5 {
            // v5: per-creator "skip RedGifs copies".
            let exists = conn
                .prepare("SELECT 1 FROM pragma_table_info('creator_prefs') WHERE name = 'skip_redgifs_copies'")?
                .exists([])?;
            if !exists {
                conn.execute_batch(
                    "ALTER TABLE creator_prefs ADD COLUMN skip_redgifs_copies INTEGER NOT NULL DEFAULT 0",
                )?;
            }
        }
        if version < 6 {
            // v6: library_files.extracted_to, the folder an archive was
            // extracted into (also its `dest` once the archive is deleted).
            add_column_if_missing(&conn, "library_files", "extracted_to")?;
        }
        if version < 7 {
            // v7: files from an earlier version of a post (the revision id);
            // they don't count towards the post being complete.
            add_column_if_missing(&conn, "downloads", "revision")?;
            add_column_if_missing(&conn, "library_files", "revision")?;
        }
        if version < 8 {
            // v8: downloads.via, the site a file came from when another
            // site's copy of the post was used (load sharing).
            add_column_if_missing(&conn, "downloads", "via")?;
        }
        if version < 9 {
            // v9: each file's MD5 (given by Gofile, else worked out on
            // download).
            add_column_if_missing(&conn, "downloads", "md5")?;
            add_column_if_missing(&conn, "library_files", "md5")?;
        }
        if version < 10 {
            // v10: hydrus_creator_tags.hydrus_name, a creator's `creator:`
            // name in Hydrus (the target of their siblings).
            add_column_if_missing(&conn, "hydrus_creator_tags", "hydrus_name")?;
        }
        if version < 11 {
            // v11: posts without a publish date sort by the date a mirror
            // added them, not as the oldest.
            conn.execute(
                "UPDATE posts SET published = COALESCE(json_extract(data, '$.added'), 0)
                 WHERE published = 0",
                [],
            )?;
        }
        if version < 12 {
            // v12: when a file host says a file was uploaded to it.
            add_typed_column_if_missing(&conn, "downloads", "uploaded", "INTEGER")?;
            add_typed_column_if_missing(&conn, "library_files", "uploaded", "INTEGER")?;
        }
        if version < 13 {
            // v13: when a favorite was first seen (the sites don't say when
            // it was favorited).
            add_typed_column_if_missing(&conn, "site_favorites", "first_seen", "INTEGER")?;
        }
        if version < 14 {
            // v14: version rules' tiers (markers downloaded together).
            add_column_if_missing(&conn, "version_rules", "joined")?;
        }
        add_typed_column_if_missing(&conn, "downloads", "preserve_existing", "INTEGER NOT NULL DEFAULT 0")?;
        // Version rules that look in descriptions too.
        add_typed_column_if_missing(&conn, "version_rules", "in_text", "INTEGER NOT NULL DEFAULT 0")?;
        if version < 15 {
            // v15: the library is the record of what's on disk, so reading it
            // never touches the download folder (slow on a NAS).
            //   missing_at   when the file was found gone (NULL: on disk)
            //   checked_at   when the file was last looked at on disk
            //   width, height, duration_ms   read from the file itself
            for column in ["missing_at", "checked_at", "width", "height", "duration_ms"] {
                add_typed_column_if_missing(&conn, "library_files", column, "INTEGER")?;
            }
        }
        if version < 16 {
            // v16: a creator's Hydrus config per client ({client id: config
            // id}, "default" for the client's default config).
            add_column_if_missing(&conn, "hydrus_creator_tags", "presets")?;
        }
        if version < 17 {
            // v17: Pawchive has SubscribeStar creators too. Earlier versions
            // noted them as "not on Pawchive" (and Pawchive's as "not on
            // Kemono") without asking: look again.
            conn.execute(
                "DELETE FROM creator_links WHERE other_id IS NULL AND service = 'subscribestar'
                   AND (site = 'pawchive' OR other_site = 'pawchive')",
                [],
            )?;
        }
        // Boorus: whether a booru post's file is downloaded (by its MD5).
        conn.execute_batch("CREATE INDEX IF NOT EXISTS library_files_md5 ON library_files (md5)")?;
        for column in ["sha256", "hidden", "preview_url", "sample_url"] {
            add_column_if_missing(&conn, "booru_posts", column)?;
        }
        add_typed_column_if_missing(&conn, "booru_posts", "tags_ids", "BLOB")?;
        if version < 21 {
            // Replace the old conflict policy without reading or repacking posts.
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(
                "DROP TRIGGER IF EXISTS booru_pack_tags_insert;
                 DROP TRIGGER IF EXISTS booru_pack_tags_update;",
            )?;
            tx.execute_batch(crate::booru_tag_store::SCHEMA)?;
            tx.commit()?;
        } else {
            conn.execute_batch(crate::booru_tag_store::SCHEMA)?;
        }
        add_typed_column_if_missing(&conn, "booru_creators", "indexed_at", "INTEGER")?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS booru_posts_sha256 ON booru_posts (sha256);
             CREATE INDEX IF NOT EXISTS booru_creator_posts_post ON booru_creator_posts (booru, post_id);",
        )?;
        // A blacklisted booru post blocks its file (by MD5) on every booru.
        add_column_if_missing(&conn, "booru_blocked", "md5")?;
        // Blocked files by MD5 too (boorus give that one): learned when a
        // copy is downloaded, so every booru blocks it before downloading.
        add_column_if_missing(&conn, "blocked_files", "md5")?;
        // Whether the booru's MD5 matched its file once downloaded (1), or not (0).
        add_column_if_missing(&conn, "booru_posts", "md5_ok")?;
        conn.execute_batch(crate::mirror_store::SCHEMA)?;
        if version < 33 {
            // Derive missing Paheal thumbnails when reading instead of
            // scanning and updating every Paheal post on every launch.
            conn.execute_batch("DROP VIEW IF EXISTS booru_posts_read;")?;
        }
        crate::booru_url_store::install(&conn)?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS booru_posts_hash_mismatches ON booru_posts (md5)
             WHERE md5_ok = 0 AND sha256 IS NOT NULL AND md5 IS NOT NULL;"
        )?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS booru_blocked_md5 ON booru_blocked (md5);
             CREATE INDEX IF NOT EXISTS downloads_md5 ON downloads (md5);
             -- Files found by their SHA-256 (booru posts, the rings, Hydrus).
             CREATE INDEX IF NOT EXISTS library_files_sha256 ON library_files (sha256);
             CREATE INDEX IF NOT EXISTS blocked_files_md5 ON blocked_files (md5);
             -- Each creator's stored posts change count: kept stats (below)
             -- know when they're out of date.
             CREATE TABLE IF NOT EXISTS posts_gen (
               site TEXT NOT NULL, service TEXT NOT NULL, creator_id TEXT NOT NULL,
               gen INTEGER NOT NULL,
               PRIMARY KEY (site, service, creator_id)
             ) WITHOUT ROWID;
             -- My creators' stats per row (service + member list), with what
             -- they were worked out from.
             CREATE TABLE IF NOT EXISTS group_stats (
               service TEXT NOT NULL, members TEXT NOT NULL,
               sig TEXT NOT NULL, stats TEXT NOT NULL, updated_at INTEGER NOT NULL,
               PRIMARY KEY (service, members)
             ) WITHOUT ROWID;
             -- The Downloaded page's sorted lists, per filter, with what they
             -- were built from.
             CREATE TABLE IF NOT EXISTS library_lists (
               query TEXT PRIMARY KEY, sig TEXT NOT NULL, list TEXT NOT NULL, saved_at INTEGER NOT NULL
             );",
        )?;
        if version < 18 {
            // v18: booru tags and links go to Hydrus with the file's own
            // metadata: send it again for the files that have booru posts.
            conn.execute_batch(
                "UPDATE hydrus_sync SET meta_version = 0 WHERE state = 'done' AND library_id IN
                   (SELECT l.id FROM library_files l WHERE l.post_id LIKE 'booru-%'
                      OR EXISTS (SELECT 1 FROM booru_posts b WHERE (l.md5 IS NOT NULL AND b.md5 = l.md5)
                                                           OR (l.sha256 IS NOT NULL AND b.sha256 = l.sha256)))",
            )?;
        }
        if version < 19 {
            // v19: files that file rules skip go on the blacklist; done once
            // for the rules saved before (see `sync_all_rule_blocks`).
            conn.execute_batch("CREATE TABLE IF NOT EXISTS rule_blocks_pending (x INTEGER); INSERT INTO rule_blocks_pending VALUES (1);")?;
        }
        if version < 20 {
            // Only existing mismatches need new Hydrus metadata, not the whole library.
            conn.execute_batch(
                "UPDATE hydrus_sync SET meta_version = 0 WHERE state = 'done' AND library_id IN (
                    SELECT f.id FROM booru_posts b CROSS JOIN library_files f ON f.sha256 = b.sha256
                    WHERE b.md5_ok = 0 AND b.sha256 IS NOT NULL AND b.md5 IS NOT NULL
                      AND f.md5 IS NOT NULL AND b.md5 != f.md5
                 );"
            )?;
        }
        if version < 22 {
            add_typed_column_if_missing(&conn, "archive_files", "mtime_ns", "INTEGER")?;
        }
        if version < 28 {
            add_column_if_missing(&conn, "archive_files", "md5")?;
        }
        if version < 29 {
            add_typed_column_if_missing(&conn, "preview_posts", "download_pending", "INTEGER NOT NULL DEFAULT 0")?;
            // Recover previously missed upgrades only for posts already requested
            // while this download-enabled follow existed, never the whole archive.
            conn.execute_batch("UPDATE preview_posts AS v SET download_pending=1
                WHERE v.origin='site' AND v.resolved_at IS NOT NULL
                  AND EXISTS(SELECT 1 FROM subscriptions s WHERE s.site=v.site AND s.service=v.service
                    AND s.creator_id=v.creator_id AND s.auto_download=1 AND s.created_at<=v.resolved_at)
                  AND EXISTS(SELECT 1 FROM library_posts l WHERE l.site=v.site AND l.service=v.service
                    AND l.creator_id=v.creator_id AND l.post_id=v.post_id)")?;
        }

        if version < 24 {
            add_typed_column_if_missing(&conn, "library_files", "extracted_missing_at", "INTEGER")?;
        }
        conn.execute_batch("CREATE INDEX IF NOT EXISTS library_files_recent
             ON library_files (completed_at DESC, id DESC) WHERE missing_at IS NULL;
             CREATE INDEX IF NOT EXISTS library_archives_recent
             ON library_files (completed_at DESC, id DESC) WHERE extracted_to IS NOT NULL AND extracted_missing_at IS NULL;")?;
        crate::booru_share::install_contribution_tracking(&conn)?;
        if version < SCHEMA_VERSION {
            conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
        }
        // Anything left "active" by a crash or hard exit goes back in the queue.
        conn.execute(
            "UPDATE downloads SET status = 'queued' WHERE status = 'active'",
            [],
        )?;
        // MEGA files that failed for a passing reason (quota, busy, dropped
        // connections) are waited for now: back in the queue.
        conn.execute(
            "UPDATE downloads SET status = 'queued', attempts = 0, next_attempt_at = 0
             WHERE status = 'failed' AND url LIKE 'https://mega.nz/%'
               AND COALESCE(error, '') NOT LIKE '%file was removed%'
               AND COALESCE(error, '') NOT LIKE '%taken down or blocked%'
               AND COALESCE(error, '') NOT LIKE '%not found%'",
            [],
        )?;
        Ok(())
    }

    // ---- key/value settings -------------------------------------------------

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn()?
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn()?.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ---- HTTP response cache -------------------------------------------------

    /// Returns (body, fetched_at) for a cached response.
    pub fn cache_get(&self, key: &str) -> Result<Option<(Vec<u8>, i64)>> {
        let packed = packed_cache_key(key);
        let hit = self.conn()?.prepare_cached(
            "SELECT key, body, fetched_at FROM http_cache WHERE key IN (?1, ?2)
             ORDER BY fetched_at DESC, key = ?2 DESC LIMIT 1",
        )?.query_row(params![key, packed], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, i64>(2)?))
        }).optional()?;
        let Some((stored_key, body, fetched)) = hit else { return Ok(None) };
        if stored_key == key {
            return Ok(Some((body, fetched)));
        }
        if let Some(decoded) = decode_cache_body(body) {
            return Ok(Some((decoded, fetched)));
        }
        // A damaged compressed response is just a cache miss, or the
        // legacy copy can still be used. Do not log URLs or bodies.
        log::warn!("could not decode a cached HTTP response");
        Ok(self.conn()?.prepare_cached("SELECT body, fetched_at FROM http_cache WHERE key = ?1")?
            .query_row([key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?)
    }

    pub fn cache_put(&self, key: &str, body: &[u8]) -> Result<()> {
        let key = packed_cache_key(key);
        let body = encode_cache_body(body);
        // This cache is recoverable. A successful fetch must not wait
        // behind a writer (or a full pool) just to keep a reusable copy.
        let Some(c) = self.pool.try_get() else { return Ok(()) };
        let timeout = c.query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))?;
        c.busy_timeout(std::time::Duration::ZERO)?;
        let saved = (|| {
            c.prepare_cached(
                "INSERT INTO http_cache (key, body, fetched_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET body = excluded.body, fetched_at = excluded.fetched_at",
            )?
            .execute(params![key, body, now()])
        })();
        c.busy_timeout(std::time::Duration::from_millis(timeout as u64))?;
        match saved {
            Ok(_) => Ok(()),
            Err(ref e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn cache_prune(&self, older_than_secs: i64) -> Result<usize> {
        let cutoff = now() - older_than_secs;
        let mut after: Option<String> = None;
        let mut removed = 0;
        loop {
            let c = self.conn()?;
            // Find a bounded batch without holding SQLite's write lock.
            let keys = {
                let mut st = c.prepare_cached(if after.is_some() {
                    "SELECT key FROM http_cache WHERE fetched_at < ?1 AND key > ?2 ORDER BY key LIMIT 128"
                } else {
                    "SELECT key FROM http_cache WHERE fetched_at < ?1 ORDER BY key LIMIT 128"
                })?;
                let rows = if let Some(after) = &after {
                    st.query_map(params![cutoff, after], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                } else {
                    st.query_map([cutoff], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                rows
            };
            let Some(last) = keys.last() else { break };
            // An entry refreshed since the scan must survive.
            removed += c.execute(
                "DELETE FROM http_cache WHERE key IN (SELECT value FROM json_each(?1)) AND fetched_at < ?2",
                params![serde_json::to_string(&keys)?, cutoff],
            )?;
            after = Some(last.clone());
        }
        Ok(removed)
    }
}

fn packed_cache_key(key: &str) -> String {
    // Old clients only look up the unprefixed key, so a downgrade won't
    // mistake packed data for JSON or HTML. Both keys age out as before.
    format!("packed-v1|{key}")
}

fn encode_cache_body(body: &[u8]) -> Vec<u8> {
    use std::io::Write;
    if body.len() >= 1024 {
        let mut encoder = flate2::write::GzEncoder::new(vec![1], flate2::Compression::fast());
        if encoder.write_all(body).is_ok() {
            if let Ok(packed) = encoder.finish() {
                if packed.len() < body.len() {
                    return packed;
                }
            }
        }
    }
    let mut raw = Vec::with_capacity(body.len() + 1);
    raw.push(0);
    raw.extend_from_slice(body);
    raw
}

fn decode_cache_body(mut body: Vec<u8>) -> Option<Vec<u8>> {
    use std::io::Read;
    match body.first()? {
        0 => {
            body.remove(0);
            Some(body)
        }
        1 => {
            let mut decoder = flate2::read::GzDecoder::new(&body[1..]);
            let mut out = Vec::new();
            decoder.read_to_end(&mut out).ok()?;
            Some(out)
        }
        _ => None,
    }
}

/// `ALTER TABLE … ADD COLUMN` (TEXT) unless the column already exists.
fn add_column_if_missing(conn: &Conn, table: &str, column: &str) -> Result<()> {
    add_typed_column_if_missing(conn, table, column, "TEXT")
}

fn add_typed_column_if_missing(conn: &Conn, table: &str, column: &str, ty: &str) -> Result<()> {
    let exists = conn
        .prepare(&format!(
            "SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1"
        ))?
        .exists([column])?;
    if !exists {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {ty}"))?;
    }
    Ok(())
}

pub(crate) fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked))
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Helper for `rusqlite` row closures that read a JSON column.
pub fn json_col<T: serde::de::DeserializeOwned>(s: String) -> rusqlite::Result<T> {
    serde_json::from_str(&s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_old_tag_triggers_without_repacking() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("test.db");
        let save = "INSERT INTO booru_posts (booru,post_id,url,tags,fetched_at)
                    VALUES ('site','1','https://example.org/posts/1',?1,0)
                    ON CONFLICT (booru,post_id) DO UPDATE
                    SET tags=excluded.tags, tags_ids=NULL";
        {
            let db = Db::open(&path).unwrap();
            let c = db.conn().unwrap();
            c.execute(save, [r#"["shared","old"]"#]).unwrap();
            crate::booru_tag_store::repack(&c, false).unwrap();
            c.execute_batch(
                "DROP TRIGGER booru_pack_tags_insert;
                 DROP TRIGGER booru_pack_tags_update;
                 PRAGMA user_version = 20;",
            )
            .unwrap();
            let old_schema = crate::booru_tag_store::SCHEMA
                .replace("INSERT INTO booru_tag_names(name)", "INSERT OR IGNORE INTO booru_tag_names(name)")
                .replace("\n        ON CONFLICT(name) DO NOTHING", "");
            c.execute_batch(&old_schema).unwrap();
            assert!(c.execute(save, [r#"["shared","new"]"#]).is_err());
        }
        {
            let db = Db::open(&path).unwrap();
            let c = db.conn().unwrap();
            let read_tags = || {
                c.query_row("SELECT tags FROM booru_post_tags_read", [], |r| r.get::<_, String>(0))
                    .unwrap()
            };
            assert_eq!(read_tags(), r#"["shared","old"]"#);
            c.execute(save, [r#"["shared","new"]"#]).unwrap();
            assert_eq!(read_tags(), r#"["shared","new"]"#);
        }
    }

    #[test]
    fn paheal_thumbnail_fallback_does_not_rewrite_cached_posts_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let md5 = "0123456789abcdef0123456789abcdef";
        {
            let db = Db::open(&path).unwrap();
            let c = db.conn().unwrap();
            c.execute("INSERT INTO booru_posts(booru,post_id,md5,url,fetched_at) VALUES ('paheal','1',?1,'fixture',1),('danbooru','2',?1,'fixture',1)", [md5]).unwrap();
            c.execute_batch("DROP VIEW booru_posts_read;
                CREATE VIEW booru_posts_read AS SELECT * FROM booru_posts;
                PRAGMA user_version=32;
                CREATE TABLE changed_posts(n INTEGER);
                CREATE TRIGGER changed_preview AFTER UPDATE OF preview_url ON booru_posts BEGIN INSERT INTO changed_posts VALUES(1); END;").unwrap();
        }
        let db = Db::open(&path).unwrap();
        let c = db.conn().unwrap();
        let preview = |id: &str| c.query_row("SELECT preview_url FROM booru_posts_read WHERE post_id=?1", [id], |r| r.get::<_,Option<String>>(0)).unwrap();
        assert_eq!(preview("1"), Some(format!("https://r34t.paheal.net/01/23/{md5}")));
        assert_eq!(preview("2"), None);
        assert_eq!(c.query_row("SELECT COUNT(*) FROM changed_posts", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
        c.execute("UPDATE booru_posts SET preview_url='existing' WHERE post_id='1'", []).unwrap();
        assert_eq!(preview("1").as_deref(), Some("existing"));
    }

    /// Upgrading a v1 database copies finished downloads into the library.
    #[test]
    fn migrates_finished_downloads_into_library() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("test.db");
        {
            let db = Db::open(&path).unwrap();
            let c = db.conn().unwrap();
            c.execute_batch(
                "INSERT INTO downloads (site, service, creator_id, creator_name, post_id, url, dest, name, total_bytes, status, created_at, updated_at)
                 VALUES ('cumst','onlyfans','c','C','p1','u1','/x/1','1.jpg',10,'done',1,1),
                        ('cumst','onlyfans','c','C','p1','u2','/x/2','2.jpg',10,'failed',1,1);
                 DELETE FROM library_files; DELETE FROM library_posts;
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let c = db.conn().unwrap();
        let files: i64 = c
            .query_row("SELECT COUNT(*) FROM library_files", [], |r| r.get(0))
            .unwrap();
        let count: i64 = c
            .query_row(
                "SELECT file_count FROM library_posts WHERE post_id = 'p1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let v: i64 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!((files, count, v), (1, 2, SCHEMA_VERSION));
        drop(c);
    }
}

#[cfg(test)]
mod checkpoint_tests {
    #[test]
    fn read_before_write_uses_a_current_snapshot() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("test.db");
        {
            let db = super::Db::open(&path).unwrap();
            let mut cache = db.conn().unwrap();
            let mut follow = db.conn().unwrap();
            cache.execute_batch("CREATE TABLE cache_probe (value INTEGER); INSERT INTO cache_probe VALUES (0);").unwrap();

            // An unrelated follow write makes a deferred cache snapshot stale.
            let stale = cache.transaction().unwrap();
            assert_eq!(stale.query_row("SELECT value FROM cache_probe", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
            follow.execute(
                "INSERT INTO subscriptions (site, service, creator_id, name, created_at)
                 VALUES ('kemono', 'patreon', 'synthetic', 'Synthetic', 1)", [],
            ).unwrap();
            let err = stale.execute("UPDATE cache_probe SET value = 1", []).unwrap_err();
            assert_eq!(err.sqlite_error().unwrap().extended_code, super::rusqlite::ffi::SQLITE_BUSY_SNAPSHOT);
            stale.rollback().unwrap();

            let fresh = cache.write_transaction().unwrap();
            assert_eq!(fresh.query_row("SELECT COUNT(*) FROM subscriptions", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
            let reader = follow.transaction().unwrap();
            assert_eq!(reader.query_row("SELECT value FROM cache_probe", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
            fresh.execute("UPDATE cache_probe SET value = 1", []).unwrap();
            fresh.commit().unwrap(); // Readers do not have to finish first.
            reader.commit().unwrap();
            assert_eq!(follow.query_row("SELECT value FROM cache_probe", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        }
    }

    #[test]
    fn http_cache_compresses_new_bodies_and_reads_legacy_entries() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("test.db");
        {
            let db = super::Db::open(&path).unwrap();
            let key = "kemono|0|https://example.com/fixture";
            let legacy = br#"{"old":true}"#;
            db.conn().unwrap().execute(
                "INSERT INTO http_cache (key, body, fetched_at) VALUES (?1, ?2, 0)",
                super::params![key, legacy.as_slice()],
            ).unwrap();
            assert_eq!(db.cache_get(key).unwrap().unwrap().0, legacy);
            let body = br#"{"service":"fixture","avatar":"https://example.com/media","tags":["one","two"]}"#.repeat(1000);
            db.cache_put(key, &body).unwrap();
            let encoded: Vec<u8> = db.conn().unwrap().query_row(
                "SELECT body FROM http_cache WHERE key = ?1",
                [super::packed_cache_key(key)],
                |r| r.get(0),
            ).unwrap();
            assert_eq!(encoded[0], 1);
            assert!(encoded.len() < body.len() / 4);
            assert_eq!(db.cache_get(key).unwrap().unwrap().0, body);
            // An old client still reads valid raw data, never a payload header.
            let old_app: Vec<u8> = db.conn().unwrap().query_row(
                "SELECT body FROM http_cache WHERE key = ?1", [key], |r| r.get(0)
            ).unwrap();
            assert_eq!(old_app, legacy);
            // A broken compressed entry can fall back to legacy data.
            db.conn().unwrap().execute("UPDATE http_cache SET body = X'01FF' WHERE key = ?1", [super::packed_cache_key(key)]).unwrap();
            assert_eq!(db.cache_get(key).unwrap().unwrap().0, legacy);
        }
    }

    #[test]
    fn http_cache_does_not_fail_a_fetch_when_a_writer_is_busy() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("test.db");
        {
            let db = super::Db::open(&path).unwrap();
            db.cache_put("fixture", b"old").unwrap();
            let mut c = db.conn().unwrap();
            let writer = c.write_transaction().unwrap();
            db.cache_put("fixture", b"new").unwrap();
            assert_eq!(db.cache_get("fixture").unwrap().unwrap().0, b"old");
            writer.commit().unwrap();
            db.cache_put("fixture", b"new").unwrap();
            assert_eq!(db.cache_get("fixture").unwrap().unwrap().0, b"new");
        }
    }

    #[test]
    fn http_cache_prune_removes_multiple_batches_without_touching_fresh_entries() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("test.db");
        {
            let db = super::Db::open(&path).unwrap();
            db.conn().unwrap().execute(
                "WITH RECURSIVE rows(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM rows WHERE n < 299)
                 INSERT INTO http_cache (key, body, fetched_at) SELECT printf('%03d', n), X'00', 0 FROM rows",
                [],
            ).unwrap();
            db.cache_put("100-live", b"fresh").unwrap();
            assert_eq!(db.cache_prune(60).unwrap(), 300);
            assert_eq!(db.cache_get("100-live").unwrap().unwrap().0, b"fresh");
        }
    }

    #[test]
    fn checkpoint_empties_the_log() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("test.db");
        let db = super::Db::open(&path).unwrap();
        {
            let c = db.conn().unwrap();
            c.execute_batch("CREATE TABLE IF NOT EXISTS t (x BLOB)").unwrap();
            for _ in 0..200 {
                c.execute("INSERT INTO t VALUES (zeroblob(10000))", []).unwrap();
            }
        }
        let wal = path.with_extension("db-wal");
        assert!(std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0) > 0);
        db.checkpoint(true, 2000).unwrap();
        assert_eq!(std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0), 0);
    }
}
