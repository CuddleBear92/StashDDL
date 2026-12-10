//! Reading files straight from a Hydrus client's file storage.
//!
//! Hydrus keeps each file as `<sha256><ext>` in a folder named after the
//! first hex characters of its hash (`f3a/` for "3a…", or `f3ab/` with a
//! finer split). Those folders can be spread over several drives, and each
//! moves as a whole, so StashDDL keeps a small map of prefix -> folder per
//! client (at most 256 or 4096 entries). It never lists the folders' files:
//! a Hydrus collection can hold millions of them, and only the files
//! StashDDL knows are ever looked up, one path check each.
//!
//! The map is learnt from Hydrus (its storage locations, or the paths of
//! files it reports) and from storage folders the user gives. Once known it
//! works without the API, so files keep playing while Hydrus is closed. A
//! folder that can't be reached (unplugged drive, NAS offline) stays in the
//! map, is reported as unreachable, and is used again once it is back. A
//! folder moved to another known root is found there again.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};

use crate::core::Core;
use crate::error::Result;
use crate::hydrus::{Api, HydrusClient};

/// `f3a` / `f3ab` -> `3a` / `3ab`; `None` for other names (thumbnail
/// folders `t3a`, anything else).
pub fn prefix_of_folder(name: &str) -> Option<String> {
    let rest = name.strip_prefix('f')?;
    ((2..=3).contains(&rest.len()) && rest.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| rest.to_ascii_lowercase())
}

/// The prefix -> folder map of a client.
pub fn folder_map(core: &Core, client_id: &str) -> Result<BTreeMap<String, String>> {
    let conn = core.db.conn()?;
    let mut st = conn.prepare("SELECT prefix, dir FROM hydrus_folders WHERE client_id = ?1")?;
    let rows = st
        .query_map([client_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<BTreeMap<_, _>, _>>()?;
    Ok(rows)
}

fn put(core: &Core, client_id: &str, prefix: &str, dir: &str) -> Result<bool> {
    let n = core.db.conn()?.execute(
        "INSERT INTO hydrus_folders (client_id, prefix, dir) VALUES (?1, ?2, ?3)
         ON CONFLICT(client_id, prefix) DO UPDATE SET dir = excluded.dir WHERE dir != excluded.dir",
        params![client_id, prefix, dir],
    )?;
    Ok(n > 0)
}

/// The folder a hash's file is in, by the longest matching prefix.
fn dir_for<'a>(map: &'a BTreeMap<String, String>, sha256: &str) -> Option<&'a String> {
    let h = sha256.to_ascii_lowercase();
    map.get(h.get(..3).unwrap_or(""))
        .or_else(|| map.get(h.get(..2).unwrap_or("")))
}

/// Learn the folder of one file from its full path (as Hydrus reports it).
pub fn learn_from_path(core: &Core, client_id: &str, file_path: &str) -> Result<bool> {
    let p = Path::new(file_path);
    let Some(dir) = p.parent() else {
        return Ok(false);
    };
    let Some(prefix) = dir
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(prefix_of_folder)
    else {
        return Ok(false);
    };
    put(core, client_id, &prefix, &dir.to_string_lossy())
}

/// Find `fXX` folders directly inside a root folder (names only: one
/// directory listing of a few hundred entries, never the files inside).
fn folders_in_root(root: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let prefix = prefix_of_folder(&name)?;
            e.file_type().ok()?.is_dir().then(|| (prefix, e.path()))
        })
        .collect()
}

/// Roots worth looking in: the user's storage folders and the parents of
/// every folder already in the map.
fn known_roots(c: &HydrusClient, map: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    c.storage_roots
        .iter()
        .map(PathBuf::from)
        .chain(
            map.values()
                .filter_map(|d| Path::new(d).parent().map(Path::to_path_buf)),
        )
        .filter(|r| seen.insert(r.clone()))
        .collect()
}

