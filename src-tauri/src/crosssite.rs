//! The same creator on several sites. Kemono, Pawchive and cum.st key
//! creators by the platform's own ID (the Patreon, Fanbox or Fansly ID; cum.st
//! also uses OnlyFans' number). Coomer keys OnlyFans creators by username and
//! keeps the number in the profile's `public_id`.

use std::sync::Arc;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;
use tauri::Emitter;

use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};
use crate::sites::{kemono, onlyhaven, Creator, CreatorQuery, Family, SiteId};

/// A miss is looked up again after this long (the creator may get archived).
const RETRY_MISSES_AFTER: i64 = 3 * 86400;

/// Result of following one site's favorites on another site.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossImport {
    /// Favorites of a service the other site has.
    pub checked: usize,
    /// Of those, found on the other site.
    pub found: usize,
    /// Newly followed there.
    pub followed: usize,
    /// Names not found there.
    pub missing: Vec<String>,
    /// Names that couldn't be checked (site errors).
    pub failed: Vec<String>,
}

/// Result of looking up all of My creators on the other sites.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkAll {
    /// Lookups made (creator × other site).
    pub checked: usize,
    /// Of those, found there.
    pub found: usize,
    /// Lookups that hit a site error.
    pub failed: usize,
}

/// Other sites that have `service`.
pub fn sister_sites(site: SiteId, service: &str) -> Vec<SiteId> {
    SiteId::ALL
        .iter()
        .copied()
        .filter(|s| *s != site && s.services().contains(&service))
        .collect()
}

impl Core {
    /// A creator's profile straight from the site (no local fallback), so a
    /// miss is a real miss.
    async fn fetch_profile(&self, site: SiteId, service: &str, id: &str) -> Result<Creator> {
        let c = match site.family() {
            Family::Kemono => kemono::profile(&self.http, site, service, id).await?,
            Family::OnlyHaven => onlyhaven::profile(&self.http, site, service, id).await?,
        };
        self.upsert_creators(std::slice::from_ref(&c))?;
        Ok(c)
    }

