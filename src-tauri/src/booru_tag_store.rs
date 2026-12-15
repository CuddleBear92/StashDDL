//! Optional, lossless Booru tag dictionary for offline database copies.
use r2d2_sqlite::rusqlite::Connection;

pub(crate) const SCHEMA: &str = include_str!("booru_tags.sql");

/// Run only on an isolated copy. The caller retains the original DB and
/// vacuums/checks the copy after both the media URL and tag passes finish.
/// `expand` emits plain JSON again for old clients and leaves packing off.
pub(crate) fn repack(conn: &Connection, expand: bool) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM booru_tag_storage", [])?;
    // Do not let a corrupt packed row silently lose names during expansion.
    let damaged: bool = tx.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM booru_posts p WHERE p.tags_ids IS NOT NULL
            AND CASE WHEN NOT json_valid(p.tags_ids, 8) THEN 1
                     WHEN json_type(p.tags_ids) <> 'array' THEN 1
                     ELSE EXISTS (SELECT 1 FROM json_each(p.tags_ids) j
                         WHERE j.type <> 'integer' OR NOT EXISTS
                             (SELECT 1 FROM booru_tag_names t WHERE t.id = j.value)) END
        )",
        [],
        |r| r.get(0),
    )?;
    if damaged {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if expand {
        tx.execute_batch(
            "UPDATE booru_posts AS p SET tags =
                (SELECT r.tags FROM booru_post_tags_read r
                 WHERE r.booru = p.booru AND r.post_id = p.post_id),
                tags_ids = NULL WHERE tags_ids IS NOT NULL;
             DELETE FROM booru_tag_names;",
        )?;
    } else {
        // Fail closed on a malformed local value. Keeping the original is
        // preferable to dropping tags the dictionary cannot represent.
        let invalid: bool = tx.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM booru_posts p
                 WHERE p.tags_ids IS NULL AND CASE WHEN NOT json_valid(p.tags) THEN 1
                     WHEN json_type(p.tags) <> 'array' THEN 1
                     ELSE EXISTS (SELECT 1 FROM json_each(p.tags) WHERE type <> 'text') END
            )",
            [],
            |r| r.get(0),
        )?;
        if invalid {
            return Err(rusqlite::Error::InvalidQuery);
        }
        tx.execute_batch(
            "INSERT OR IGNORE INTO booru_tag_names (name)
                SELECT DISTINCT j.value FROM booru_posts p, json_each(p.tags) j
                 WHERE p.tags_ids IS NULL AND p.tags <> '[]';
             UPDATE booru_posts AS p SET tags_ids =
                (SELECT jsonb_group_array(t.id ORDER BY j.key)
                 FROM json_each(p.tags) j JOIN booru_tag_names t ON t.name = j.value),
                tags = '[]' WHERE p.tags_ids IS NULL AND p.tags <> '[]';
             UPDATE booru_tag_names SET uses = 0 WHERE uses <> 0;
             UPDATE booru_tag_names SET uses = counts.n
                FROM (SELECT j.value, COUNT(*) AS n
                      FROM booru_posts p, json_each(p.tags_ids) j
                      WHERE p.tags_ids IS NOT NULL GROUP BY j.value) counts
                WHERE id = counts.value;
             INSERT INTO booru_tag_storage VALUES (1);",
        )?;
    }
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use r2d2_sqlite::rusqlite::params;

    #[test]
    fn tag_dictionary_roundtrip_and_counts() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE booru_posts (
            booru TEXT, post_id TEXT, tags TEXT NOT NULL DEFAULT '[]', tags_ids BLOB,
            PRIMARY KEY (booru, post_id));",
        )
        .unwrap();
        db.execute_batch(SCHEMA).unwrap();
        let tags = r#"["b","series:日本","b","a","with,separator"]"#;
        db.execute("INSERT INTO booru_posts VALUES ('b','1',?1,NULL)", [tags])
            .unwrap();
        repack(&db, false).unwrap();
        let read = |id| {
            db.query_row(
                "SELECT tags FROM booru_post_tags_read WHERE post_id=?1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
        };
        let uses = |name| {
            db.query_row(
                "SELECT uses FROM booru_tag_names WHERE name=?1",
                [name],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(read("1"), tags);
        assert_eq!(uses("b"), 2);
        db.execute("INSERT INTO booru_posts VALUES ('b','2',?1,NULL)", [tags])
            .unwrap();
        assert_eq!(read("2"), tags);
        assert_eq!(uses("b"), 4);
        db.execute(
            "UPDATE booru_posts SET tags=?1,tags_ids=NULL WHERE post_id=?2",
            params![r#"["a","b"]"#, "2"],
        )
        .unwrap();
        assert_eq!(uses("b"), 3);
        assert_eq!(read("2"), r#"["a","b"]"#);
        db.execute("DELETE FROM booru_posts WHERE post_id='2'", [])
            .unwrap();
        assert_eq!(uses("b"), 2);
        repack(&db, false).unwrap();
        assert_eq!(uses("b"), 2);
        repack(&db, true).unwrap();
        assert_eq!(
            db.query_row("SELECT tags FROM booru_posts", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            tags
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM booru_posts WHERE tags_ids IS NOT NULL",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn packed_creator_refresh_can_reuse_existing_tag_names() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE booru_posts (
                booru TEXT, post_id TEXT, tags TEXT NOT NULL DEFAULT '[]', tags_ids BLOB,
                PRIMARY KEY (booru, post_id));
             INSERT INTO booru_posts VALUES ('site','1','[\"shared\",\"old\"]',NULL);",
        )
        .unwrap();
        db.execute_batch(SCHEMA).unwrap();
        repack(&db, false).unwrap();

        // The creator index writes a fresh post through an UPSERT. Its update
        // arm can override a trigger's INSERT OR IGNORE conflict policy.
        let save = "INSERT INTO booru_posts VALUES ('site',?1,?2,NULL)
                    ON CONFLICT (booru, post_id) DO UPDATE SET
                    tags = excluded.tags, tags_ids = NULL";
        let tags = r#"["shared","new","shared"]"#;
        db.execute(save, params!["1", tags]).unwrap();
        db.execute(save, params!["2", r#"["shared"]"#]).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT tags FROM booru_post_tags_read WHERE post_id='1'",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap(),
            tags
        );
        let uses = |name| db.query_row(
            "SELECT uses FROM booru_tag_names WHERE name=?1",
            [name],
            |r| r.get::<_, i64>(0),
        ).unwrap();
        assert_eq!(uses("shared"), 3);
        assert_eq!(uses("old"), 0);
        assert_eq!(uses("new"), 1);
    }

    #[test]
    fn invalid_legacy_tags_stay_intact() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE booru_posts (booru TEXT, post_id TEXT, tags TEXT, tags_ids BLOB);
                           INSERT INTO booru_posts VALUES ('b','1','[1]',NULL);",
        )
        .unwrap();
        db.execute_batch(SCHEMA).unwrap();
        assert!(repack(&db, false).is_err());
        assert_eq!(
            db.query_row("SELECT tags FROM booru_posts", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "[1]"
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM booru_tag_storage", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
