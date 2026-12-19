//! SQLite-only attachment hints for each page of the Browse files gallery.
use crate::{core::Core, error::{Error, Result}, sites::{MediaFile, SiteId}};
use r2d2_sqlite::rusqlite::params;
use serde::{Deserialize, Serialize};
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowseFilePost { site: SiteId, service: String, creator_id: String, post_id: String }
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowseSavedFile {
    id: i64, url: String, name: String, sha256: Option<String>, quality: Option<String>, original_url: Option<String>, extracted: bool, same_source: bool,
}
#[derive(Serialize)]
pub struct BrowseFileIndex { files: Vec<MediaFile>, saved: Vec<BrowseSavedFile> }
impl Core {
    pub(crate) fn browse_file_index(&self, posts: &[BrowseFilePost]) -> Result<Vec<BrowseFileIndex>> {
        if posts.len() > 512 { return Err(Error::other("Too many posts in one file gallery page")); }
        let conn = self.db.conn()?;
        let mut saved = conn.prepare_cached(
            "SELECT id, url, name, sha256, quality, original_url,
                    (extracted_to IS NOT NULL AND extracted_missing_at IS NULL),
                    (site = ?1 AND creator_id = ?3)
             FROM library_files
             WHERE service = ?2 AND post_id = ?4
               AND ((site = ?1 AND creator_id = ?3) OR (site != ?1 AND sha256 IS NOT NULL))
               AND missing_at IS NULL AND revision IS NULL
             ORDER BY quality IS NOT NULL, id",
        )?;
        posts.iter().map(|post| {
            let files = Self::cached_post_on(&conn, post.site, &post.service, &post.creator_id, &post.post_id)?
                .map(|p| p.files).unwrap_or_default();
            let saved = saved.query_map(params![post.site.as_str(), post.service, post.creator_id, post.post_id], |r| Ok(BrowseSavedFile {
                    id: r.get(0)?, url: r.get(1)?, name: r.get(2)?, sha256: r.get(3)?, quality: r.get(4)?,
                    original_url: r.get(5)?, extracted: r.get(6)?, same_source: r.get(7)?,
                }))?.collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(BrowseFileIndex { files, saved })
        }).collect()
    }
}
