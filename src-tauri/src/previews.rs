//! Posts a site has only previews of: low-resolution copies of the files,
//! not the files themselves.
//!
//! Pawchive says so (`has_full: false`, with a `preview_state` such as
//! "pending" while it tries to get the full files); cum.st marks its
//! attachments individually. Other copies can share the same preview files
//! (same sha256), so such a copy is flagged too, and reported to its site
//! when reporting broken posts is on. Flagged Pawchive posts are read again
//! once a day, and the flag is lifted when the full files are there.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};
use crate::reports::Problem;
use crate::sites::{Post, PreviewOnly, SiteId};

/// A flagged post, for the list in Settings.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewPost {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
    pub title: Option<String>,
    pub creator_name: Option<String>,
    /// "site": the site says so; "same-files": the same files as `same_as`'s.
    pub origin: String,
    pub state: Option<String>,
    pub same_as: Option<SiteId>,
    pub files: usize,
    pub first_seen: i64,
    pub checked_at: i64,
    pub resolved_at: Option<i64>,
}

fn hashes_of(p: &Post) -> Vec<String> {
    let mut seen = HashSet::new();
    p.files
        .iter()
        .filter(|f| crate::external::detect(&f.url).is_none())
        .filter_map(|f| f.sha256.as_ref().map(|h| h.to_ascii_lowercase()))
        .filter(|h| seen.insert(h.clone()))
        .collect()
}

impl Core {
    /// Look at posts as they are stored: flag the ones that are only
    /// previews, lift flags that no longer hold.
    pub(crate) fn note_previews(&self, posts: &[Post]) {
        for p in posts {
            if let Err(e) = self.note_preview(p) {
                log::warn!("preview check of {}/{}: {e}", p.site.as_str(), p.id);
            }
        }
    }

