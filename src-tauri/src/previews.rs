//! Posts a site has only previews of: low-resolution copies of the files,
//! not the files themselves.
//!
//! Pawchive says so (`has_full: false`, with a `preview_state` such as
//! "pending" while it tries to get the full files); cum.st marks its
//! attachments individually. Other copies can share the same preview files
//! (same sha256), so such a copy is flagged too, and reported to its site
//! when reporting broken posts is on. Flagged Pawchive posts are read again
//! once a day, and the flag is lifted when the full files are there.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};
use crate::reports::Problem;
use crate::sites::{Post, PreviewOnly, SiteId};

// A fresh post refresh and the retry worker may see the same transition.
// Queue admission is short and synchronous; keep it serialized, not the reads.
static UPGRADE_QUEUE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());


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

// An unknown hash or another hosted attachment is not proof that the
// whole copy is a preview. Explicitly marked files are always previews.
fn matches_preview_hash(f: &crate::sites::MediaFile, hashes: &[String]) -> bool {
    crate::external::detect(&f.url).is_none() && f.sha256.as_ref().is_some_and(|h|
        hashes.iter().any(|known| h.eq_ignore_ascii_case(known)))
}

// A source that supplies per-file flags in a mixed post already tells us
// which files are previews. Don't let another mirror's stale global flag
// turn that source's unmarked original attachments into previews.
fn has_attachment_flags(p: &Post) -> bool {
    p.site == SiteId::Cumst && p.files.iter().any(|f| f.preview_only)
}

fn same_preview_files(p: &Post, hashes: &[String]) -> bool {
    let explicit = has_attachment_flags(p);
    p.files.iter().any(|f| matches_preview_hash(f, hashes))
        && p.files.iter().filter(|f| crate::external::detect(&f.url).is_none())
            .all(|f| f.preview_only || (!explicit && matches_preview_hash(f, hashes)))
}

fn has_original(p: &Post, known: &[(SiteId, Vec<String>)]) -> bool {
    let explicit = has_attachment_flags(p);
    p.files.iter().any(|f| !f.preview_only && (explicit ||
        !known.iter().any(|(_, hashes)| matches_preview_hash(f, hashes))))
}

