//! Everything StashDDL keeps about a post's files, for the details views
//! (post page list, media viewer panel): the library record, the download
//! record, the file on disk and which Hydrus clients have it.

use std::collections::BTreeMap;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::core::Core;
use crate::error::Result;
use crate::sites::SiteId;

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDetails {
    /// The file's remote URL (matches `MediaFile.url`).
    pub url: String,
    pub library: Option<LibraryDetails>,
    pub download: Option<DownloadDetails>,
    pub disk: Option<DiskDetails>,
    /// Names of the Hydrus clients that have the file.
    pub hydrus: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryDetails {
    pub id: i64,
    pub dest: String,
    pub name: String,
    pub sha256: Option<String>,
    pub md5: Option<String>,
    pub size: Option<i64>,
    /// When the download finished (unix seconds).
    pub completed_at: i64,
    /// When the file host says it was uploaded (unix seconds).
    pub uploaded: Option<i64>,
    pub quality: Option<String>,
    pub original_url: Option<String>,
    pub extracted_to: Option<String>,
    pub revision: Option<String>,
    /// Set once the library check found the file gone (unix seconds).
    pub missing_at: Option<i64>,
    /// Read from the file itself (pictures and videos).
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
    /// When the library check last looked at it (unix seconds).
    pub checked_at: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadDetails {
    pub id: i64,
    pub status: String,
    pub error: Option<String>,
    pub attempts: i64,
    pub total_bytes: Option<i64>,
    pub done_bytes: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub next_attempt_at: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskDetails {
    pub path: String,
    pub exists: bool,
    pub size: Option<u64>,
    /// File times on disk (unix seconds), where the system gives them.
    pub modified: Option<i64>,
    pub created: Option<i64>,
}

fn unix(t: std::io::Result<std::time::SystemTime>) -> Option<i64> {
    t.ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

fn disk(path: &str) -> DiskDetails {
    match std::fs::metadata(path) {
        Ok(m) => DiskDetails {
            path: path.to_string(),
            exists: true,
            size: m.is_file().then(|| m.len()),
            modified: unix(m.modified()),
            created: unix(m.created()),
        },
        Err(_) => DiskDetails {
            path: path.to_string(),
            exists: false,
            size: None,
            modified: None,
            created: None,
        },
    }
}

impl Core {
    pub fn file_details(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<Vec<FileDetails>> {
        let clients = self.settings().hydrus.clients;
        let mut out: BTreeMap<String, FileDetails> = BTreeMap::new();
        let conn = self.db.conn()?;
        // The same post on any site (a file can be saved through another
        // site's copy of it); the caller matches files by URL or library id.
        let _ = (site, creator_id);
        let key = params![service, post_id];
        {
            let mut st = conn.prepare(
                "SELECT url, id, dest, name, sha256, md5, size, completed_at, uploaded, quality, original_url,
                        extracted_to, revision, missing_at, width, height, duration_ms, checked_at
                 FROM library_files WHERE service = ?1 AND post_id = ?2",
            )?;
            let rows = st.query_map(key, |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    LibraryDetails {
                        id: r.get(1)?,
                        dest: r.get(2)?,
                        name: r.get(3)?,
                        sha256: r.get(4)?,
                        md5: r.get(5)?,
                        size: r.get(6)?,
                        completed_at: r.get(7)?,
                        uploaded: r.get(8)?,
                        quality: r.get(9)?,
                        original_url: r.get(10)?,
                        extracted_to: r.get(11)?,
                        revision: r.get(12)?,
                        missing_at: r.get(13)?,
                        width: r.get(14)?,
                        height: r.get(15)?,
                        duration_ms: r.get(16)?,
                        checked_at: r.get(17)?,
                    },
                ))
            })?;
            for row in rows {
                let (url, lib) = row?;
                let e = out.entry(url.clone()).or_default();
                e.url = url;
                e.library = Some(lib);
            }
        }
        {
            // Newest record per URL.
            let mut st = conn.prepare(
                "SELECT url, id, status, error, attempts, total_bytes, done_bytes, created_at, updated_at,
                        next_attempt_at, dest
                 FROM downloads WHERE service = ?1 AND post_id = ?2
                 ORDER BY id",
            )?;
            let rows = st.query_map(key, |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    DownloadDetails {
                        id: r.get(1)?,
                        status: r.get(2)?,
                        error: r.get(3)?,
                        attempts: r.get(4)?,
                        total_bytes: r.get(5)?,
                        done_bytes: r.get(6)?,
                        created_at: r.get(7)?,
                        updated_at: r.get(8)?,
                        next_attempt_at: r.get(9)?,
                    },
                    r.get::<_, String>(10)?,
                ))
            })?;
            for row in rows {
                let (url, dl, dest) = row?;
                let e = out.entry(url.clone()).or_default();
                e.url = url;
                e.download = Some(dl);
                if e.library.is_none() {
                    e.disk = Some(disk(&dest));
                }
            }
        }
        if !clients.is_empty() {
            let mut st = conn.prepare_cached(
                "SELECT client_id FROM hydrus_files WHERE sha256 = ?1 AND state = 'present'",
            )?;
            for e in out.values_mut() {
                let Some(sha) = e.library.as_ref().and_then(|l| l.sha256.clone()) else {
                    continue;
                };
                let ids: Vec<String> = st
                    .query_map([sha.to_ascii_lowercase()], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?;
                e.hydrus = clients
                    .iter()
                    .filter(|c| ids.contains(&c.id))
                    .map(|c| c.name.clone())
                    .collect();
            }
        }
        drop(conn);
        for e in out.values_mut() {
            if let Some(l) = &e.library {
                e.disk = Some(disk(&l.dest));
            }
        }
        Ok(out.into_values().collect())
    }

    /// One library file's details by its id (a booru file has no site
    /// post to look it up by).
    pub fn library_file_details(&self, id: i64) -> Result<Option<FileDetails>> {
        let clients = self.settings().hydrus.clients;
        let conn = self.db.conn()?;
        let found = conn
            .query_row(
                "SELECT url, id, dest, name, sha256, md5, size, completed_at, uploaded, quality, original_url,
                        extracted_to, revision, missing_at, width, height, duration_ms, checked_at
                 FROM library_files WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        LibraryDetails {
                            id: r.get(1)?,
                            dest: r.get(2)?,
                            name: r.get(3)?,
                            sha256: r.get(4)?,
                            md5: r.get(5)?,
                            size: r.get(6)?,
                            completed_at: r.get(7)?,
                            uploaded: r.get(8)?,
                            quality: r.get(9)?,
                            original_url: r.get(10)?,
                            extracted_to: r.get(11)?,
                            revision: r.get(12)?,
                            missing_at: r.get(13)?,
                            width: r.get(14)?,
                            height: r.get(15)?,
                            duration_ms: r.get(16)?,
                            checked_at: r.get(17)?,
                        },
                    ))
                },
            )
            .optional()?;
        let Some((url, lib)) = found else { return Ok(None) };
        let mut hydrus = Vec::new();
        if let (false, Some(sha)) = (clients.is_empty(), lib.sha256.clone()) {
            let mut st = conn.prepare_cached("SELECT client_id FROM hydrus_files WHERE sha256 = ?1 AND state = 'present'")?;
            let ids: Vec<String> = st
                .query_map([sha.to_ascii_lowercase()], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            hydrus = clients.iter().filter(|c| ids.contains(&c.id)).map(|c| c.name.clone()).collect();
        }
        drop(conn);
        Ok(Some(FileDetails { url, disk: Some(disk(&lib.dest)), library: Some(lib), download: None, hydrus }))
    }
}
