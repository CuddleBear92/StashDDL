//! Compact Booru URL strings on an opt-in database copy. The source is never
//! altered. BLOBs are internal dictionary IDs, not URLs; all media-facing
//! queries use the reading view. Keep custom and signed URLs verbatim.
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use r2d2_sqlite::rusqlite::{params, types::Value, Connection};
use serde::Serialize;

use crate::error::{Error, Result};

const COLUMNS: [&str; 4] = ["url", "file_url", "preview_url", "sample_url"];

fn expand_sql(alias: &str, key: &str) -> String {
    format!(
        "{alias}.prefix || CASE WHEN {alias}.sharded THEN
        substr({key}, 1, 2) || '/' || substr({key}, 3, 2) || '/' ELSE '' END
        || {key} || {alias}.suffix"
    )
}

pub(crate) fn install(conn: &Connection) -> Result<()> {
    let mut outputs = Vec::new();
    let mut joins = Vec::new();
    let mut restore = Vec::new();
    for (i, col) in COLUMNS.iter().enumerate() {
        let alias = format!("u{i}");
        let key = if i == 0 { "p.post_id" } else { "p.md5" };
        let expansion = expand_sql(&alias, key);
        outputs.push(format!("COALESCE({expansion}, p.{col}) AS {col}"));
        joins.push(format!(
            "LEFT JOIN booru_url_patterns {alias}
            ON typeof(p.{col}) = 'blob' AND {alias}.id = CAST(p.{col} AS INTEGER)"
        ));
        if i != 0 {
            let expansion = expand_sql("u", "OLD.md5");
            restore.push(format!(
                "{col} = CASE
                WHEN typeof(OLD.{col}) = 'blob' AND NEW.{col} IS OLD.{col}
                THEN COALESCE((SELECT {expansion} FROM booru_url_patterns u
                              WHERE u.id = CAST(OLD.{col} AS INTEGER)), NEW.{col})
                ELSE NEW.{col} END"
            ));
        }
    }
    let outputs = outputs.join(", ");
    let joins = joins.join("\n");
    let restore = restore.join(", ");
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS booru_url_patterns (
            id INTEGER PRIMARY KEY, prefix TEXT NOT NULL, suffix TEXT NOT NULL,
            sharded INTEGER NOT NULL, UNIQUE(prefix, suffix, sharded)
         );
         CREATE VIEW IF NOT EXISTS booru_posts_read AS
         SELECT p.rowid, p.booru, p.post_id, p.md5, p.tags, p.sources, p.width,
                p.height, p.via_hydrus, p.fetched_at, p.sha256, p.hidden, p.md5_ok,
                {outputs} FROM booru_posts p {joins};
         CREATE TRIGGER IF NOT EXISTS booru_url_md5_changed AFTER UPDATE OF md5 ON booru_posts
         WHEN OLD.md5 IS NOT NEW.md5
           AND (typeof(OLD.file_url) = 'blob' OR typeof(OLD.preview_url) = 'blob' OR typeof(OLD.sample_url) = 'blob')
         BEGIN
           UPDATE booru_posts SET {restore} WHERE rowid = NEW.rowid;
         END;"
    ))?;
    Ok(())
}

#[derive(Hash, PartialEq, Eq)]
struct Pattern {
    prefix: String,
    suffix: String,
    sharded: bool,
}

/// Accept only reversible prefix/ID/suffix layouts. More unusual layouts
/// still work without a dictionary entry, including signed URLs.
fn split(url: &str, key: &str, md5: bool) -> Option<Pattern> {
    if !(url.starts_with("https://") || url.starts_with("http://"))
        || key.is_empty()
        || (md5 && (key.len() != 32 || !key.bytes().all(|c| c.is_ascii_hexdigit())))
        || (!md5 && !key.bytes().all(|c| c.is_ascii_digit()))
        || (md5 && url.contains(['?', '#']))
    {
        return None;
    }
    let offset = url.rfind(key)?;
    let prefix = &url[..offset];
    let suffix = &url[offset + key.len()..];
    if prefix.len() < 12
        || !prefix.ends_with(['/', '=', '_', '-'])
        || suffix.len() > 16
        || !suffix.bytes().all(|c| {
            c.is_ascii_alphabetic()
                || matches!(c, b'.' | b'-' | b'_')
                || (md5 && c.is_ascii_digit())
        })
    {
        return None;
    }
    let root = if md5 {
        prefix
            .strip_suffix('/')
            .and_then(|s| s.strip_suffix(&key[2..4]))
            .and_then(|s| s.strip_suffix('/'))
            .and_then(|s| s.strip_suffix(&key[..2]))
            .and_then(|s| s.strip_suffix('/'))
    } else {
        None
    };
    Some(Pattern {
        prefix: root.map_or_else(|| prefix.to_owned(), |s| format!("{s}/")),
        suffix: suffix.to_owned(),
        sharded: root.is_some(),
    })
}

