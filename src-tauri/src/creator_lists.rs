//! User-owned lists contain only stable creator identities, never local paths,
//! credentials, downloads, subscriptions, or local list IDs.
use std::{collections::HashSet, io::{Cursor, Read, Write}, path::Path, sync::Arc};

use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::{core::Core, error::{Error, Result}, sites::SiteId};

const FORMAT: &str = "argonaut-creator-list";
const VERSION: u32 = 1;
const MAX_LISTS: i64 = 200;
const MAX_CREATORS: usize = 1000;
const MAX_JSON: usize = 4 << 20;
const MAX_IMAGE: usize = 16 << 20;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const KEYWORD: &[u8] = b"Argonaut creator list\0";
// Keyword, compression flag/method, empty language and translated keyword.
const PREFIX: &[u8] = b"Argonaut creator list\0\0\0\0\0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListCreator {
    site: SiteId,
    service: String,
    id: String,
    name: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatorList {
    id: i64,
    name: String,
    creators: Vec<ListCreator>,
    has_cover: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Share {
    format: String,
    version: u32,
    name: String,
    creators: Vec<ListCreator>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum ListEdit {
    Create { name: String },
    Rename { id: i64, name: String },
    Delete { id: i64 },
    Add { id: i64, creator: ListCreator },
    Remove { id: i64, creator: ListCreator },
    Cover { id: i64, path: Option<String> },
}

fn list_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
        return Err(Error::other("Enter a list name up to 256 bytes without control characters."));
    }
    Ok(name.to_owned())
}

fn valid_creator(c: &ListCreator) -> Result<()> {
    if !c.site.services().contains(&c.service.as_str())
        || c.id.is_empty() || c.id.len() > 512 || c.id.trim() != c.id
        || matches!(c.id.as_str(), "." | "..") || c.id.contains(['/', '\\'])
        || c.id.chars().any(char::is_control)
        || c.name.len() > 512 || c.name.chars().any(char::is_control)
    {
        return Err(Error::other("Invalid creator identity in list."));
    }
    Ok(())
}

fn same_creator(a: &ListCreator, b: &ListCreator) -> bool {
    (a.site, &a.service, &a.id) == (b.site, &b.service, &b.id)
}

fn validate_share(mut share: Share) -> Result<Share> {
    if share.format != FORMAT || share.version != VERSION {
        return Err(Error::other("Unsupported Argonaut creator list format."));
    }
    share.name = list_name(&share.name)?;
    if share.creators.len() > MAX_CREATORS {
        return Err(Error::other("A list can contain at most 1000 creators."));
    }
    for c in &share.creators { valid_creator(c)?; }
    let mut seen = HashSet::new();
    share.creators.retain(|c| seen.insert((c.site, c.service.clone(), c.id.clone())));
    Ok(share)
}

fn list_rows(db: &Connection) -> Result<Vec<CreatorList>> {
    let mut st = db.prepare("SELECT id, name, creators, cover_png IS NOT NULL FROM creator_lists ORDER BY name COLLATE NOCASE, id")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, bool>(3)?)))?;
    let mut result = Vec::new();
    for row in rows {
        let (id, name, creators, has_cover) = row?;
        result.push(CreatorList { id, name, creators: serde_json::from_str(&creators)?, has_cover });
    }
    Ok(result)
}

fn insert_list(db: &Connection, share: &Share, cover: Option<&[u8]>) -> Result<i64> {
    let count: i64 = db.query_row("SELECT COUNT(*) FROM creator_lists", [], |r| r.get(0))?;
    if count >= MAX_LISTS { return Err(Error::other("At most 200 creator lists can be saved.")); }
    db.execute("INSERT INTO creator_lists(name, creators, cover_png) VALUES(?1, ?2, ?3)",
        params![share.name, serde_json::to_string(&share.creators)?, cover])?;
    Ok(db.last_insert_rowid())
}

fn read_share(db: &Connection, id: i64) -> Result<(Share, Option<Vec<u8>>)> {
    let (name, creators, cover) = db.query_row("SELECT name, creators, cover_png FROM creator_lists WHERE id=?1", [id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<Vec<u8>>>(2)?)))
        .optional()?.ok_or(Error::NotFound)?;
    Ok((Share { format: FORMAT.into(), version: VERSION, name, creators: serde_json::from_str(&creators)? }, cover))
}

fn edit_members(db: &Connection, id: i64, creator: ListCreator, add: bool) -> Result<()> {
    valid_creator(&creator)?;
    let raw: String = db.query_row("SELECT creators FROM creator_lists WHERE id=?1", [id], |r| r.get(0))
        .optional()?.ok_or(Error::NotFound)?;
    let mut creators: Vec<ListCreator> = serde_json::from_str(&raw)?;
    if add {
        if creators.iter().any(|c| same_creator(c, &creator)) { return Ok(()); }
        if creators.len() >= MAX_CREATORS { return Err(Error::other("A list can contain at most 1000 creators.")); }
        creators.push(creator);
    } else {
        creators.retain(|c| !same_creator(c, &creator));
    }
    db.execute("UPDATE creator_lists SET creators=?2 WHERE id=?1", params![id, serde_json::to_string(&creators)?])?;
    Ok(())
}

