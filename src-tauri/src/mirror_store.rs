//! Exact mirror cache compaction. Shared URLs are kept once; canonical
//! SHA-256 keys use bytes instead of hex. A compact copy remains opt-in.
use r2d2_sqlite::rusqlite::Connection;

pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS mirror_compact (enabled INTEGER PRIMARY KEY CHECK(enabled = 1));
    CREATE TABLE IF NOT EXISTS mirror_urls (id INTEGER PRIMARY KEY, url TEXT NOT NULL);
";

pub(crate) const RECORD: &str = "
    INSERT INTO file_mirrors (file_key, site, service, creator_id, post_id, url, seen_at)
    VALUES (CASE WHEN length(?1) = 64 AND ?1 NOT GLOB '*[^0-9a-f]*' AND EXISTS (SELECT 1 FROM mirror_compact)
                 THEN COALESCE(unhex(?1), ?1) ELSE ?1 END, ?2, ?3, ?4, ?5, ?6, ?7)
    ON CONFLICT(file_key, site, service, post_id) DO UPDATE SET
      url = excluded.url, creator_id = excluded.creator_id, seen_at = excluded.seen_at
";

pub(crate) const LOOKUP: &str = "
    SELECT m.site, COALESCE(u.url, m.url) FROM file_mirrors m
    JOIN creator_links l ON l.other_site = m.site AND l.other_id = m.creator_id
    LEFT JOIN mirror_urls u ON typeof(m.url) = 'blob' AND u.id = CAST(m.url AS INTEGER)
    WHERE l.site = ?1 AND l.service = ?2 AND l.creator_id = ?3
      AND m.service = ?2 AND m.post_id = ?4
      AND m.file_key IN (?5, unhex(?5)) AND m.site != ?1
";

pub(crate) const FORGET: &str = "
    DELETE FROM file_mirrors WHERE site = ?2 AND post_id = ?3
    AND (url = ?1 OR (typeof(url) = 'blob' AND CAST(url AS INTEGER) IN
        (SELECT id FROM mirror_urls WHERE url = ?1)))
";

/// Run on a standalone copy only. Do not merge records or reconstruct
/// hashes from names: the two lookups have different matching rules.
pub(crate) fn repack(conn: &Connection, legacy: bool) -> rusqlite::Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let was_compact: bool =
        tx.query_row("SELECT EXISTS(SELECT 1 FROM mirror_compact)", [], |r| {
            r.get(0)
        })?;
    let mut changed = 0;
    if was_compact {
        // A missing definition fails the NOT NULL constraint, so we
        // never publish a copy that silently lost a mirror URL.
        changed += tx.execute(
            "UPDATE file_mirrors AS m SET url =
             (SELECT url FROM mirror_urls WHERE id = CAST(m.url AS INTEGER))
             WHERE typeof(m.url) = 'blob'",
            [],
        )?;
        tx.execute("DELETE FROM mirror_urls", [])?;
    }
    if legacy && was_compact {
        changed += tx.execute(
            "UPDATE file_mirrors SET file_key = lower(hex(file_key))
             WHERE typeof(file_key) = 'blob' AND length(file_key) = 32",
            [],
        )?;
        tx.execute("DELETE FROM mirror_compact", [])?;
    } else if !legacy {
        changed = tx.execute(
            "UPDATE file_mirrors SET file_key = unhex(file_key)
             WHERE typeof(file_key) = 'text' AND length(file_key) = 64
               AND file_key NOT GLOB '*[^0-9a-f]*'",
            [],
        )?;
        // The URL-to-ID index is temporary. Persisting a UNIQUE index on
        // the full URL would store that string twice and erase the gain
        // for the common name-key plus hash-key pair.
        tx.execute_batch(
            "INSERT INTO mirror_urls (url)
                 SELECT url FROM file_mirrors WHERE typeof(url) = 'text' AND length(url) >= 64
                 GROUP BY url HAVING COUNT(*) > 1;
             CREATE TEMP TABLE mirror_url_ids (url TEXT PRIMARY KEY, id INTEGER) WITHOUT ROWID;
             INSERT INTO mirror_url_ids SELECT url, id FROM mirror_urls;",
        )?;
        changed += tx.execute(
            "UPDATE file_mirrors AS m SET url =
                CAST((SELECT id FROM mirror_url_ids WHERE url = m.url) AS BLOB)
             WHERE m.url IN (SELECT url FROM mirror_url_ids)",
            [],
        )?;
        tx.execute_batch(
            "DROP TABLE mirror_url_ids; INSERT OR IGNORE INTO mirror_compact VALUES (1)",
        )?;
    }
    tx.commit()?;
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use r2d2_sqlite::rusqlite::params;

    #[test]
    fn mirrors_keep_exact_keys_and_urls_across_compaction_and_undo() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute(
            "INSERT INTO creator_links (site, service, creator_id, other_site, other_id, checked_at)
             VALUES ('kemono','patreon','origin','pawchive','source',0)",
            [],
        ).unwrap();
        let hash = "a".repeat(64);
        let url = format!("https://example.invalid/media/aa/aa/{hash}.jpg?signature=unchanged");
        for key in [hash.as_str(), "name:demo.jpg"] {
            db.execute(
                RECORD,
                params![key, "pawchive", "patreon", "source", "p1", url, 1],
            )
            .unwrap();
        }
        let read = |key: &str| {
            db.query_row(
                LOOKUP,
                params!["kemono", "patreon", "origin", "p1", key],
                |r| r.get::<_, String>(1),
            )
            .unwrap()
        };
        assert_eq!(repack(&db, false).unwrap(), 3);
        assert_eq!(read(&hash), url);
        assert_eq!(read("name:demo.jpg"), url);
        assert_eq!(
            db.query_row("SELECT count(*) FROM mirror_urls", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );

        let fresh = format!("{url}&fresh=1");
        db.execute(
            RECORD,
            params![hash, "pawchive", "patreon", "source", "p1", fresh, 2],
        )
        .unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM file_mirrors", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(read(&hash), fresh);
        assert_eq!(read("name:demo.jpg"), url);
        assert_eq!(
            db.execute(FORGET, params![url, "pawchive", "p1"]).unwrap(),
            1
        );
        assert_eq!(repack(&db, true).unwrap(), 1);
        assert_eq!(
            db.query_row("SELECT file_key, url FROM file_mirrors", [], |r| Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?
            )))
            .unwrap(),
            (hash, fresh)
        );
    }
}