fn repack(conn: &mut Connection, expand: bool, mut progress: impl FnMut(u64, u64)) -> Result<u64> {
    let total = conn.query_row("SELECT COUNT(*) FROM booru_posts", [], |r| {
        r.get::<_, i64>(0)
    })? as u64;
    let mut changed = 0;
    if expand {
        let columns = COLUMNS.join(", ");
        let types = COLUMNS
            .map(|c| format!("typeof(p.{c}) = 'blob'"))
            .join(" OR ");
        changed = conn.execute(
            &format!(
                "UPDATE booru_posts AS p SET ({columns}) =
             (SELECT {columns} FROM booru_posts_read WHERE rowid = p.rowid)
             WHERE {types}"
            ),
            [],
        )? as u64;
        let bad: bool = conn.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM booru_posts p WHERE {types})"),
            [],
            |r| r.get(0),
        )?;
        if bad {
            return Err(Error::other(
                "one or more Booru URL references could not be restored",
            ));
        }
        conn.execute("DELETE FROM booru_url_patterns", [])?;
        return Ok(changed);
    }

    let mut ids = HashMap::new();
    let mut after = 0;
    let mut seen = 0;
    loop {
        // Row-id pages keep memory bounded and release each transaction
        // before the next page (this database is already a private copy).
        let tx = conn.transaction()?;
        let rows = {
            let mut st = tx.prepare(
                "SELECT rowid, post_id, md5, url, file_url, preview_url, sample_url
                 FROM booru_posts WHERE rowid > ?1 ORDER BY rowid LIMIT 8192",
            )?;
            let rows = st.query_map([after], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    [r.get::<_, Value>(3)?, r.get(4)?, r.get(5)?, r.get(6)?],
                ))
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        if rows.is_empty() {
            break;
        }
        {
            let mut insert = tx.prepare_cached(
                "INSERT OR IGNORE INTO booru_url_patterns(prefix, suffix, sharded) VALUES (?1, ?2, ?3)"
            )?;
            let mut lookup = tx.prepare_cached(
                "SELECT id FROM booru_url_patterns WHERE prefix=?1 AND suffix=?2 AND sharded=?3",
            )?;
            let mut update = tx.prepare_cached(
                "UPDATE booru_posts SET url=?1, file_url=?2, preview_url=?3, sample_url=?4 WHERE rowid=?5"
            )?;
            for (rowid, post, md5, mut values) in rows {
                let mut count = 0;
                for (i, value) in values.iter_mut().enumerate() {
                    let key = if i == 0 {
                        &post
                    } else {
                        md5.as_deref().unwrap_or("")
                    };
                    let Value::Text(url) = value else {
                        continue;
                    };
                    let Some(pattern) = split(url, key, i != 0) else {
                        continue;
                    };
                    let id = match ids.get(&pattern) {
                        Some(id) => *id,
                        None => {
                            let bind = params![pattern.prefix, pattern.suffix, pattern.sharded];
                            insert.execute(bind)?;
                            let id: i64 = lookup.query_row(bind, |r| r.get(0))?;
                            ids.insert(pattern, id);
                            id
                        }
                    };
                    *value = Value::Blob(id.to_string().into_bytes());
                    count += 1;
                }
                if count > 0 {
                    update.execute(params![values[0], values[1], values[2], values[3], rowid])?;
                    changed += count;
                }
                after = rowid;
                seen += 1;
            }
        }
        tx.commit()?;
        progress(seen, total);
    }
    Ok(changed)
}