fn bounded_read(path: &Path, max: usize) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let md = file.metadata()?;
    if !md.is_file() || md.len() > max as u64 {
        return Err(Error::other("Choose a regular file within the size limit."));
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max { return Err(Error::other("The selected file is too large.")); }
    Ok(bytes)
}

fn cover_png(bytes: &[u8]) -> Result<Vec<u8>> {
    let format = image::guess_format(bytes).map_err(|_| Error::other("Choose a supported image file."))?;
    if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP | image::ImageFormat::Gif | image::ImageFormat::Bmp) {
        return Err(Error::other("Choose a PNG, JPEG, WebP, GIF or BMP image."));
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(96 << 20);
    reader.limits(limits);
    let image = reader.decode().map_err(|e| Error::other(format!("Could not read cover (maximum 4096 × 4096): {e}")))?;
    let mut out = Cursor::new(Vec::new());
    image.thumbnail(1024, 1024).write_to(&mut out, image::ImageFormat::Png).map_err(|e| Error::other(e.to_string()))?;
    Ok(out.into_inner())
}

fn crc(bytes: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(bytes);
    c.sum()
}

fn share_png(mut png: Vec<u8>, json: &[u8]) -> Result<Vec<u8>> {
    // Both default and custom covers are encoded locally. Insert standard
    // uncompressed UTF-8 iTXt immediately before IEND.
    if !png.starts_with(PNG) || !png.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82") || json.len() > MAX_JSON {
        return Err(Error::other("Could not create a shareable PNG."));
    }
    let end = png.split_off(png.len() - 12);
    png.extend_from_slice(&((PREFIX.len() + json.len()) as u32).to_be_bytes());
    let start = png.len();
    png.extend_from_slice(b"iTXt");
    png.extend_from_slice(PREFIX);
    png.extend_from_slice(json);
    let checksum = crc(&png[start..]);
    png.extend_from_slice(&checksum.to_be_bytes());
    png.extend(end);
    Ok(png)
}

fn png_json(png: &[u8]) -> Result<&[u8]> {
    if !png.starts_with(PNG) { return Err(Error::other("Not a PNG file.")); }
    let mut rest = &png[PNG.len()..];
    let mut found = None;
    while rest.len() >= 12 {
        let length = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        let end = length.checked_add(12).filter(|n| *n <= rest.len())
            .ok_or_else(|| Error::other("Truncated or malformed PNG chunk."))?;
        let chunk = &rest[4..end-4];
        if crc(chunk) != u32::from_be_bytes(rest[end-4..end].try_into().unwrap()) {
            return Err(Error::other("PNG chunk checksum failed."));
        }
        let (kind, data) = chunk.split_at(4);
        if kind == b"iTXt" && data.starts_with(KEYWORD) {
            let json = data.strip_prefix(PREFIX).ok_or_else(|| Error::other("Unsupported creator list PNG metadata."))?;
            if found.is_some() || json.len() > MAX_JSON {
                return Err(Error::other("Duplicate or oversized creator list PNG metadata."));
            }
            found = Some(json);
        }
        rest = &rest[end..];
        if kind == b"IEND" {
            if !data.is_empty() || !rest.is_empty() { return Err(Error::other("Malformed PNG ending.")); }
            return found.ok_or_else(|| Error::other("This PNG has no Argonaut creator list. Send the original PNG file; image sharing services can remove its metadata."));
        }
    }
    Err(Error::other("Incomplete creator list PNG."))
}

fn import_file(path: &Path) -> Result<(Share, Option<Vec<u8>>)> {
    let bytes = bounded_read(path, MAX_IMAGE)?;
    if bytes.starts_with(PNG) {
        let share = validate_share(serde_json::from_slice(png_json(&bytes)?)?)?;
        // Re-encode with limits so a cover keeps no imported metadata.
        return Ok((share, Some(cover_png(&bytes)?)));
    }
    if bytes.len() > MAX_JSON { return Err(Error::other("The creator list JSON is too large.")); }
    Ok((validate_share(serde_json::from_slice(&bytes)?)?, None))
}

