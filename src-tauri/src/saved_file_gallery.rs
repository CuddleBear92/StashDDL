//! Local per-file galleries, independent of the remote post lists.
use std::{path::Path, sync::Arc};

use r2d2_sqlite::rusqlite::params;
use serde::Serialize;

use crate::{core::Core, error::{Error, Result}, sites::{MediaKind, SiteId}};

type Cursor = (i64, i64, String);

#[derive(Serialize)]
pub struct SavedFilePage {
    items: Vec<File>,
    next: Option<Cursor>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct File {
    id: i64,
    member: String,
    name: String,
    dest: String,
    kind: MediaKind,
    completed_at: i64,
    archive_name: Option<String>,
    sha256: Option<String>,
    sources: Vec<Source>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    site: String,
    service: String,
    creator_id: String,
    post_id: String,
    booru_url: Option<String>,
    booru_label: Option<&'static str>,
}

const FILES_SQL: &str =
    "WITH loose AS (
        SELECT f.id,'' member,f.name,f.dest,f.completed_at,NULL archive_name,f.post_id,f.sha256
        FROM library_files f WHERE f.missing_at IS NULL AND (f.extracted_to IS NULL OR f.extracted_to!=f.dest)
        AND (?1='all' OR (?1='boorus' AND f.post_id LIKE 'booru-%') OR (?1=f.site AND f.post_id NOT LIKE 'booru-%'))
        AND (f.completed_at,f.id,'')<(?2,?3,?4)
        AND NOT EXISTS (SELECT 1 FROM library_files d WHERE d.dest=f.dest AND d.missing_at IS NULL
          AND (d.extracted_to IS NULL OR d.extracted_to!=d.dest)
          AND (?1='all' OR (?1='boorus' AND d.post_id LIKE 'booru-%') OR (?1=d.site AND d.post_id NOT LIKE 'booru-%'))
          AND (d.completed_at,d.id)>(f.completed_at,f.id))
        ORDER BY f.completed_at DESC,f.id DESC LIMIT ?5
    ), members AS (
        SELECT f.id,a.rel_path member,a.rel_path name,f.extracted_to dest,f.completed_at,f.name archive_name,f.post_id,a.sha256
        FROM library_files f CROSS JOIN archive_files a ON a.archive_id=f.id
        WHERE f.extracted_to IS NOT NULL AND f.extracted_missing_at IS NULL
        AND lower(a.rel_path) NOT IN ('thumbs.db','desktop.ini','.ds_store')
        AND lower(a.rel_path) NOT LIKE '%/thumbs.db' AND lower(a.rel_path) NOT LIKE '%/desktop.ini' AND lower(a.rel_path) NOT LIKE '%/.ds_store'
        AND (?1='all' OR (?1='boorus' AND f.post_id LIKE 'booru-%') OR (?1=f.site AND f.post_id NOT LIKE 'booru-%'))
        AND (f.completed_at,f.id,a.rel_path)<(?2,?3,?4)
        ORDER BY f.completed_at DESC,f.id DESC,a.rel_path DESC LIMIT ?5
    )
    SELECT * FROM loose UNION ALL SELECT * FROM members ORDER BY completed_at DESC,id DESC,member DESC LIMIT ?5";

fn source(r: &rusqlite::Row<'_>) -> rusqlite::Result<Source> {
    let post_id: String = r.get(3)?;
    let (booru_url, booru_label) = crate::boorus::parse_queue_post_id(&post_id)
        .map_or((None, None), |(b, id)| (Some(b.post_url(&id)), Some(b.label())));
    Ok(Source { site: r.get(0)?, service: r.get(1)?, creator_id: r.get(2)?, post_id, booru_url, booru_label })
}

fn read(core: &Core, site: &str, cursor: Option<Cursor>, limit: usize) -> Result<SavedFilePage> {
    let cursor = cursor.unwrap_or_else(|| (i64::MAX, i64::MAX, String::new()));
    let mut candidates = {
        let conn = core.db.conn()?;
        let mut query = conn.prepare_cached(FILES_SQL)?;
        let rows = query.query_map(params![site, cursor.0, cursor.1, cursor.2, (limit + 1) as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, String>(6)?, r.get::<_, Option<String>>(7)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let next = if candidates.len() > limit {
        candidates.pop();
        candidates.last().map(|r| (r.4, r.0, r.1.clone()))
    } else { None };

    // A bounded page may contain stale records or a Hydrus-only copy.
    // Probe only its candidates, without holding a database connection or
    // walking an archive folder (which may be on a slow drive).
    let files = candidates.into_iter().filter_map(|(id, member, mut name, mut dest, completed_at, archive_name, post_id, sha256)| {
        if member.is_empty() {
            if !Path::new(&dest).is_file() { return None; }
            if let Some(saved) = crate::boorus::resolved_saved_name(&post_id, &name, &dest) { name = saved; }
        } else {
            let (path, _) = crate::media::checked_member_paths(Path::new(&dest), &member)?;
            dest = path.to_string_lossy().into_owned();
        }
        let kind = MediaKind::from_name(&name);
        Some(File { id, member, name, dest, kind, completed_at, archive_name, sha256, sources: Vec::new() })
    }).collect::<Vec<_>>();
    if files.is_empty() { return Ok(SavedFilePage { items: files, next }); }

    let conn = core.db.conn()?;
    let mut by_dest = conn.prepare_cached(
        "SELECT DISTINCT site,service,creator_id,post_id FROM library_files
         WHERE dest=?1 AND missing_at IS NULL AND (?2 IS NULL OR sha256 IS NULL OR sha256=?2 COLLATE NOCASE)
         ORDER BY site,service,creator_id,post_id",
    )?;
    let mut by_archive = conn.prepare_cached("SELECT site,service,creator_id,post_id FROM library_files WHERE id=?1")?;
    let items = files.into_iter().map(|mut f| -> Result<_> {
        f.sources = if f.member.is_empty() {
            by_dest.query_map(params![f.dest, f.sha256], source)?.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            by_archive.query_map([f.id], source)?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(f)
    }).collect::<Result<_>>()?;
    Ok(SavedFilePage { items, next })
}

#[tauri::command]
pub async fn saved_file_gallery(
    core: tauri::State<'_, Arc<Core>>,
    site: String,
    cursor: Option<Cursor>,
    limit: usize,
) -> Result<SavedFilePage> {
    if !matches!(site.as_str(), "all" | "boorus") { SiteId::parse(&site)?; }
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || read(&core, &site, cursor, limit.clamp(1, 96)))
        .await.map_err(|err| Error::other(err.to_string()))?
}
