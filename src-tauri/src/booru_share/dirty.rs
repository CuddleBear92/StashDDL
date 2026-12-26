//! Local contribution acceleration. Archive identities, not PR receipts or
//! post counts, establish the published baseline. Generations stay in SQLite
//! with the rows they describe (including across backup/restore).
use super::*;
use r2d2_sqlite::rusqlite::Connection;
use std::collections::BTreeMap;

#[derive(Clone, Serialize, Deserialize)]
struct Bucket {
    tags: usize,
    media: MediaCounts,
    files: Vec<PackFile>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Snapshot {
    // Bump if exporter changes canonical archive contents or ordering.
    codec: u32,
    epoch: i64,
    generations: BTreeMap<i64, i64>,
    buckets: BTreeMap<i64, Bucket>,
}
impl Snapshot {
    fn matches(&self, pack: &PackInfo) -> bool {
        let files: BTreeMap<_, _> = self.buckets.values().flat_map(|b| &b.files)
            .map(|f| (&f.file, (&f.sha256, f.bytes, f.posts))).collect();
        let published: BTreeMap<_, _> = pack.files.iter()
            .map(|f| (&f.file, (&f.sha256, f.bytes, f.posts))).collect();
        self.codec == 1 && files.len() == pack.files.len() && published.len() == pack.files.len() && files == published
    }
}

pub(crate) fn install(conn: &Connection) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    let tables_present: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN
         ('booru_contribution_tracking','booru_contribution_generations')", [], |r| r.get(0),
    )?;
    tx.execute_batch("
        CREATE TABLE IF NOT EXISTS booru_contribution_tracking (
            site TEXT PRIMARY KEY, epoch INTEGER NOT NULL DEFAULT 0,
            baseline TEXT, candidate TEXT
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS booru_contribution_generations (
            site TEXT NOT NULL, bucket INTEGER NOT NULL, generation INTEGER NOT NULL,
            PRIMARY KEY(site, bucket)
        ) WITHOUT ROWID;
    ")?;
    if tables_present != 2 {
        tx.execute("UPDATE booru_contribution_tracking SET baseline=NULL,candidate=NULL", [])?;
    }
    let changed = "OLD.booru IS NOT NEW.booru OR OLD.post_id IS NOT NEW.post_id
        OR OLD.md5 IS NOT NEW.md5 OR OLD.file_url IS NOT NEW.file_url
        OR OLD.width IS NOT NEW.width OR OLD.height IS NOT NEW.height
        OR OLD.tags IS NOT NEW.tags OR OLD.tags_ids IS NOT NEW.tags_ids
        OR OLD.via_hydrus IS NOT NEW.via_hydrus";
    let old_location = format!("({changed}) AND (OLD.booru IS NOT NEW.booru
        OR OLD.post_id IS NOT NEW.post_id OR NEW.via_hydrus <> 0)");
    let mut triggers = Vec::new();
    for (name, event, row, condition) in [
        ("insert", "INSERT", "NEW", "1"),
        ("delete", "DELETE", "OLD", "1"),
        ("old", "UPDATE OF booru,post_id,md5,file_url,width,height,tags,tags_ids,via_hydrus", "OLD", old_location.as_str()),
        ("new", "UPDATE OF booru,post_id,md5,file_url,width,height,tags,tags_ids,via_hydrus", "NEW", changed),
    ] {
        // -1 tracks noncanonical IDs, including negatives and overflow.
        triggers.push((name.to_owned(), format!(
            "AFTER {event} ON booru_posts
             WHEN ({condition}) AND {row}.via_hydrus = 0 AND EXISTS
               (SELECT 1 FROM booru_contribution_tracking WHERE site = {row}.booru)
             BEGIN
               INSERT INTO booru_contribution_generations(site,bucket,generation)
               VALUES ({row}.booru, CASE WHEN CAST({row}.post_id AS INTEGER) >= 0
                 AND CAST(CAST({row}.post_id AS INTEGER) AS TEXT) = {row}.post_id
                 THEN CAST({row}.post_id AS INTEGER)/{SHARD_ID_SPAN} ELSE -1 END, 1)
               ON CONFLICT(site,bucket) DO UPDATE SET generation=generation+1;
             END;"
        )));
    }
    // Compaction/repacking can rewrite dictionaries; invalidate snapshots.
    for (name, event, table) in [
        ("tags_update", "UPDATE OF id,name", "booru_tag_names"),
        ("tags_delete", "DELETE", "booru_tag_names"),
        ("urls_update", "UPDATE", "booru_url_patterns"),
        ("urls_delete", "DELETE", "booru_url_patterns"),
    ] {
        triggers.push((name.to_owned(), format!(
            "AFTER {event} ON {table} BEGIN
             UPDATE booru_contribution_tracking SET epoch=epoch+1;
             END;"
        )));
    }
    for (suffix, ddl) in triggers {
        let name = format!("booru_contribution_v1_{suffix}");
        let present: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='trigger' AND name=?1)",
            [&name], |r| r.get(0),
        )?;
        if !present {
            tx.execute("UPDATE booru_contribution_tracking SET baseline=NULL,candidate=NULL", [])?;
            tx.execute_batch(&format!("CREATE TRIGGER {name} {ddl}"))?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn promote(conn: &Connection, site: &str, pack: &PackInfo) -> Result<()> {
    let candidate: Option<String> = conn.query_row(
        "SELECT candidate FROM booru_contribution_tracking WHERE site=?1", [site], |r| r.get(0),
    ).optional()?.flatten();
    if let Some(raw) = candidate {
        if serde_json::from_str::<Snapshot>(&raw).is_ok_and(|candidate| candidate.matches(pack)) {
            // Keep candidate's captured generations; later local writes remain dirty.
            conn.execute(
                "UPDATE booru_contribution_tracking SET baseline=candidate,candidate=NULL
                 WHERE site=?1 AND candidate=?2", params![site, raw],
            )?;
        }
    }
    Ok(())
}
pub(super) fn confirm(db: &crate::db::Db, site: &str, manifest: &Manifest) -> Result<()> {
    if let Some(pack) = manifest.packs.iter().find(|p| p.booru.as_deref() == Some(site)) {
        let conn = db.conn()?;
        promote(&conn, site, pack)?;
    }
    Ok(())
}
fn generation_snapshot(conn: &Connection, site: &str) -> Result<BTreeMap<i64, i64>> {
    let mut st = conn.prepare("SELECT bucket,generation FROM booru_contribution_generations WHERE site=?1")?;
    let rows = st.query_map([site], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}
fn valid_id(id: &str) -> bool {
    id.parse::<i64>().is_ok_and(|n| n >= 0 && n.to_string() == id)
}
/// Use existing (booru,post_id) primary key. Split the numeric range
/// at decimal length boundaries so lexical BETWEEN seeks each run.
fn intervals(bucket: i64) -> Vec<(String, String, usize)> {
    let mut low = bucket * SHARD_ID_SPAN;
    let high = low.saturating_add(SHARD_ID_SPAN - 1);
    let mut result = Vec::new();
    loop {
        let start = low.to_string();
        let edge = 10i64.checked_pow(start.len() as u32)
            .map(|n| n - 1).unwrap_or(i64::MAX).min(high);
        result.push((start.clone(), edge.to_string(), start.len()));
        if edge == high { break; }
        low = edge + 1;
    }
    result
}
fn pack_bucket(dir: &Path, key: &str, meta: &PackMeta, rows: &[Row],
    previous: &HashMap<String, PackFile>) -> Result<Bucket>
{
    let mut bucket = Bucket { tags: 0, media: MediaCounts::default(), files: Vec::new() };
    for rows in rows.chunks(SHARD_ID_SPAN as usize) {
        let (tags, files) = write_shards(dir, key, meta, rows, previous, MAX_SHARD_BYTES, true)?;
        bucket.tags += tags;
        bucket.files.extend(files);
        for row in rows { bucket.media.record(&row.file_url); }
    }
    Ok(bucket)
}
pub(super) fn export(
    conn: &Connection, dir: &Path, key: &str, label: &str, published: &PackInfo,
    previous: &HashMap<String, PackFile>, fill: Vec<FillCursor>,
    progress: impl Fn(u64, usize),
) -> Result<PackInfo> {
    conn.execute("INSERT OR IGNORE INTO booru_contribution_tracking(site) VALUES (?1)", [key])?;
    promote(conn, key, published)?;
    let tx = conn.unchecked_transaction()?;
    let (epoch, baseline): (i64, Option<String>) = tx.query_row(
        "SELECT epoch,baseline FROM booru_contribution_tracking WHERE site=?1", [key],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let generations = generation_snapshot(&tx, key)?;
    let baseline = baseline.and_then(|raw| serde_json::from_str::<Snapshot>(&raw).ok())
        .filter(|b| b.epoch == epoch && b.matches(published)
            && b.generations.get(&-1) == generations.get(&-1)
            && generations.keys().all(|id| (-1..=i64::MAX / SHARD_ID_SPAN).contains(id))
            && b.generations.iter().all(|(id, before)| generations.get(id).is_some_and(|after| after >= before)));
    let meta = PackMeta { format: FORMAT.into(), version: PACK_V2, booru: Some(key.into()),
        exported: 0, fill: Vec::new(), urls: Vec::new() };
    let mut read = 0u64;
    let mut canonical = true;
    let mut buckets = BTreeMap::new();

    // Capture the generations and the list of canonical ranges together.
    // A first export scans IDs only here; no tags, sorting all post contents,
    // or compression while holding that initial WAL snapshot.
    let ranges: Vec<i64> = if let Some(base) = baseline {
        buckets = base.buckets;
        generations.iter().filter_map(|(&id, &generation)| {
            (id >= 0 && base.generations.get(&id) != Some(&generation)).then_some(id)
        }).collect()
    } else {
        let mut st = tx.prepare(&format!(
            "SELECT DISTINCT CASE WHEN CAST(post_id AS INTEGER) >= 0
                AND CAST(CAST(post_id AS INTEGER) AS TEXT) = post_id
                THEN CAST(post_id AS INTEGER)/{SHARD_ID_SPAN} ELSE -1 END
             FROM booru_posts WHERE booru=?1 AND via_hydrus=0 ORDER BY 1"
        ))?;
        let rows = st.query_map([key], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };

    if !ranges.contains(&-1) {
        tx.commit()?;
        for id in ranges {
            // Each range gets its own consistent read snapshot. Release it
            // before compression; a writer may commit and checkpoint while
            // this range is being packed. Retain the INITIAL generations,
            // not the latest ones: edits/new ranges during export remain
            // conservatively dirty even if some were captured in later reads.
            let rows = {
                let tx = conn.unchecked_transaction()?;
                let mut rows = Vec::new();
                {
                    let mut st = tx.prepare(&format!("{EXPORT_ROWS} AND post_id BETWEEN ?2 AND ?3
                        AND LENGTH(post_id)=?4 ORDER BY post_id"))?;
                    for (low, high, len) in intervals(id) {
                        for row in st.query_map(params![key, low, high, len as i64], decode_export_row)? {
                            let row = row?;
                            // A concurrent insertion of a noncanonical text
                            // ID that lexically falls in this range belongs
                            // to a subsequent full fallback, not this pack.
                            if !valid_id(&row.id) { continue; }
                            rows.push(row);
                            read += 1;
                            if read % 10_000 == 0 { progress(read, buckets.len()); }
                        }
                    }
                }
                tx.commit()?;
                rows
            };
            // The progress callback and compressor run without an active
            // read transaction. A clean baseline never reads post rows.
            progress(read, buckets.len());
            buckets.remove(&id);
            if !rows.is_empty() {
                buckets.insert(id, pack_bucket(dir, key, &meta, &rows, previous)?);
            }
            progress(read, buckets.len());
        }
    } else {
        // Opaque/noncanonical IDs retain the existing exact full-snapshot
        // ordering and archive boundaries on the dedicated exporter connection.
        // Such a pack cannot establish a numeric-range reuse baseline.
        {
            let mut st = tx.prepare(&format!("{EXPORT_ROWS} ORDER BY CAST(post_id AS INTEGER), post_id"))?;
            let mut chunk = Vec::<Row>::new();
            let mut flush = |rows: &mut Vec<Row>| -> Result<()> {
                if rows.is_empty() { return Ok(()); }
                let id = shard_bucket(&rows[0].id);
                let packed = pack_bucket(dir, key, &meta, rows, previous)?;
                let bucket: &mut Bucket = buckets.entry(id).or_insert_with(|| Bucket {
                    tags:0, media:MediaCounts::default(), files:Vec::new(),
                });
                bucket.tags += packed.tags;
                bucket.media.add(packed.media);
                bucket.files.extend(packed.files);
                rows.clear();
                Ok(())
            };
            for row in st.query_map([key], decode_export_row)? {
                let row = row?;
                canonical &= valid_id(&row.id);
                if chunk.len() >= SHARD_ID_SPAN as usize
                    || chunk.last().is_some_and(|prior| shard_bucket(&prior.id) != shard_bucket(&row.id)) {
                    flush(&mut chunk)?;
                }
                chunk.push(row);
                read += 1;
                if read % 10_000 == 0 { progress(read, 0); }
            }
            flush(&mut chunk)?;
        }
        tx.commit()?;
    }
    let snapshot = Snapshot { codec:1, epoch, generations, buckets };
    let mut media = MediaCounts::default();
    for bucket in snapshot.buckets.values() { media.add(bucket.media); }
    let files: Vec<PackFile> = snapshot.buckets.values().flat_map(|b| b.files.iter().cloned()).collect();
    let pack = PackInfo { booru:Some(key.into()), label:label.into(),
        posts: files.iter().map(|f| f.posts).sum(), tags:snapshot.buckets.values().map(|b| b.tags).sum(),
        media_counts:Some(media), hash_counts:None, files, fill };
    let candidate = canonical.then(|| serde_json::to_string(&snapshot)).transpose()?;
    conn.execute("UPDATE booru_contribution_tracking SET candidate=?2 WHERE site=?1",
        params![key, candidate])?;
    log::info!("Shared cache {key}: read {read} local posts for {} packed posts", pack.posts);
    progress(read, snapshot.buckets.len());
    Ok(pack)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SITE: &str = "danbooru";

    fn fixture(path: &Path) -> Connection {
        let c = Connection::open(path).unwrap();
        c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=10000;").unwrap();
        c.execute_batch(include_str!("../schema.sql")).unwrap();
        c.execute_batch("ALTER TABLE booru_posts ADD COLUMN tags_ids BLOB;
                         ALTER TABLE booru_posts ADD COLUMN md5_ok INTEGER;").unwrap();
        c.execute_batch(include_str!("../booru_tags.sql")).unwrap();
        c.execute_batch("INSERT INTO booru_tag_storage VALUES(1)").unwrap();
        crate::booru_url_store::install(&c).unwrap();
        install(&c).unwrap();
        c
    }

    fn put(c: &Connection, id: &str) {
        let md5 = format!("{:032x}", id.parse::<i64>().unwrap_or(0));
        c.execute(
            "INSERT INTO booru_posts(booru,post_id,md5,url,file_url,tags,width,height,fetched_at)
             VALUES(?1,?2,?3,'https://danbooru.donmai.us/posts/1',?4,'[\"tag_a\",\"tag_b\"]',100,200,1)",
            params![SITE, id, md5, format!("https://cdn.donmai.us/original/{md5}.jpg")],
        ).unwrap();
    }

    fn empty() -> PackInfo {
        PackInfo { booru:Some(SITE.into()), label:SITE.into(), posts:0, tags:0,
            media_counts:None, hash_counts:None, files:Vec::new(), fill:Vec::new() }
    }

    fn prepare(c: &Connection, p: &PackInfo, progress: impl Fn(u64, usize)) -> (PackInfo, u64) {
        let scratch = tempfile::tempdir().unwrap();
        let previous = p.files.iter().filter_map(|f| Some((f.content.clone()?, f.clone()))).collect();
        let read = std::cell::Cell::new(0);
        let result = export(c, scratch.path(), SITE, SITE, p, &previous, Vec::new(), |n, ranges| {
            read.set(n);
            progress(n, ranges);
        }).unwrap();
        (result, read.get())
    }

    // Independent full scan using existing sort order and compressor.
    fn full(c: &Connection) -> (Vec<String>, usize, MediaCounts) {
        let scratch = tempfile::tempdir().unwrap();
        let mut st = c.prepare(&format!("{EXPORT_ROWS} ORDER BY CAST(post_id AS INTEGER), post_id")).unwrap();
        let rows: Vec<Row> = st.query_map([SITE], decode_export_row).unwrap().map(|r| r.unwrap()).collect();
        let meta = PackMeta { format:FORMAT.into(), version:PACK_V2, booru:Some(SITE.into()), exported:0,
            fill:Vec::new(), urls:Vec::new() };
        let mut files = Vec::new();
        let mut tags = 0;
        let mut media = MediaCounts::default();
        let mut start = 0;
        while start < rows.len() {
            let bucket = shard_bucket(&rows[start].id);
            let end = start + rows[start..].iter().take(SHARD_ID_SPAN as usize)
                .take_while(|r| shard_bucket(&r.id) == bucket).count();
            let packed = pack_bucket(scratch.path(), SITE, &meta, &rows[start..end], &HashMap::new()).unwrap();
            tags += packed.tags;
            media.add(packed.media);
            files.extend(packed.files.into_iter().map(|f| f.content.unwrap()));
            start = end;
        }
        files.sort();
        (files, tags, media)
    }

    fn contents(pack: &PackInfo) -> (Vec<String>, usize, MediaCounts) {
        let mut files: Vec<_> = pack.files.iter().map(|f| f.content.clone().unwrap()).collect();
        files.sort();
        (files, pack.tags, pack.media_counts.unwrap())
    }

    #[test]
    fn tracked_ranges_reuse_publication_and_preserve_concurrent_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fixture.db");
        let c = fixture(&path);
        let tx = c.unchecked_transaction().unwrap();
        for bucket in 0..4 {
            for n in 1..=1_000 { put(&tx, &(bucket * SHARD_ID_SPAN + n).to_string()); }
        }
        tx.commit().unwrap();
        let start = std::time::Instant::now();
        let (published, count) = prepare(&c, &empty(), |_, _| {});
        assert_eq!(count, 4_000);
        let initial = start.elapsed();
        assert_eq!(contents(&published), full(&c));
        let (published, unconfirmed) = prepare(&c, &empty(), |_, _| {});
        assert_eq!(unconfirmed, 4_000);
        promote(&c, SITE, &published).unwrap();
        c.execute("UPDATE booru_posts SET fetched_at=2,sha256='local',preview_url='local' WHERE post_id='1'", []).unwrap();
        drop(c);
        let c = Connection::open(&path).unwrap();
        install(&c).unwrap();
        let start = std::time::Instant::now();
        let (clean, count) = prepare(&c, &published, |_, _| {});
        assert_eq!(count, 0);
        assert_eq!(contents(&clean), contents(&published));
        let clean_time = start.elapsed();
        promote(&c, SITE, &clean).unwrap();

        c.execute("UPDATE booru_posts SET tags='[\"changed\"]',tags_ids=NULL WHERE booru=?1 AND post_id='1'", [SITE]).unwrap();
        put(&c, "1501001");
        let start = std::time::Instant::now();
        let (changed, count) = prepare(&c, &published, |_, _| {});
        assert_eq!(count, 2_001);
        let changed_time = start.elapsed();
        assert_eq!(contents(&changed), full(&c));
        assert_eq!(changed.posts, 4_001);
        assert_eq!(&changed.files[1].file, &published.files[1].file);
        assert_eq!(&changed.files[2].file, &published.files[2].file);
        let mut external = changed.clone();
        external.files[0].sha256 = "f".repeat(64);
        external.files[0].file = format!("v2-{SITE}-{}.7z", external.files[0].sha256);
        promote(&c, SITE, &external).unwrap();
        let (_, count) = prepare(&c, &external, |_, _| {});
        assert_eq!(count, 4_001);

        let (published, _) = prepare(&c, &published, |_, _| {});
        promote(&c, SITE, &published).unwrap();
        c.execute("UPDATE booru_posts SET width=99 WHERE post_id='1'", []).unwrap();
        let writer = Connection::open(&path).unwrap();
        let once = std::cell::Cell::new(false);
        let (candidate, count) = prepare(&c, &published, |n, _| {
            if n != 0 && !once.replace(true) {
                writer.execute("UPDATE booru_posts SET height=333 WHERE post_id='1'", []).unwrap();
            }
        });
        assert_eq!(count, 1_000);
        promote(&c, SITE, &candidate).unwrap();
        let (next, count) = prepare(&c, &candidate, |_, _| {});
        assert_eq!(count, 1_000);
        assert_eq!(contents(&next), full(&c));
        assert_ne!(contents(&next), contents(&candidate));
        eprintln!("4,000 posts: initial {initial:?}, clean {clean_time:?} (0 rows), 2 changed ranges {changed_time:?} (2,001 rows)");
    }

    #[test]
    fn canonical_export_releases_snapshot_before_packing_and_tracks_later_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("checkpoint.db");
        let c = fixture(&path);
        put(&c, "1");
        put(&c, "500001");
        let writer = Connection::open(&path).unwrap();
        let once = std::cell::Cell::new(false);
        let (pack, read) = prepare(&c, &empty(), |n, _| {
            // One post per range: this callback happens after reading that
            // range and before compression, not from inside the row loop.
            if n == 1 && !once.replace(true) {
                writer.execute("UPDATE booru_posts SET width=123 WHERE post_id='1'", []).unwrap();
                writer.execute("UPDATE booru_posts SET height=456 WHERE post_id='500001'", []).unwrap();
                put(&writer, "1000001");
                let checkpoint: (i64, i64, i64) = writer.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [],
                    |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
                assert_eq!(checkpoint, (0,0,0), "compression must not pin the WAL");
            }
        });
        assert_eq!(read, 2);
        promote(&c, SITE, &pack).unwrap();
        // Both changed ranges and the newly inserted range remain dirty,
        // including the edit already visible in the later range snapshot.
        let (next, read) = prepare(&c, &pack, |_, _| {});
        assert_eq!(read, 3);
        assert_eq!(next.posts, 3);
        assert_eq!(contents(&next), full(&c));
        promote(&c, SITE, &next).unwrap();
        assert_eq!(prepare(&c, &next, |_, _| {}).1, 0);
    }

    #[test]
    fn opaque_ids_and_missing_triggers_force_full_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let c = fixture(&tmp.path().join("opaque.db"));
        put(&c, "1");
        let (published, _) = prepare(&c, &empty(), |_, _| {});
        promote(&c, SITE, &published).unwrap();
        put(&c, "001");
        let (opaque, count) = prepare(&c, &published, |_, _| {});
        assert_eq!(count, 2);
        assert_eq!(contents(&opaque), full(&c));
        promote(&c, SITE, &opaque).unwrap();
        assert_eq!(prepare(&c, &opaque, |_, _| {}).1, 2);
        c.execute("DELETE FROM booru_posts WHERE post_id='001'", []).unwrap();
        let (fixed, _) = prepare(&c, &opaque, |_, _| {});
        promote(&c, SITE, &fixed).unwrap();
        assert_eq!(prepare(&c, &fixed, |_, _| {}).1, 0);
        c.execute_batch("DROP TRIGGER booru_contribution_v1_new;
                         UPDATE booru_posts SET tags='[\"missed\"]',tags_ids=NULL WHERE post_id='1';").unwrap();
        install(&c).unwrap();
        let (recovered, count) = prepare(&c, &fixed, |_, _| {});
        assert_eq!(count, 1);
        assert_eq!(contents(&recovered), full(&c));
    }

    #[test]
    fn dirty_triggers_track_visibility_moves_deletes_and_dictionary_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let c = fixture(&tmp.path().join("writes.db"));
        for id in ["1", "2", "500001", "1000001", "1500001"] { put(&c, id); }
        c.execute("UPDATE booru_posts SET via_hydrus=1 WHERE post_id='2'", []).unwrap();
        let (published, _) = prepare(&c, &empty(), |_, _| {});
        promote(&c, SITE, &published).unwrap();
        let mut plan = c.prepare(&format!("EXPLAIN QUERY PLAN {EXPORT_ROWS}
            AND post_id BETWEEN ?2 AND ?3 AND LENGTH(post_id)=?4 ORDER BY post_id")).unwrap();
        let details: Vec<String> = plan.query_map(params![SITE, "500000", "999999", 6], |r| r.get(3))
            .unwrap().map(|r| r.unwrap()).collect();
        assert!(details.iter().any(|line| line.contains("SEARCH p USING INDEX")
            && line.contains("post_id>?") && line.contains("post_id<?")), "{details:?}");
        drop(plan);
        c.execute("UPDATE booru_posts SET via_hydrus=0 WHERE post_id='2'", []).unwrap();
        c.execute("UPDATE booru_posts SET post_id='500002' WHERE post_id='1000001'", []).unwrap();
        c.execute("DELETE FROM booru_posts WHERE post_id='500001'", []).unwrap();
        let (changed, count) = prepare(&c, &published, |_, _| {});
        assert_eq!(count, 3);
        assert_eq!(contents(&changed), full(&c));
        promote(&c, SITE, &changed).unwrap();
        c.execute("UPDATE booru_tag_names SET name='tag_renamed' WHERE name='tag_a'", []).unwrap();
        let (renamed, count) = prepare(&c, &changed, |_, _| {});
        assert_eq!(count, 4);
        assert_eq!(contents(&renamed), full(&c));
        promote(&c, SITE, &renamed).unwrap();
        c.execute("UPDATE booru_posts SET file_url='https://example.test/new.jpg' WHERE post_id='1'", []).unwrap();
        let (updated, count) = prepare(&c, &renamed, |_, _| {});
        assert_eq!(count, 2);
        assert_eq!(contents(&updated), full(&c));
    }

    #[test]
    fn index_intervals_cover_numeric_edges() {
        assert_eq!(intervals(0).iter().map(|(_, _, n)| *n).collect::<Vec<_>>(), vec![1,2,3,4,5,6]);
        assert_eq!(intervals(1), vec![("500000".into(), "999999".into(), 6)]);
        assert_eq!(intervals(i64::MAX / SHARD_ID_SPAN).last().unwrap().1, i64::MAX.to_string());
        for id in ["-1", "001", "+2", "a", "9223372036854775808", ""] { assert!(!valid_id(id)); }
        assert!(valid_id("9223372036854775807"));
    }
}
