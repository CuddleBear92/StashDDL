use std::path::Path;

use r2d2::{Pool, PooledConnection};
use r2d2_sqlite::rusqlite::{self, params, OptionalExtension};
use r2d2_sqlite::SqliteConnectionManager;

use crate::error::Result;

pub type Conn = PooledConnection<SqliteConnectionManager>;

const SCHEMA: &str = include_str!("schema.sql");
const SCHEMA_VERSION: i64 = 1;

const PRAGMAS: &str = "
    PRAGMA journal_mode = WAL;
    PRAGMA synchronous = NORMAL;
    PRAGMA foreign_keys = ON;
    PRAGMA busy_timeout = 10000;
    PRAGMA temp_store = MEMORY;
    PRAGMA cache_size = -32000;
    PRAGMA mmap_size = 268435456;
";

#[derive(Clone)]
pub struct Db {
    pool: Pool<SqliteConnectionManager>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let manager = SqliteConnectionManager::file(path).with_init(|c| c.execute_batch(PRAGMAS));
        let pool = Pool::builder().max_size(8).build(manager)?;
        let db = Db { pool };
        db.migrate()?;
        Ok(db)
    }

    pub fn conn(&self) -> Result<Conn> {
        Ok(self.pool.get()?)
    }

    fn migrate(&self) -> Result<()> {
        let conn = self.conn()?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        conn.execute_batch(SCHEMA)?;
        if version < SCHEMA_VERSION {
            // Future migrations go here, keyed on `version`.
            conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
        }
        // Anything left "active" by a crash or hard exit goes back in the queue.
        conn.execute("UPDATE downloads SET status = 'queued' WHERE status = 'active'", [])?;
        Ok(())
    }

    // ---- key/value settings -------------------------------------------------

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn()?
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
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
        Ok(self
            .conn()?
            .prepare_cached("SELECT body, fetched_at FROM http_cache WHERE key = ?1")?
            .query_row([key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?)
    }

    pub fn cache_put(&self, key: &str, body: &[u8]) -> Result<()> {
        self.conn()?
            .prepare_cached(
                "INSERT INTO http_cache (key, body, fetched_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET body = excluded.body, fetched_at = excluded.fetched_at",
            )?
            .execute(params![key, body, now()])?;
        Ok(())
    }

    pub fn cache_prune(&self, older_than_secs: i64) -> Result<usize> {
        Ok(self
            .conn()?
            .execute("DELETE FROM http_cache WHERE fetched_at < ?1", [now() - older_than_secs])?)
    }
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