fn known_previews(conn: &crate::db::Conn, p: &Post) -> Result<Vec<(SiteId, Vec<String>)>> {
    let mut st = conn.prepare_cached(
        "SELECT site, hashes FROM preview_posts
         WHERE service=?1 AND post_id=?2 AND site!=?3 AND origin='site' AND resolved_at IS NULL")?;
    let rows = st.query_map(params![p.service,p.id,p.site.as_str()], |r| {
        Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))
    })?.collect::<std::result::Result<Vec<_>,_>>()?;
    Ok(rows.into_iter().filter_map(|(site,hashes)| Some((
        SiteId::parse(&site).ok()?, serde_json::from_str(&hashes).ok()?
    ))).collect())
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
        if let Some(pv) = p.preview.as_ref().filter(|pv| pv.same_as.is_none()) {
            // The site says it has only previews.
            conn.execute(
                "INSERT INTO preview_posts (site, service, creator_id, post_id, origin, state, hashes, first_seen, checked_at)
                 VALUES (?1, ?2, ?3, ?4, 'site', ?5, ?6, ?7, ?7)
                 ON CONFLICT(site, service, creator_id, post_id) DO UPDATE SET
                   origin = 'site', state = excluded.state, hashes = excluded.hashes,
                   checked_at = CASE WHEN ?8 OR preview_posts.resolved_at IS NOT NULL
                        THEN excluded.checked_at ELSE preview_posts.checked_at END,
                   resolved_at = NULL, same_as = NULL, download_pending = 0",
                params![site, p.service, p.creator_id, p.id, pv.state, serde_json::to_string(&hashes)?, t, p.is_detail],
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
            if origin == "site" && !p.is_detail {
                return Ok(()); // Lists do not establish the full post's state.
            }
            if origin == "site" && p.is_detail {
                // A transient empty response is not proof of newly available originals.
                let known = known_previews(&conn, p)?;
                if !has_original(p, &known) {
                    conn.execute("UPDATE preview_posts SET checked_at=?5 WHERE site=?1 AND service=?2 AND creator_id=?3 AND post_id=?4",
                        params![site,p.service,p.creator_id,p.id,t])?;
                    return Ok(());
                }
                conn.execute(
                    "UPDATE preview_posts SET resolved_at = ?5, checked_at = ?5,
                       download_pending = EXISTS(SELECT 1 FROM subscriptions s
                         WHERE s.site=?1 AND s.service=?2 AND s.creator_id=?3
                           AND s.auto_download=1 AND s.created_at<=?5)
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4
                       AND origin='site' AND resolved_at IS NULL",
                    params![site, p.service, p.creator_id, p.id, t],
                )?;
                log::info!("{} has the full files of post {}/{} now ({})", p.site.label(), p.service, p.id, p.title);
                return Ok(());
            }
        }
        // A copy is preview-only only if every hosted file is a known
        // preview. Matching one hash never hides its other attachments.
        let known = known_previews(&conn, p)?;
        let same = known.iter().find(|(_, hashes)| same_preview_files(p, hashes));
        match (same, &row) {
            (Some((other, _)), _) => {
                drop(conn);
                self.flag_copy(p.site, &p.service, &p.creator_id, &p.id, *other, &hashes)?;
            }
            (None, Some((origin, None, _))) if origin == "same-files" => {
                // Only a detailed response can confirm new originals.
                if p.is_detail && has_original(p, &known) {
                    conn.execute(
                        "UPDATE preview_posts AS v SET resolved_at=?5, checked_at=?5,
                         download_pending=EXISTS(SELECT 1 FROM subscriptions s
                            JOIN library_posts l ON l.site=s.site AND l.service=s.service
                              AND l.creator_id=s.creator_id AND l.post_id=v.post_id
                            WHERE s.site=v.site AND s.service=v.service AND s.creator_id=v.creator_id
                              AND s.auto_download=1 AND s.created_at<=?5)
                         WHERE site=?1 AND service=?2 AND creator_id=?3 AND post_id=?4
                           AND origin='same-files' AND resolved_at IS NULL",
                        params![site,p.service,p.creator_id,p.id,t],
                    )?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The detailed source copy is stored before decoration. Reuse it when
    /// the queue/display copy has the same hosted attachments (or a subset)
    /// so inferred preview flags cannot masquerade as a new API declaration.
    fn preview_source_snapshot(&self, p: &Post) -> Result<Option<Post>> {
        let same = |a: &crate::sites::MediaFile, b: &crate::sites::MediaFile|
            a.url == b.url && a.sha256 == b.sha256;
        if !p.is_detail { return Ok(None); }
        Ok(self.cached_post(p.site, &p.service, &p.creator_id, &p.id)?
            .filter(|raw| raw.is_detail && p.files.iter()
                .filter(|f| crate::external::detect(&f.url).is_none())
                .all(|f| raw.files.iter().any(|r| same(f, r)))))
    }

    /// Apply locally known preview evidence to a returned/queued copy,
    /// without storing inferred flags as new site declarations.
    pub(crate) fn classify_preview_copy(&self, p: &mut Post) -> Result<bool> {
        let raw = self.preview_source_snapshot(p)?;
        let had_raw = raw.is_some();
        if let Some(raw) = raw {
            p.preview = raw.preview;
            for f in &mut p.files {
                if let Some(r) = raw.files.iter().find(|r| r.url == f.url && r.sha256 == f.sha256) {
                    f.preview_only = r.preview_only;
                }
            }
        }
        let known = known_previews(&self.db.conn()?, p)?;
        let declared = p.preview.as_ref().is_some_and(|v| v.same_as.is_none());
        let stored = self.preview_of(p.site, &p.service, &p.creator_id, &p.id);
        // A direct record produced by an older version can actually be a
        // misclassified mirror copy. Fresh detail wins when it has originals.
        let pending_direct = stored.as_ref().is_some_and(|v| v.same_as.is_none())
            && (!p.is_detail || !has_original(p, &known));
        if declared || pending_direct {
            p.preview = stored.filter(|v| v.same_as.is_none()).or_else(|| p.preview.clone());
            return Ok(had_raw);
        }
        // Recompute old inference from actual attachments; a stale all-preview
        // row must not turn the original JPG or ZIP into low-quality files.
        p.preview = known.iter().find(|(_, hashes)| same_preview_files(p, hashes))
            .map(|(site, _)| PreviewOnly { same_as: Some(*site), state: None,
                since: stored.as_ref().map_or(0, |v| v.since) });
        if !has_attachment_flags(p) {
            for f in &mut p.files {
                if known.iter().any(|(_, hashes)| matches_preview_hash(f, hashes)) {
                    f.preview_only = true;
                }
            }
        }
        Ok(had_raw)
    }

    /// A confirmed detail transition is durable until queue admission succeeds.
    /// A paused follow can resume it, but an unfollow/refollow must not revive
    /// a transition from the previous subscription.
    pub(crate) fn queue_preview_upgrade(&self, p: &Post) -> Result<usize> {
        if !p.is_detail { return Ok(0); }
        let _queue = UPGRADE_QUEUE.lock();
        let conn = self.db.conn()?;
        let row: Option<(String, i64)> = conn.query_row(
            "SELECT s.name, v.resolved_at FROM preview_posts v JOIN subscriptions s
             ON s.site=v.site AND s.service=v.service AND s.creator_id=v.creator_id
             WHERE v.site=?1 AND v.service=?2 AND v.creator_id=?3 AND v.post_id=?4
               AND v.download_pending=1 AND v.resolved_at IS NOT NULL
               AND s.enabled=1 AND s.auto_download=1 AND s.created_at<=v.resolved_at",
            params![p.site.as_str(),p.service,p.creator_id,p.id],
            |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        drop(conn);
        let Some((name, resolved)) = row else { return Ok(0) };
        let mut classified = p.clone();
        self.classify_preview_copy(&mut classified)?;
        let p = &classified;
        if p.preview.is_some() || !p.files.iter().any(|f| !p.is_preview_attachment(f)) { return Ok(0); }
        // Existing post/file block rules and the normal queue own all decisions.
        let added = if self.is_blacklisted(p.site, &p.service, &p.creator_id) || self.post_blocked(&p.service, &p.id) {
            0
        } else {
            self.enqueue_preview_originals(p, &name)?
        };
        self.db.conn()?.execute("UPDATE preview_posts SET download_pending=0
             WHERE site=?1 AND service=?2 AND creator_id=?3 AND post_id=?4 AND resolved_at=?5",
            params![p.site.as_str(),p.service,p.creator_id,p.id,resolved])?;
        if added>0 {
            log::info!("{} unlocked post {}/{}: queued {added} newly available files",p.site.label(),p.service,p.id);
        }
        Ok(added)
    }

    /// A refreshed creator listing may show different attachments for an
    /// older preview-only post. Verify it with the site's detail endpoint,
    /// even if the ordinary new-post cursor considers that ID handled.
    pub(crate) async fn recheck_changed_previews(&self, posts: &[Post]) -> Result<()> {
        let Some(first) = posts.first() else { return Ok(()) };
        let old: HashMap<String, String> = {
            let conn=self.db.conn()?;
            let mut st=conn.prepare("SELECT v.post_id, v.hashes FROM preview_posts v JOIN subscriptions s
                ON s.site=v.site AND s.service=v.service AND s.creator_id=v.creator_id
                WHERE v.site=?1 AND v.service=?2 AND v.creator_id=?3
                  AND v.resolved_at IS NULL AND s.enabled=1 AND s.auto_download=1")?;
            let rows=st.query_map(params![first.site.as_str(),first.service,first.creator_id],
                |r| Ok((r.get(0)?,r.get(1)?)))?.collect::<std::result::Result<_,_>>()?;
            rows
        };
        let mut count=0;
        for p in posts {
            if count>=4 || self.http.network.is_paused() { break; }
            if p.preview.is_some() || p.is_detail || !p.files.iter().any(|f| !p.is_preview_attachment(f) && crate::external::detect(&f.url).is_none()) {
                continue;
            }
            let Some(previous)=old.get(&p.id) else { continue };
            let hashes:Vec<String>=serde_json::from_str(previous).unwrap_or_default();
            let current=hashes_of(p);
            if !current.is_empty() && current.iter().all(|h| hashes.contains(h)) && p.files.len() <= hashes.len() { continue; }
            // The list can omit the preview marker. Debounce detail rechecks;
            // only the authoritative detail can lift it.
            if !self.claim_preview_check(p.site,&p.service,&p.creator_id,&p.id,60)? { continue; }
            count+=1;
            if let Err(e)=Box::pin(self.fetch_post_detail(p.site,&p.service,&p.creator_id,&p.id)).await {
                log::info!("re-checking changed preview post {}/{}: {e}",p.service,p.id);
            }
        }
        Ok(())
    }

    fn claim_preview_check(&self, site: SiteId, service: &str, creator: &str, post: &str, age: i64) -> Result<bool> {
        Ok(self.db.conn()?.execute("UPDATE preview_posts SET checked_at=?5
            WHERE site=?1 AND service=?2 AND creator_id=?3 AND post_id=?4
            AND resolved_at IS NULL AND checked_at<=?5-?6",
            params![site.as_str(),service,creator,post,now(),age])? == 1)
    }

    /// Checking a followed creator should also cover older preview IDs even
    /// if the creator's newest-post timestamp or the handled cursor is unchanged.
    pub(crate) async fn recheck_followed_previews(&self, site: SiteId, service: &str, creator: &str) -> Result<()> {
        const AGE: i64 = 3 * 3600;
        let due: Vec<String> = {
            let conn=self.db.conn()?;
            let mut st=conn.prepare("SELECT v.post_id FROM preview_posts v JOIN subscriptions s
                ON s.site=v.site AND s.service=v.service AND s.creator_id=v.creator_id
              WHERE v.site=?1 AND v.service=?2 AND v.creator_id=?3
                AND v.resolved_at IS NULL AND s.enabled=1 AND s.auto_download=1 AND v.checked_at<=?4
              ORDER BY v.checked_at LIMIT 3")?;
            let rows=st.query_map(params![site.as_str(),service,creator,now()-AGE],|r|r.get(0))?
                .collect::<std::result::Result<_,_>>()?;
            rows
        };
        for id in due {
            if self.http.network.is_paused() { break; }
            if !self.claim_preview_check(site,service,creator,&id,AGE)? { continue; }
            if let Err(e)=Box::pin(self.fetch_post_detail(site,service,creator,&id)).await {
                log::info!("re-checking older followed preview post {id}: {e}");
            }
        }
        Ok(())
    }

    fn pending_preview_upgrades(&self, limit: usize) -> Result<Vec<(SiteId,String,String,String)>> {
        let conn=self.db.conn()?;
        let mut st=conn.prepare("SELECT v.site,v.service,v.creator_id,v.post_id FROM preview_posts v JOIN subscriptions s
           ON s.site=v.site AND s.service=v.service AND s.creator_id=v.creator_id
           WHERE v.download_pending=1 AND v.resolved_at IS NOT NULL
             AND s.enabled=1 AND s.auto_download=1 AND s.created_at<=v.resolved_at
           ORDER BY v.resolved_at LIMIT ?1")?;
        let rows=st.query_map([limit as i64],|r|Ok((r.get::<_,String>(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?
            .filter_map(|r|r.ok()).filter_map(|(s,a,b,c)|Some((SiteId::parse(&s).ok()?,a,b,c))).collect();
        Ok(rows)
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
            if same_preview_files(&copy, hashes) {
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
            let changed = conn.execute(
                "INSERT INTO preview_posts (site, service, creator_id, post_id, origin, same_as, hashes, first_seen, checked_at)
                 VALUES (?1, ?2, ?3, ?4, 'same-files', ?5, ?6, ?7, ?7)
                 ON CONFLICT(site, service, creator_id, post_id) DO UPDATE SET
                   origin = 'same-files', same_as = excluded.same_as, hashes = excluded.hashes,
                   checked_at = excluded.checked_at, resolved_at = NULL, download_pending = 0
                   WHERE preview_posts.origin != 'site'",
                params![site.as_str(), service, creator_id, post_id, same_as.as_str(), serde_json::to_string(hashes)?, t],
            )?;
            changed > 0 && !matches!(was, Some(None))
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
            match core.pending_preview_upgrades(40) {
                Ok(list) => for (site,service,creator_id,post_id) in list {
                    if core.http.network.is_paused() { break; }
                    let result=match core.cached_post(site,&service,&creator_id,&post_id) {
                        Ok(Some(p)) if p.is_detail && p.preview.is_none() && p.files.iter().any(|f| !p.is_preview_attachment(f)) =>
                            core.queue_preview_upgrade(&p).map(|_|()),
                        Ok(_) => {
                            let r=core.fetch_post_detail(site,&service,&creator_id,&post_id).await;
                            tokio::time::sleep(Duration::from_secs(15)).await;
                            r
                        },
                        Err(e) => Err(e),
                    };
                    if let Err(e)=result { log::warn!("retrying unlocked preview post {post_id}: {e}"); }
                },
                Err(e) => log::warn!("pending preview downloads: {e}"),
            }
            match core.previews_to_recheck(40) {
                Ok(list) => {
                    for (site, service, creator_id, post_id) in list {
                        if core.http.network.is_paused() { break; }
                        match core.claim_preview_check(site,&service,&creator_id,&post_id,86_400) {
                            Ok(true) => {},
                            Ok(false) => continue,
                            Err(e) => { log::warn!("claiming preview check {post_id}: {e}"); continue; }
                        }
                        if let Err(e) = core.fetch_post_detail(site, &service, &creator_id, &post_id).await {
                            if matches!(&e, Error::NetworkPaused) { break; }
                            log::info!("re-reading preview-only post {}/{post_id}: {e}", site.as_str());
                            // The claimed timestamp backs off failed checks too.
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