/// Bring the map up to date without the API: add the user's storage
/// folders, find moved folders under the known roots, and count the ones
/// that can't be reached. Returns `(folders, unreachable)`.
pub fn refresh(core: &Core, c: &HydrusClient) -> Result<(i64, i64)> {
    let mut map = folder_map(core, &c.id)?;
    for root in &c.storage_roots {
        for (prefix, dir) in folders_in_root(Path::new(root)) {
            if map.get(&prefix).map(|d| Path::new(d).is_dir()) != Some(true) {
                put(core, &c.id, &prefix, &dir.to_string_lossy())?;
                map.insert(prefix, dir.to_string_lossy().into());
            }
        }
    }
    let missing: Vec<String> = map
        .iter()
        .filter(|(_, d)| !Path::new(d).is_dir())
        .map(|(p, _)| p.clone())
        .collect();
    let mut unreachable = missing.len() as i64;
    if !missing.is_empty() {
        // Moved: the same `fXX` folder under another known root.
        let roots = known_roots(c, &map);
        for prefix in missing {
            let found = roots
                .iter()
                .map(|r| r.join(format!("f{prefix}")))
                .find(|d| d.is_dir());
            if let Some(d) = found {
                put(core, &c.id, &prefix, &d.to_string_lossy())?;
                unreachable -= 1;
            }
        }
    }
    Ok((map.len() as i64, unreachable))
}