fn export_file(path: &Path, share: &Share, cover: Option<Vec<u8>>, png: bool) -> Result<()> {
    let json = serde_json::to_vec_pretty(share)?;
    if json.len() > MAX_JSON { return Err(Error::other("The creator list JSON is too large.")); }
    let bytes = if png {
        let cover = match cover {
            Some(png) => png,
            None => cover_png(include_bytes!("../../src/assets/argonaut-logo.webp"))?,
        };
        share_png(cover, &json)?
    } else { json };
    let parent = path.parent().ok_or_else(|| Error::other("Choose a destination folder."))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[tauri::command]
pub fn creator_lists(core: State<'_, Arc<Core>>) -> Result<Vec<CreatorList>> {
    let conn = core.db.conn()?;
    list_rows(&conn)
}

#[tauri::command]
pub async fn edit_creator_list(core: State<'_, Arc<Core>>, edit: ListEdit) -> Result<i64> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let cover = match &edit {
            ListEdit::Cover { path: Some(path), .. } => Some(cover_png(&bounded_read(Path::new(path), MAX_IMAGE)?)?),
            _ => None,
        };
        let mut conn = core.db.conn()?;
        let tx = conn.write_transaction()?;
        let id = match edit {
            ListEdit::Create { name } => insert_list(&tx, &Share {
                format: FORMAT.into(), version: VERSION, name: list_name(&name)?, creators: vec![],
            }, None)?,
            ListEdit::Rename { id, name } => {
                if tx.execute("UPDATE creator_lists SET name=?2 WHERE id=?1", params![id, list_name(&name)?])? == 0 { return Err(Error::NotFound); }
                id
            }
            ListEdit::Delete { id } => { tx.execute("DELETE FROM creator_lists WHERE id=?1", [id])?; id }
            ListEdit::Add { id, creator } => { edit_members(&tx, id, creator, true)?; id }
            ListEdit::Remove { id, creator } => { edit_members(&tx, id, creator, false)?; id }
            ListEdit::Cover { id, .. } => {
                if tx.execute("UPDATE creator_lists SET cover_png=?2 WHERE id=?1", params![id, cover])? == 0 { return Err(Error::NotFound); }
                id
            }
        };
        tx.commit()?;
        Ok(id)
    }).await.map_err(|e| Error::other(e.to_string()))?
}

#[tauri::command]
pub fn creator_list_cover(core: State<'_, Arc<Core>>, id: i64) -> Result<Option<String>> {
    let cover: Option<Vec<u8>> = core.db.conn()?.query_row("SELECT cover_png FROM creator_lists WHERE id=?1", [id], |r| r.get(0))?;
    Ok(cover.map(|b| format!("data:image/png;base64,{}", STANDARD.encode(b))))
}

#[tauri::command]
pub async fn export_creator_list(core: State<'_, Arc<Core>>, id: i64, path: String, png: bool) -> Result<()> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (share, cover) = {
            let conn = core.db.conn()?;
            read_share(&conn, id)?
        };
        export_file(Path::new(&path), &share, cover, png)
    }).await.map_err(|e| Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn import_creator_list(core: State<'_, Arc<Core>>, path: String) -> Result<i64> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (share, cover) = import_file(Path::new(&path))?;
        let mut conn = core.db.conn()?;
        let tx = conn.write_transaction()?;
        let id = insert_list(&tx, &share, cover.as_deref())?;
        tx.commit()?;
        Ok(id)
    }).await.map_err(|e| Error::other(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Share {
        Share { format: FORMAT.into(), version: VERSION, name: "Example list 🌟".into(),
            creators: vec![ListCreator { site: SiteId::Pawchive, service: "patreon".into(), id: "123".into(), name: "Fixture creator".into() }] }
    }

    #[test]
    fn creator_lists_round_trip_and_keep_distinct_site_ids() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&dir.path().join("test.db")).unwrap();
        let conn = db.conn().unwrap();
        let share = fixture();
        let id = insert_list(&conn, &share, None).unwrap();
        edit_members(&conn, id, share.creators[0].clone(), true).unwrap();
        let mut second = share.creators[0].clone();
        second.site = SiteId::Cumst;
        edit_members(&conn, id, second.clone(), true).unwrap();
        let (list, cover) = read_share(&conn, id).unwrap();
        assert_eq!(list.creators.len(), 2);
        assert!(cover.is_none());
        for png in [false, true] {
            let path = dir.path().join(if png { "list.png" } else { "list.json" });
            export_file(&path, &list, None, png).unwrap();
            let (imported, cover) = import_file(&path).unwrap();
            assert_eq!(imported.name, list.name);
            assert_eq!(imported.creators, list.creators);
            assert_eq!(cover.is_some(), png);
            assert_ne!(insert_list(&conn, &imported, cover.as_deref()).unwrap(), id);
        }
        edit_members(&conn, id, second, false).unwrap();
        assert_eq!(read_share(&conn, id).unwrap().0.creators.len(), 1);
        assert_eq!(list_rows(&conn).unwrap().len(), 3);
    }

    #[test]
    fn creator_list_rejects_malformed_and_unrelated_imports() {
        let mut share = fixture();
        share.creators.push(share.creators[0].clone());
        assert_eq!(validate_share(share).unwrap().creators.len(), 1);
        let mut invalid = fixture();
        invalid.creators[0].id = "..".into();
        assert!(validate_share(invalid).is_err());
        let mut invalid = fixture();
        invalid.version = 999;
        assert!(validate_share(invalid).is_err());
        let plain = cover_png(include_bytes!("../../src/assets/argonaut-logo.webp")).unwrap();
        assert!(png_json(&plain).is_err());
        let mut shared = share_png(plain, &serde_json::to_vec(&fixture()).unwrap()).unwrap();
        let i = shared.windows(PREFIX.len()).position(|v| v == PREFIX).unwrap();
        shared[i + PREFIX.len()] ^= 1;
        assert!(png_json(&shared).is_err());
        shared.truncate(30);
        assert!(png_json(&shared).is_err());
    }
}