    /// The creator on `to`, looked up on the sites (not cached).
    ///
    /// Kemono, Pawchive and Coomer share IDs. Between them and cum.st:
    /// Fansly IDs are the same; OnlyFans is Coomer's username/`public_id`
    /// number against cum.st's number/name; Patreon is the vanity name (the
    /// Kemono-style `public_id`, cum.st's `name`), since Kemono uses the
    /// Patreon user ID and cum.st the campaign ID.
    async fn find_counterpart(
        self: &Arc<Self>,
        site: SiteId,
        service: &str,
        id: &str,
        to: SiteId,
    ) -> Result<Option<Creator>> {
        if !to.services().contains(&service) || !site.services().contains(&service) {
            return Ok(None);
        }
        let cumst = |s: SiteId| s.family() == Family::OnlyHaven;
        if cumst(site) == cumst(to) || service == "fansly" || service == "fanbox" {
            return self.lookup(to, service, id).await;
        }
        match (service, cumst(to)) {
            // Coomer -> cum.st: the OnlyFans number.
            ("onlyfans", true) => match kemono::public_id(&self.http, site, service, id).await? {
                Some(n) if n.bytes().all(|b| b.is_ascii_digit()) => {
                    self.lookup(to, service, &n).await
                }
                _ => Ok(None),
            },
            // cum.st -> Coomer: the username, if Coomer's number agrees.
            ("onlyfans", false) => {
                let name = self.name_on(site, service, id).await?;
                let Some(c) = self.lookup(to, service, &name).await? else {
                    return Ok(None);
                };
                Ok(
                    match kemono::public_id(&self.http, to, service, &c.id).await? {
                        Some(n) if n != id => None,
                        _ => Some(c),
                    },
                )
            }
            // Kemono/Pawchive -> cum.st: search cum.st for the vanity name.
            ("patreon", true) => {
                let Some(vanity) = kemono::public_id(&self.http, site, service, id).await? else {
                    return Ok(None);
                };
                let page = self
                    .search_creators(
                        to,
                        CreatorQuery {
                            offset: 0,
                            limit: 20,
                            q: Some(vanity.clone()),
                            service: Some(service.into()),
                            sort: None,
                        },
                    )
                    .await?;
                Ok(page
                    .items
                    .into_iter()
                    .find(|c| c.service == service && c.name.eq_ignore_ascii_case(&vanity)))
            }
            // cum.st -> Kemono/Pawchive: creators of that name in the index,
            // confirmed by their profile's vanity name.
            ("patreon", false) => {
                let me = match self.local_creator(site, service, id)? {
                    Some(c) => c,
                    None => self.fetch_profile(site, service, id).await?,
                };
                let (vanity, display) = (me.name, me.display_name);
                if let Some(cid) = self
                    .by_vanity(to, service, &vanity, display.as_deref())
                    .await?
                {
                    return self.lookup(to, service, &cid).await;
                }
                // Kemono and Pawchive share IDs but not always names (Kemono
                // may have an old one): found on the other one is found here.
                for other in [SiteId::Kemono, SiteId::Pawchive] {
                    if other == to || !other.services().contains(&service) {
                        continue;
                    }
                    if let Some(cid) = self
                        .by_vanity(other, service, &vanity, display.as_deref())
                        .await?
                    {
                        return self.lookup(to, service, &cid).await;
                    }
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// A Kemono-style site's Patreon creator with this vanity name: index
    /// entries named like it, confirmed by their profile.
    async fn by_vanity(
        self: &Arc<Self>,
        site: SiteId,
        service: &str,
        vanity: &str,
        display: Option<&str>,
    ) -> Result<Option<String>> {
        self.ensure_index(site).await?;
        let candidates: Vec<String> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT id FROM creators WHERE site = ?1 AND service = ?2
                 AND (name = ?3 COLLATE NOCASE OR name = ?4 COLLATE NOCASE)
                 ORDER BY favorited DESC LIMIT 5",
            )?;
            let rows = st.query_map(
                params![site.as_str(), service, vanity, display.unwrap_or(vanity)],
                |r| r.get::<_, String>(0),
            )?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for cid in candidates {
            let v = kemono::public_id(&self.http, site, service, &cid).await?;
            if v.is_some_and(|v| v.eq_ignore_ascii_case(vanity)) {
                return Ok(Some(cid));
            }
        }
        Ok(None)
    }

    /// The profile on `site`, or None when the site doesn't have them.
    async fn lookup(&self, site: SiteId, service: &str, id: &str) -> Result<Option<Creator>> {
        match self.fetch_profile(site, service, id).await {
            Ok(c) => Ok(Some(c)),
            Err(Error::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The creator's name on `site` (cum.st's is the platform username).
    async fn name_on(&self, site: SiteId, service: &str, id: &str) -> Result<String> {
        Ok(match self.local_creator(site, service, id)? {
            Some(c) => c.name,
            None => self.fetch_profile(site, service, id).await?.name,
        })
    }

    /// The same creator on `to`, if it's there. Cached; misses are checked
    /// again after a few days.
    pub async fn counterpart(
        self: &Arc<Self>,
        site: SiteId,
        service: &str,
        id: &str,
        to: SiteId,
    ) -> Result<Option<Creator>> {
        // A site without the service can't have them: not a miss to keep
        // (the service may be added to the site later).
        if !to.services().contains(&service) || !site.services().contains(&service) {
            return Ok(None);
        }
        let cached: Option<(Option<String>, i64)> = self
            .db
            .conn()?
            .query_row(
                "SELECT other_id, checked_at FROM creator_links
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND other_site = ?4",
                params![site.as_str(), service, id, to.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match cached {
            Some((Some(other), _)) => {
                if let Some(c) = self.local_creator(to, service, &other)? {
                    return Ok(Some(c));
                }
                if let Ok(c) = self.fetch_profile(to, service, &other).await {
                    return Ok(Some(c));
                }
            }
            Some((None, at)) if now() - at < RETRY_MISSES_AFTER => return Ok(None),
            _ => {}
        }
        let found = self.find_counterpart(site, service, id, to).await?;
        let other = found.as_ref().map(|c| c.id.clone());
        let conn = self.db.conn()?;
        let save = |a: SiteId, a_id: &str, b: SiteId, b_id: Option<&str>| {
            conn.execute(
                "INSERT OR REPLACE INTO creator_links (site, service, creator_id, other_site, other_id, checked_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![a.as_str(), service, a_id, b.as_str(), b_id, now()],
            )
        };
        save(site, id, to, other.as_deref())?;
        // A match works both ways.
        if let Some(o) = &other {
            save(to, o, site, Some(id))?;
        }
        Ok(found)
    }

    /// The creator on every other site that has them.
    pub async fn counterparts(
        self: &Arc<Self>,
        site: SiteId,
        service: &str,
        id: &str,
    ) -> Vec<Creator> {
        let mut out = Vec::new();
        for to in sister_sites(site, service) {
            if !self.settings().site_enabled(to) {
                continue;
            }
            match self.counterpart(site, service, id, to).await {
                Ok(Some(c)) => out.push(c),
                Ok(None) => {}
                Err(e) => log::info!("{} on {}: {e}", id, to.as_str()),
            }
        }
        out
    }

    /// Follow the favorites (or bookmarks) of `from` on `to`, matched by the
    /// platform's own ID, service by service. Progress is reported as a job.
    pub async fn cross_follow_favorites(
        self: &Arc<Self>,
        from: SiteId,
        to: SiteId,
        backfill: bool,
    ) -> Result<CrossImport> {
        let favorites: Vec<Creator> = self
            .favorite_creator_list(Some(from), true)?
            .into_iter()
            .map(|f| f.creator)
            .filter(|c| to.services().contains(&c.service.as_str()))
            .collect();
        let key = crate::activity::new_job_key("cross");
        let (from_l, to_l) = (from.label(), to.label());
        let mut r = CrossImport {
            checked: favorites.len(),
            ..Default::default()
        };
        for (i, c) in favorites.iter().enumerate() {
            self.emit_job(
                "cross",
                key.clone(),
                format!(
                    "{from_l} favorites → {to_l}: checking {}/{} ({})…",
                    i + 1,
                    favorites.len(),
                    c.name
                ),
                false,
            );
            let name = c.display_name.clone().unwrap_or_else(|| c.name.clone());
            match self.counterpart(from, &c.service, &c.id, to).await {
                Ok(Some(o)) => {
                    r.found += 1;
                    let subscribed = self.is_subscribed(to, &o.service, &o.id).inspect_err(|e| {
                        self.emit_job("cross", key.clone(), format!("{from_l} favorites → {to_l}: {e}"), true);
                    })?;
                    if !subscribed
                        && self
                            .subscribe(to, &o.service, &o.id, backfill, true)
                            .await
                            .is_ok()
                    {
                        r.followed += 1;
                    }
                }
                Ok(None) => r.missing.push(name),
                Err(e) => {
                    log::info!("{} on {}: {e}", c.id, to.as_str());
                    r.failed.push(name);
                }
            }
        }
        let mut msg = format!(
            "{from_l} favorites → {to_l}: {} of {} found, {} newly followed",
            r.found, r.checked, r.followed
        );
        if !r.failed.is_empty() {
            msg += &format!(", {} couldn't be checked (try again later)", r.failed.len());
        }
        self.emit_job("cross", key, msg, true);
        let _ = self.app.emit("favorites-changed", ());
        Ok(r)
    }
}

impl Core {
    /// The same file (same SHA-256) in the same post (same platform post ID)
    /// on another site: a fallback when this site's file servers are down.
    /// Returns the other site and the file's URL there.
    pub async fn file_on_other_site(
        self: &Arc<Self>,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
        sha256: &str,
    ) -> Option<(SiteId, String)> {
        for to in sister_sites(site, service) {
            if !self.settings().site_enabled(to) {
                continue;
            }
            let Ok(Some(c)) = self.counterpart(site, service, creator_id, to).await else {
                continue;
            };
            let post = match to.family() {
                Family::Kemono => kemono::post(&self.http, to, service, &c.id, post_id).await,
                Family::OnlyHaven => onlyhaven::post(&self.http, to, service, &c.id, post_id).await,
            };
            let Ok(post) = post else {
                continue;
            };
            if let Some(f) = post.files.into_iter().find(|f| {
                f.sha256
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(sha256))
            }) {
                return Some((to, f.url));
            }
        }
        None
    }
}

impl Core {
    /// Match a few of "My creators" (followed or downloaded from) on the
    /// other sites that aren't matched yet, so post states, downloads and the
    /// fallback can use the links early. Called by the scheduler every
    /// minute; returns how many lookups it made.
    pub async fn link_my_creators(self: &Arc<Self>, batch: usize) -> usize {
        let todo = match self.unlinked_creators(batch, false) {
            Ok(t) => t,
            Err(e) => {
                log::warn!("linking creators: {e}");
                return 0;
            }
        };
        for (site, service, id, to) in &todo {
            if let Err(e) = self.counterpart(*site, service, id, *to).await {
                // A site error: look again in an hour, so the rest of the
                // list isn't held up meanwhile.
                log::info!(
                    "linking {} {service} {id} on {}: {e}",
                    site.as_str(),
                    to.as_str()
                );
                let _ = self.db.conn().map(|c| {
                    c.execute(
                        "INSERT OR REPLACE INTO creator_links (site, service, creator_id, other_site, other_id, checked_at)
                         VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
                        params![site.as_str(), service, id, to.as_str(), now() - RETRY_MISSES_AFTER + 3600],
                    )
                });
            }
        }
        todo.len()
    }

    /// Look up every one of My creators on the other active sites where no
    /// match is stored, misses included (sites archive new creators). The
    /// progress is reported as a job; returns (looked up, found).
    pub async fn link_all_my_creators(self: &Arc<Self>) -> Result<LinkAll> {
        static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::other("already looking them up"));
        }
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _done = Done;
        let todo = self.unlinked_creators(usize::MAX, true)?;
        let key = "link-my-creators".to_string();
        let mut out = LinkAll {
            checked: todo.len(),
            ..Default::default()
        };
        for (i, (site, service, id, to)) in todo.iter().enumerate() {
            self.emit_job(
                "link",
                key.clone(),
                format!(
                    "Looking up My creators on other sites: {} of {} ({} found)",
                    i + 1,
                    todo.len(),
                    out.found
                ),
                false,
            );
            // A stored miss is looked up again.
            self.db.conn().and_then(|conn| Ok(conn.execute(
                "DELETE FROM creator_links WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                 AND other_site = ?4 AND other_id IS NULL",
                params![site.as_str(), service, id, to.as_str()],
            )?)).inspect_err(|e| {
                self.emit_job("link", key.clone(), format!("My creators lookup stopped: {e}"), true);
            })?;
            match self.counterpart(*site, service, id, *to).await {
                Ok(Some(_)) => out.found += 1,
                Ok(None) => {}
                Err(e) => {
                    log::info!(
                        "linking {} {service} {id} on {}: {e}",
                        site.as_str(),
                        to.as_str()
                    );
                    out.failed += 1;
                }
            }
        }
        self.emit_job(
            "link",
            key,
            format!(
                "My creators on other sites: {} found in {} lookups{}",
                out.found,
                out.checked,
                if out.failed > 0 {
                    format!(", {} failed (site errors; try again later)", out.failed)
                } else {
                    String::new()
                }
            ),
            true,
        );
        let _ = self.app.emit("subscriptions-changed", ());
        Ok(out)
    }

    /// (creator, other site) pairs of My creators with no stored match yet
    /// (or a miss old enough to look again, or any miss with
    /// `with_misses`), at most `limit`.
    fn unlinked_creators(
        &self,
        limit: usize,
        with_misses: bool,
    ) -> Result<Vec<(SiteId, String, String, SiteId)>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare(
            "SELECT site, service, creator_id FROM subscriptions
             UNION SELECT site, service, creator_id FROM library_posts",
        )?;
        let mine: Vec<(String, String, String)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let mut known = conn.prepare_cached(
            "SELECT 1 FROM creator_links WHERE site = ?1 AND service = ?2 AND creator_id = ?3
             AND other_site = ?4 AND (other_id IS NOT NULL OR checked_at > ?5)",
        )?;
        let settings = self.settings();
        let mut out = Vec::new();
        for (site, service, id) in mine {
            let Ok(site) = SiteId::parse(&site) else {
                continue;
            };
            if !settings.site_enabled(site) || self.is_blacklisted(site, &service, &id) {
                continue;
            }
            for to in sister_sites(site, &service) {
                if !settings.site_enabled(to) {
                    continue;
                }
                let stored = known
                    .query_row(
                        params![
                            site.as_str(),
                            service,
                            id,
                            to.as_str(),
                            if with_misses {
                                i64::MAX
                            } else {
                                now() - RETRY_MISSES_AFTER
                            }
                        ],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if !stored {
                    out.push((site, service.clone(), id.clone(), to));
                    if out.len() >= limit {
                        return Ok(out);
                    }
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sister_sites_share_the_service() {
        assert_eq!(
            sister_sites(SiteId::Coomer, "onlyfans"),
            vec![SiteId::Cumst]
        );
        let mut p = sister_sites(SiteId::Kemono, "patreon");
        p.sort_by_key(|s| s.as_str());
        assert_eq!(p, vec![SiteId::Cumst, SiteId::Pawchive]);
        assert!(sister_sites(SiteId::Kemono, "discord").is_empty());
        assert_eq!(sister_sites(SiteId::Cumst, "fansly"), vec![SiteId::Coomer]);
    }
}