    fn note_preview(&self, p: &Post) -> Result<()> {
        let site = p.site.as_str();
        let hashes = hashes_of(p);
        let conn = self.db.conn()?;
        let row: Option<(String, Option<i64>, Option<String>)> = conn
            .query_row(
                "SELECT origin, resolved_at, state FROM preview_posts
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                params![site, p.service, p.creator_id, p.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let t = now();
        if let Some(pv) = &p.preview {
            // The site says it has only previews.
            conn.execute(
                "INSERT INTO preview_posts (site, service, creator_id, post_id, origin, state, hashes, first_seen, checked_at)
                 VALUES (?1, ?2, ?3, ?4, 'site', ?5, ?6, ?7, ?7)
                 ON CONFLICT(site, service, creator_id, post_id) DO UPDATE SET
                   origin = 'site', state = excluded.state, hashes = excluded.hashes,
                   checked_at = excluded.checked_at, resolved_at = NULL, same_as = NULL",
                params![site, p.service, p.creator_id, p.id, pv.state, serde_json::to_string(&hashes)?, t],
            )?;
            let new = !matches!(&row, Some((o, None, _)) if o == "site");
            if new {
                log::info!(
                    "{} has only previews of post {}/{} ({}){}",
                    p.site.label(),
                    p.service,
                    p.id,
                    p.title,
                    pv.state.as_deref().map(|s| format!(", state: {s}")).unwrap_or_default()
                );
            } else if row.as_ref().and_then(|r| r.2.as_deref()) != pv.state.as_deref() {
                log::info!(
                    "{}: previews of post {}/{} now {}",
                    p.site.label(),
                    p.service,
                    p.id,
                    pv.state.as_deref().unwrap_or("?")
                );
            }
            drop(conn);
            return self.flag_same_files(p.site, &p.service, &p.id, &hashes);
        }
        // The site's full post no longer says so: it has the files now.
        if let Some((origin, None, _)) = &row {
            if origin == "site" && p.is_detail {
                conn.execute(
                    "UPDATE preview_posts SET resolved_at = ?5, checked_at = ?5
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                    params![site, p.service, p.creator_id, p.id, t],
                )?;
                log::info!("{} has the full files of post {}/{} now ({})", p.site.label(), p.service, p.id, p.title);
                return Ok(());
            }
        }
        // Another site said its copy is only previews: is this one the same?
        if hashes.is_empty() {
            return Ok(());
        }
        let flagged: Vec<(String, String)> = conn
            .prepare_cached(
                "SELECT site, hashes FROM preview_posts
                 WHERE service = ?1 AND post_id = ?2 AND site != ?3 AND origin = 'site' AND resolved_at IS NULL",
            )?
            .query_map(params![p.service, p.id, site], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let same = flagged.into_iter().find_map(|(other, h)| {
            let theirs: Vec<String> = serde_json::from_str(&h).unwrap_or_default();
            hashes.iter().any(|x| theirs.contains(x)).then(|| other)
        });
        match (same, &row) {
            (Some(other), _) => {
                drop(conn);
                if let Ok(other) = SiteId::parse(&other) {
                    self.flag_copy(p.site, &p.service, &p.creator_id, &p.id, other, &hashes)?;
                }
            }
            (None, Some((origin, None, _))) if origin == "same-files" => {
                // Its files changed: no longer the previews.
                conn.execute(
                    "UPDATE preview_posts SET resolved_at = ?5, checked_at = ?5
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                    params![site, p.service, p.creator_id, p.id, t],
                )?;
                log::info!("{}'s copy of post {}/{} has other files now", p.site.label(), p.service, p.id);
            }
            _ => {}
        }
        Ok(())
    }

    /// The other sites' stored copies of a post `site` has only previews of:
    /// flag the ones with the same files.
    fn flag_same_files(&self, site: SiteId, service: &str, post_id: &str, hashes: &[String]) -> Result<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        let copies: Vec<(String, String, String)> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT site, creator_id, data FROM posts WHERE service = ?1 AND id = ?2 AND site != ?3",
            )?;
            let rows = st
                .query_map(params![service, post_id, site.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<std::result::Result<_, _>>()?;
            rows
        };
        for (other, creator_id, data) in copies {
            let Ok(other) = SiteId::parse(&other) else { continue };
            let Ok(copy) = serde_json::from_str::<Post>(&data) else { continue };
            let theirs = hashes_of(&copy);
            if theirs.iter().any(|h| hashes.contains(h)) {
                self.flag_copy(other, service, &creator_id, post_id, site, &theirs)?;
            }
        }
        Ok(())
    }

    /// Flag a copy that has the same files as `same_as`'s preview-only post.
    fn flag_copy(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
        same_as: SiteId,
        hashes: &[String],
    ) -> Result<()> {
        let t = now();
        let inserted = {
            let conn = self.db.conn()?;
            let was: Option<Option<i64>> = conn
                .query_row(
                    "SELECT resolved_at FROM preview_posts
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                    params![site.as_str(), service, creator_id, post_id],
                    |r| r.get(0),
                )
                .optional()?;
            conn.execute(
                "INSERT INTO preview_posts (site, service, creator_id, post_id, origin, same_as, hashes, first_seen, checked_at)
                 VALUES (?1, ?2, ?3, ?4, 'same-files', ?5, ?6, ?7, ?7)
                 ON CONFLICT(site, service, creator_id, post_id) DO UPDATE SET
                   origin = 'same-files', same_as = excluded.same_as, hashes = excluded.hashes,
                   checked_at = excluded.checked_at, resolved_at = NULL",
                params![site.as_str(), service, creator_id, post_id, same_as.as_str(), serde_json::to_string(hashes)?, t],
            )?;
            !matches!(was, Some(None))
        };
        if inserted {
            log::info!(
                "{}'s copy of post {service}/{post_id} has the same preview files as {}'s",
                site.label(),
                same_as.label()
            );
            self.report_problem(site, service, creator_id, post_id, Problem::PreviewOnly { other: same_as });
        }
        Ok(())
    }

    /// The flag a post's copy on `site` has, for showing it.
    pub fn preview_of(&self, site: SiteId, service: &str, creator_id: &str, post_id: &str) -> Option<PreviewOnly> {
        let conn = self.db.conn().ok()?;
        conn.query_row(
            "SELECT state, same_as, first_seen FROM preview_posts
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 AND resolved_at IS NULL",
            params![site.as_str(), service, creator_id, post_id],
            |r| {
                Ok(PreviewOnly {
                    state: r.get(0)?,
                    same_as: r.get::<_, Option<String>>(1)?.and_then(|s| SiteId::parse(&s).ok()),
                    since: r.get(2)?,
                })
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Flagged posts, the open ones first, newest first.
    pub fn preview_posts(&self, limit: usize) -> Result<Vec<PreviewPost>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare(
            "SELECT v.site, v.service, v.creator_id, v.post_id, p.title, c.name, v.origin, v.state, v.same_as,
                    v.hashes, v.first_seen, v.checked_at, v.resolved_at
             FROM preview_posts v
             LEFT JOIN posts p ON p.site = v.site AND p.service = v.service AND p.creator_id = v.creator_id AND p.id = v.post_id
             LEFT JOIN creators c ON c.site = v.site AND c.service = v.service AND c.id = v.creator_id
             ORDER BY v.resolved_at IS NOT NULL, v.first_seen DESC
             LIMIT ?1",
        )?;
        let rows = st
            .query_map([limit as i64], |r| {
                let site: String = r.get(0)?;
                let hashes: String = r.get(9)?;
                Ok((
                    site,
                    PreviewPost {
                        site: SiteId::Kemono,
                        service: r.get(1)?,
                        creator_id: r.get(2)?,
                        post_id: r.get(3)?,
                        title: r.get(4)?,
                        creator_name: r.get(5)?,
                        origin: r.get(6)?,
                        state: r.get(7)?,
                        same_as: r.get::<_, Option<String>>(8)?.and_then(|s| SiteId::parse(&s).ok()),
                        files: serde_json::from_str::<Vec<String>>(&hashes).map(|v| v.len()).unwrap_or(0),
                        first_seen: r.get(10)?,
                        checked_at: r.get(11)?,
                        resolved_at: r.get(12)?,
                    },
                ))
            })?
            .filter_map(|r| r.ok())
            .filter_map(|(site, mut p)| {
                p.site = SiteId::parse(&site).ok()?;
                Some(p)
            })
            .collect();
        Ok(rows)
    }

    /// Open flags a site set itself, not read for a day.
    fn previews_to_recheck(&self, limit: usize) -> Result<Vec<(SiteId, String, String, String)>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare(
            "SELECT site, service, creator_id, post_id FROM preview_posts
             WHERE origin = 'site' AND resolved_at IS NULL AND checked_at < ?1
             ORDER BY checked_at LIMIT ?2",
        )?;
        let rows = st
            .query_map(params![now() - 86_400, limit as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .filter_map(|r| r.ok())
            .filter_map(|(s, a, b, c)| Some((SiteId::parse(&s).ok()?, a, b, c)))
            .collect();
        Ok(rows)
    }
}

/// Read flagged posts again now and then, to see if the full files came.
pub fn spawn(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10 * 60)).await;
        loop {
            if core.http.network.is_paused() {
                tokio::time::sleep(Duration::from_secs(60)).await;
                continue;
            }
            match core.previews_to_recheck(40) {
                Ok(list) => {
                    for (site, service, creator_id, post_id) in list {
                        if core.http.network.is_paused() { break; }
                        if let Err(e) = core.fetch_post_detail(site, &service, &creator_id, &post_id).await {
                            if matches!(&e, Error::NetworkPaused) { break; }
                            log::info!("re-reading preview-only post {}/{post_id}: {e}", site.as_str());
                            // Try again tomorrow.
                            if let Ok(conn) = core.db.conn() {
                                let _ = conn.execute(
                                    "UPDATE preview_posts SET checked_at = ?5
                                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                                    params![site.as_str(), service, creator_id, post_id, now()],
                                );
                            }
                        }
                        tokio::time::sleep(Duration::from_secs(15)).await;
                    }
                }
                Err(e) => log::warn!("preview-only posts: {e}"),
            }
            tokio::time::sleep(Duration::from_secs(3 * 3600)).await;
        }
    });
}