/// Rebuild only the unpublished copy. The wide payloads in an index
/// B-tree (WITHOUT ROWID) start spilling off 4 KiB pages at roughly 1 KiB.
/// An ordinary table keeps more inline; the same logical key stays unique.
fn repack_wide_pages(conn: &mut Connection, table: &str) -> Result<()> {
    // Both identifiers and the one schema adjustment are internal constants.
    assert!(matches!(table, "posts" | "http_cache"));
    let original: String = conn.query_row(
        "SELECT sql FROM sqlite_schema WHERE type='table' AND name=?1",
        [table],
        |row| row.get(0),
    )?;
    let Some(definition) = original.strip_suffix(" WITHOUT ROWID") else {
        return Ok(());
    };
    let prefix = format!("CREATE TABLE {table} ");
    let Some(columns) = definition.strip_prefix(&prefix) else {
        return Err(Error::other(format!(
            "Unrecognized {table} table in database copy."
        )));
    };
    // WITHOUT ROWID makes all primary-key columns NOT NULL implicitly,
    // but an ordinary table with a text primary key does not.
    let columns = if table == "http_cache" {
        let Some(columns) = columns.contains("key        TEXT PRIMARY KEY").then(|| {
            columns.replacen(
                "key        TEXT PRIMARY KEY",
                "key        TEXT PRIMARY KEY NOT NULL",
                1,
            )
        }) else {
            return Err(Error::other(
                "Unrecognized HTTP cache key in database copy.",
            ));
        };
        std::borrow::Cow::Owned(columns)
    } else {
        std::borrow::Cow::Borrowed(columns)
    };

    let tx = conn.transaction()?;
    // DROP TABLE must not cascade to another table, even in a custom copy.
    let referenced: bool = tx.query_row(
        r#"SELECT EXISTS(SELECT 1 FROM sqlite_schema AS t
          CROSS JOIN pragma_foreign_key_list(t.name) AS k
         WHERE t.type='table' AND k."table" = ?1 COLLATE NOCASE)"#,
        [table],
        |row| row.get(0),
    )?;
    if referenced {
        return Err(Error::other(format!(
            "{table} is referenced by another table; layout unchanged."
        )));
    }
    let definitions = {
        let mut stmt = tx.prepare(
            "SELECT sql FROM sqlite_schema WHERE tbl_name=?1
             AND type IN ('index','trigger') AND sql IS NOT NULL ORDER BY type,name",
        )?;
        let rows = stmt.query_map([table], |row| row.get::<_, String>(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    tx.execute_batch(&format!(
        "CREATE TABLE compact_wide_table_new {columns};
         INSERT INTO compact_wide_table_new SELECT * FROM {table};
         DROP TABLE {table};
         ALTER TABLE compact_wide_table_new RENAME TO {table};"
    ))?;
    for sql in definitions {
        tx.execute_batch(&sql)?;
    }
    tx.commit()?;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OptimizedCopy {
    pub bytes: u64,
    pub urls: u64,
    pub mirror_values: usize,
}

struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The output is a standalone SQLite file. Never replace the live DB or
/// any existing output (including through an alias or symlink).
pub(crate) fn export_copy(db: &crate::db::Db, path: &Path, expand: bool) -> Result<OptimizedCopy> {
    use std::fs::{File, OpenOptions};
    use std::time::{SystemTime, UNIX_EPOCH};

    if !path.is_absolute() || path.exists() {
        return Err(Error::other(
            "Choose a new absolute path for the database copy.",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| Error::other("Choose an output folder."))?;
    let temp = {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let scratch = parent.join(format!(".stashddl-{}-{stamp}.db.part", std::process::id()));
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&scratch)?;
        TempFile(scratch)
    };
    let job = crate::activity::start("booru-export", "Exporting database copy");
    job.detail("Making a consistent copy");
    {
        let conn = db.conn()?;
        let bytes = conn.query_row(
            "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
            [],
            |r| r.get::<_, i64>(0),
        )? as u64;
        if fs4::statvfs(parent).is_ok_and(|stat| stat.available_space() < bytes.saturating_mul(3)) {
            return Err(Error::other("Not enough free space to safely build a compact copy (allow up to three database sizes)."));
        }
        conn.execute("VACUUM INTO ?1", [temp.0.to_string_lossy().as_ref()])?;
    }
    let (urls, mirror_values) = {
        let mut conn = Connection::open(&temp.0)?;
        conn.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA foreign_keys=ON")?;
        install(&conn)?;
        job.detail(if expand {
            "Restoring full URLs"
        } else {
            "Packing repeat URLs"
        });
        let urls = repack(&mut conn, expand, |done, total| job.progress(done, total))?;
        job.detail(if expand {
            "Restoring full tags"
        } else {
            "Packing the tag dictionary"
        });
        job.progress(0, 0);
        crate::booru_tag_store::repack(&conn, expand).map_err(|e| {
            Error::other(format!(
                "Couldn't prepare the Booru tag data: {e}. The original database was not changed."
            ))
        })?;
        job.detail(if expand {
            "Restoring mirror links and hashes"
        } else {
            "Packing repeated mirror links and hashes"
        });
        let mirror_values = crate::mirror_store::repack(&conn, expand)?;
        if !expand {
            job.detail("Repacking mirror post storage");
            job.progress(0, 0);
            repack_wide_pages(&mut conn, "posts")?;
            job.detail("Repacking cached HTTP response storage");
            repack_wide_pages(&mut conn, "http_cache")?;
        }
        crate::db_optimization::mark(&conn, expand)?;
        job.detail("Reclaiming disk space and checking the copy");
        job.progress(0, 0);
        conn.execute_batch("VACUUM")?;
        let check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        if check != "ok" {
            return Err(Error::other(
                "SQLite reported a problem with the database copy.",
            ));
        }
        (urls, mirror_values)
    };
    let bytes = temp.0.metadata()?.len();
    // A hard link publishes the finished file atomically without clobbering
    // any path. Filesystems without hard links fall back to create_new.
    if std::fs::hard_link(&temp.0, path).is_err() {
        let mut output = OpenOptions::new().write(true).create_new(true).open(path)?;
        let result = (|| -> std::io::Result<()> {
            std::io::copy(&mut File::open(&temp.0)?, &mut output)?;
            output.sync_all()
        })();
        drop(output);
        if let Err(e) = result {
            let _ = std::fs::remove_file(path);
            return Err(e.into());
        }
    }
    Ok(OptimizedCopy {
        bytes,
        urls,
        mirror_values,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const MD5: &str = "abcd0000000011111111222222223333";

    #[test]
    fn mirror_post_repack_keeps_rows_keys_and_schema_behaviour() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("schema.sql")).unwrap();
        conn.execute_batch(
            "CREATE TABLE fixture_log (id TEXT);
             CREATE TRIGGER fixture_post_update AFTER UPDATE ON posts
               BEGIN INSERT INTO fixture_log VALUES (new.id); END;
             INSERT INTO posts VALUES ('pawchive','patreon','42','7',NULL,5,1,'{}',20);
             INSERT INTO posts VALUES ('kemono','patreon','42','7','different copy',1,0,'{}',21);",
        )
        .unwrap();
        let values = |c: &Connection| {
            let mut stmt = c
                .prepare("SELECT * FROM posts ORDER BY site, service, creator_id, id")
                .unwrap();
            stmt.query_map([], |r| {
                (0..9)
                    .map(|i| r.get::<_, Value>(i))
                    .collect::<std::result::Result<Vec<_>, _>>()
            })
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap()
        };
        let expected = values(&conn);
        repack_wide_pages(&mut conn, "posts").unwrap();
        repack_wide_pages(&mut conn, "posts").unwrap(); // Already compacted.
        assert_eq!(expected, values(&conn));
        assert_eq!(
            conn.query_row(
                "SELECT wr FROM pragma_table_list WHERE name='posts'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(conn.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE name IN ('posts_by_creator','posts_by_id','fixture_post_update')",
            [], |r| r.get::<_, i64>(0)
        ).unwrap(), 3);
        conn.execute_batch(
            "INSERT INTO posts VALUES ('pawchive','patreon','42','7',NULL,5,1,'{}',22)
             ON CONFLICT(site,service,creator_id,id) DO UPDATE SET fetched_at=excluded.fetched_at;",
        )
        .unwrap();
        assert_eq!(
            conn.query_row("SELECT id FROM fixture_log", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "7"
        );
        assert_eq!(
            conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }

    #[test]
    fn mirror_post_repack_refuses_to_cascade_through_extra_foreign_keys() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("schema.sql")).unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE custom_ref (s TEXT,v TEXT,c TEXT,p TEXT,
               FOREIGN KEY(s,v,c,p) REFERENCES posts(site,service,creator_id,id) ON DELETE CASCADE);
             INSERT INTO posts VALUES ('pawchive','patreon','42','7',NULL,5,1,'{}',20);
             INSERT INTO custom_ref VALUES ('pawchive','patreon','42','7');",
        )
        .unwrap();
        assert!(repack_wide_pages(&mut conn, "posts").is_err());
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM custom_ref", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row(
                "SELECT wr FROM pragma_table_list WHERE name='posts'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    fn urls(conn: &Connection, table: &str) -> (String, String, String, String) {
        conn.query_row(
            &format!(
                "SELECT url,file_url,preview_url,sample_url FROM {table} WHERE post_id='1006'"
            ),
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
    }

    #[test]
    fn compact_copy_round_trips_and_keeps_the_source_and_md5_change_safe() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "stashddl-db-url-test-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let source = dir.join("source.db");
        let packed = dir.join("packed.db");
        let legacy = dir.join("legacy.db");
        let db = crate::db::Db::open(&source).unwrap();
        {
            let conn = db.conn().unwrap();
            conn.execute(
                "INSERT INTO booru_posts (booru,post_id,md5,url,file_url,preview_url,sample_url,fetched_at)
                 VALUES ('e621','1006',?1,'https://e621.example/posts/1006',?2,?3,?4,0)",
                params![MD5, format!("https://cdn.example/data/ab/cd/{MD5}.png"),
                    format!("https://cdn.example/thumbnails/ab/cd/{MD5}"), "https://cdn.example/sample?token=signed"],
            ).unwrap();
            conn.execute(
                "INSERT INTO settings (key,value) VALUES ('fixture','unchanged')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO posts VALUES ('pawchive','patreon','42','7',NULL,5,1,?1,20)",
                [r#"{"revisions":[{"id":1}],"content":"例"}"#],
            )
            .unwrap();
        }
        let raw = br#"{"legacy":true}"#;
        db.conn()
            .unwrap()
            .execute(
                "INSERT INTO http_cache VALUES ('fixture-legacy',?1,17)",
                [raw.as_slice()],
            )
            .unwrap();
        let compressed = b"cached payload".repeat(1024);
        db.cache_put("fixture-packed", &compressed).unwrap();
        let tags = r#"["creator:例","b","b"]"#;
        db.conn()
            .unwrap()
            .execute("UPDATE booru_posts SET tags=?1", [tags])
            .unwrap();
        let exact = urls(&db.conn().unwrap(), "booru_posts");
        assert_eq!(export_copy(&db, &packed, false).unwrap().urls, 3);
        assert!(export_copy(&db, &packed, false).is_err());
        assert_eq!(urls(&db.conn().unwrap(), "booru_posts"), exact);
        let post_layout = |conn: &Connection| -> i64 {
            conn.query_row(
                "SELECT wr FROM pragma_table_list WHERE name='posts'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(post_layout(&db.conn().unwrap()), 1);

        let compact_db = crate::db::Db::open(&packed).unwrap();
        assert_eq!(
            compact_db.cache_get("fixture-legacy").unwrap().unwrap(),
            (raw.to_vec(), 17)
        );
        assert_eq!(
            compact_db.cache_get("fixture-packed").unwrap().unwrap().0,
            compressed
        );
        compact_db
            .cache_put("fixture-packed", b"refreshed")
            .unwrap();
        assert_eq!(
            compact_db.cache_get("fixture-packed").unwrap().unwrap().0,
            b"refreshed"
        );
        assert!(compact_db
            .conn()
            .unwrap()
            .execute("INSERT INTO http_cache VALUES (NULL,X'',0)", [])
            .is_err());

        {
            let conn = compact_db.conn().unwrap();
            assert_eq!(post_layout(&conn), 0);
            assert_eq!(
                conn.query_row("SELECT data FROM posts", [], |r| r.get::<_, String>(0))
                    .unwrap(),
                r#"{"revisions":[{"id":1}],"content":"例"}"#
            );
            assert_eq!(
                conn.query_row("SELECT tags FROM booru_post_tags_read", [], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                tags
            );
            assert_eq!(
                conn.query_row("SELECT tags FROM booru_posts", [], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                "[]"
            );
            assert_eq!(urls(&conn, "booru_posts_read"), exact);
            let stored: (String,String,String,String) = conn.query_row(
                "SELECT typeof(url),typeof(file_url),typeof(preview_url),typeof(sample_url) FROM booru_posts",
                [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
            ).unwrap();
            assert_eq!(
                stored,
                ("blob".into(), "blob".into(), "blob".into(), "text".into())
            );
            // A later correction or blacklist must not rebuild the URL
            // using a different hash or discard the old URL.
            conn.execute("UPDATE booru_posts SET md5=NULL WHERE post_id='1006'", [])
                .unwrap();
            assert_eq!(urls(&conn, "booru_posts_read"), exact);
        }
        assert_eq!(export_copy(&compact_db, &legacy, true).unwrap().urls, 1);
        let legacy_conn = Connection::open(&legacy).unwrap();
        assert_eq!(
            legacy_conn
                .query_row("SELECT tags FROM booru_posts", [], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            tags
        );
        assert_eq!(urls(&legacy_conn, "booru_posts"), exact);
        assert_eq!(
            legacy_conn
                .query_row("SELECT data FROM posts", [], |r| r.get::<_, String>(0))
                .unwrap(),
            r#"{"revisions":[{"id":1}],"content":"例"}"#
        );
        assert_eq!(
            legacy_conn
                .query_row("SELECT value FROM settings WHERE key='fixture'", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap(),
            "unchanged"
        );
        drop(legacy_conn);
        drop(compact_db);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }
}