/// Rebuild a client's map from scratch: from Hydrus's storage locations if
/// it can say, the user's storage folders, and files Hydrus reports.
pub async fn rebuild(core: &Arc<Core>, c: &HydrusClient) -> Result<(i64, i64)> {
    let api = Api::new(c)?;
    let mut learnt: BTreeMap<String, String> = BTreeMap::new();
    if let Ok(Some(locations)) = api.storage_locations().await {
        for (path, prefixes) in locations {
            for p in prefixes {
                if let Some(prefix) = prefix_of_folder(&p) {
                    learnt.insert(prefix, Path::new(&path).join(&p).to_string_lossy().into());
                }
            }
        }
    }
    {
        let conn = core.db.conn()?;
        // Keep what was there if nothing new could be learnt (Hydrus closed,
        // drive unplugged): a rebuild then only adds.
        if !learnt.is_empty() {
            conn.execute("DELETE FROM hydrus_folders WHERE client_id = ?1", [&c.id])?;
        }
    }
    for (prefix, dir) in &learnt {
        put(core, &c.id, prefix, dir)?;
    }
    // Ask Hydrus where a few files it has are, for prefixes still unknown.
    let map = folder_map(core, &c.id)?;
    let samples: Vec<String> = {
        let conn = core.db.conn()?;
        let mut st = conn.prepare(
            "SELECT sha256 FROM hydrus_files WHERE client_id = ?1 AND state = 'present' ORDER BY checked_at DESC LIMIT 2000",
        )?;
        let rows = st
            .query_map([&c.id], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut seen = HashSet::new();
        rows.into_iter()
            .filter(|h| {
                dir_for(&map, h).is_none() && seen.insert(h.get(..2).unwrap_or("").to_string())
            })
            .collect()
    };
    for h in samples {
        match api.file_path(&h).await {
            Ok(Some(p)) => {
                learn_from_path(core, &c.id, &p)?;
            }
            Ok(None) => {}
            Err(_) => break,
        }
    }
    let r = refresh(core, c)?;
    if core
        .hydrus
        .set_progress(&c.id, |p| (p.folders, p.folders_unreachable) = r)
    {
        crate::hydrus::emit_status(core);
    }
    Ok(r)
}

/// Where a Hydrus client keeps a file, if it has it and the folder is
/// reachable right now.
pub fn file_in_client(core: &Core, client_id: &str, sha256: &str) -> Option<PathBuf> {
    let conn = core.db.conn().ok()?;
    let ext: Option<String> = conn
        .query_row(
            "SELECT ext FROM hydrus_files WHERE client_id = ?1 AND sha256 = ?2 AND state IN ('present', 'trashed')",
            params![client_id, sha256.to_ascii_lowercase()],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
        .flatten();
    let ext = ext?;
    let map = folder_map(core, client_id).ok()?;
    let dir = dir_for(&map, sha256)?;
    let path = Path::new(dir).join(format!("{}{ext}", sha256.to_ascii_lowercase()));
    path.is_file().then_some(path)
}

/// Whether any configured Hydrus client has this file (from lookups).
pub fn known_in_hydrus(core: &Core, sha256: &str) -> bool {
    let clients = core.settings().hydrus.clients;
    if clients.is_empty() {
        return false;
    }
    let Ok(conn) = core.db.conn() else {
        return false;
    };
    known_in_hydrus_on(&conn, &clients, sha256)
}

/// `known_in_hydrus` on a connection the caller already holds.
pub fn known_in_hydrus_on(
    conn: &r2d2_sqlite::rusqlite::Connection,
    clients: &[crate::hydrus::HydrusClient],
    sha256: &str,
) -> bool {
    if clients.is_empty() {
        return false;
    }
    let Ok(mut st) = conn.prepare_cached(
        "SELECT client_id FROM hydrus_files WHERE sha256 = ?1 AND state = 'present'",
    ) else {
        return false;
    };
    let Ok(rows) = st.query_map([sha256.to_ascii_lowercase()], |r| r.get::<_, String>(0)) else {
        return false;
    };
    #[allow(clippy::let_and_return)]
    let has = rows.flatten().any(|id| clients.iter().any(|c| c.id == id));
    has
}

/// Whether any Hydrus client has this file: `Some(path)` with the path
/// when its storage folder can be reached right now, `Some(None)` when it
/// has it but the folder can't be reached (drive unplugged, never mapped).
pub fn hydrus_copy(core: &Core, sha256: &str) -> Option<Option<String>> {
    let clients = core.settings().hydrus.clients;
    if clients.is_empty() {
        return None;
    }
    if let Some(p) = clients
        .iter()
        .find_map(|c| file_in_client(core, &c.id, sha256))
    {
        return Some(Some(p.to_string_lossy().into_owned()));
    }
    let ids: Vec<&str> = clients.iter().map(|c| c.id.as_str()).collect();
    let conn = core.db.conn().ok()?;
    let mut st = conn
        .prepare_cached(
            "SELECT client_id FROM hydrus_files WHERE sha256 = ?1 AND state = 'present'",
        )
        .ok()?;
    let has = st
        .query_map([sha256.to_ascii_lowercase()], |r| r.get::<_, String>(0))
        .ok()?
        .flatten()
        .any(|id| ids.contains(&id.as_str()));
    has.then_some(None)
}

/// A library file's copy in any Hydrus client (first in settings order),
/// for playing it when StashDDL's own copy isn't on disk.
pub fn library_file_in_hydrus(core: &Core, library_id: i64) -> Option<String> {
    let sha: String = core
        .db
        .conn()
        .ok()?
        .query_row(
            "SELECT sha256 FROM library_files WHERE id = ?1",
            [library_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .ok()
        .flatten()
        .flatten()?;
    core.settings()
        .hydrus
        .clients
        .iter()
        .find_map(|c| file_in_client(core, &c.id, &sha))
        .map(|p| p.to_string_lossy().into_owned())
}

/// Hydrus's thumbnail of a library file, from its storage: `tXX/<hash>.thumbnail`
/// next to the file's `fXX` folder (where Hydrus keeps them unless they
/// were moved apart).
pub fn library_thumb_in_hydrus(core: &Core, library_id: i64) -> Option<String> {
    let file = PathBuf::from(library_file_in_hydrus(core, library_id)?);
    let dir = file.parent()?;
    let name = dir.file_name()?.to_str()?;
    let prefix = prefix_of_folder(name)?;
    let sha = file.file_stem()?.to_str()?;
    let thumb = dir
        .parent()?
        .join(format!("t{prefix}"))
        .join(format!("{sha}.thumbnail"));
    thumb
        .is_file()
        .then(|| thumb.to_string_lossy().into_owned())
}

/// A file only Hydrus has, that can't be read now: its storage folder
/// can't be reached and no client that has it is online.
pub fn unreachable(core: &Core, library_id: i64) -> bool {
    library_file_in_hydrus(core, library_id).is_none()
        && api_source_for_library(core, library_id).is_none()
}

/// A client that can send a library file's bytes through its API right
/// now (online and has it), for when no copy on disk can be reached.
pub fn api_source_for_library(
    core: &Core,
    library_id: i64,
) -> Option<(crate::hydrus::Api, String)> {
    let conn = core.db.conn().ok()?;
    let sha: String = conn
        .query_row(
            "SELECT sha256 FROM library_files WHERE id = ?1",
            [library_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .ok()
        .flatten()
        .flatten()?
        .to_ascii_lowercase();
    let mut st = conn
        .prepare_cached(
            "SELECT client_id FROM hydrus_files WHERE sha256 = ?1 AND state = 'present'",
        )
        .ok()?;
    let ids: Vec<String> = st.query_map([&sha], |r| r.get(0)).ok()?.flatten().collect();
    let c = core
        .settings()
        .hydrus
        .clients
        .into_iter()
        .find(|c| c.enabled && ids.contains(&c.id) && core.hydrus.is_online(&c.id))?;
    Some((crate::hydrus::Api::new(&c).ok()?, sha))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names() {
        assert_eq!(prefix_of_folder("f3a").as_deref(), Some("3a"));
        assert_eq!(prefix_of_folder("f3AB").as_deref(), Some("3ab"));
        assert_eq!(prefix_of_folder("t3a"), None);
        assert_eq!(prefix_of_folder("f3"), None);
        assert_eq!(prefix_of_folder("fzz"), None);
        let map: BTreeMap<String, String> = [
            ("3a".to_string(), "A".to_string()),
            ("3bc".to_string(), "B".to_string()),
        ]
        .into();
        assert_eq!(dir_for(&map, "3A00ff").map(String::as_str), Some("A"));
        assert_eq!(dir_for(&map, "3bcd").map(String::as_str), Some("B"));
        assert_eq!(dir_for(&map, "3b00"), None);
    }

    #[tokio::test]
    async fn thumbnails_and_unreachable_files() {
        let tmp = std::env::temp_dir().join(format!("stashddl-hstore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            crate::settings::Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        let mut s = core.settings();
        s.hydrus.clients = vec![HydrusClient {
            id: "h1".into(),
            // Nothing listens here: never online.
            url: "http://127.0.0.1:9".into(),
            ..Default::default()
        }];
        core.update_settings(s).unwrap();
        let sha = format!("3a{}", "0".repeat(62));
        let store = tmp.join("client_files");
        std::fs::create_dir_all(store.join("f3a")).unwrap();
        std::fs::create_dir_all(store.join("t3a")).unwrap();
        std::fs::write(store.join("f3a").join(format!("{sha}.mp4")), "video").unwrap();
        std::fs::write(store.join("t3a").join(format!("{sha}.thumbnail")), "jpg").unwrap();
        let conn = core.db.conn().unwrap();
        conn.execute(
            "INSERT INTO hydrus_files (client_id, sha256, state, ext, checked_at) VALUES ('h1', ?1, 'present', '.mp4', 0)",
            [&sha],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, sha256, completed_at)
             VALUES ('kemono', 'patreon', '1', '1', 'u', '/gone/a.mp4', 'a.mp4', ?1, 0)",
            [&sha],
        )
        .unwrap();
        let id = conn.last_insert_rowid();
        drop(conn);
        put(&core, "h1", "3a", &store.join("f3a").to_string_lossy()).unwrap();
        assert!(library_thumb_in_hydrus(&core, id)
            .unwrap()
            .ends_with(".thumbnail"));
        assert!(!unreachable(&core, id));
        // The drive is unplugged and Hydrus is closed: not reachable (but
        // not missing).
        std::fs::remove_dir_all(&store).unwrap();
        assert!(library_thumb_in_hydrus(&core, id).is_none());
        assert!(unreachable(&core, id));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
