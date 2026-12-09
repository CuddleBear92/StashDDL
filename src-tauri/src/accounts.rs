//! A creator's other accounts: the same person on another platform
//! (Patreon and SubscribeStar, Fanbox and Gumroad, OnlyFans and Fansly...).
//!
//! Kemono, Coomer and Pawchive list them per creator ("Linked accounts",
//! made by their community): they're read when a creator page opens and,
//! slowly in the background, for the followed creators, and kept for good.
//! cum.st has no such list.
//!
//! Suggestions (My creators → Suggestions) come from them too: a followed
//! creator's linked accounts not followed yet, and creators with the same
//! name on another platform or under another ID ("possibly the same").

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::core::Core;
use crate::error::{Error, Result};
use crate::sites::{Family, SiteId};

/// Marks an export of linked accounts.
const LINKS_FORMAT: &str = "stashddl-linked-accounts";

/// How long a site's list of a creator's linked accounts is trusted.
const RECHECK: i64 = 30 * 24 * 3600;

/// One of a creator's other accounts.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkedAccount {
    pub service: String,
    pub id: String,
    pub name: String,
    /// Where it opens: the first site (in the user's order) known to have
    /// it, else the first that has the platform. None: no enabled site has
    /// the platform.
    pub site: Option<SiteId>,
    /// A site is known to have it (in its creator list).
    pub known: bool,
    pub followed: bool,
    /// The site that listed the link.
    pub source: String,
}

/// A followed creator's possible other account.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSuggestion {
    /// "linked": a site lists it as the same person; "name": same name.
    pub kind: &'static str,
    /// The followed creator.
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub name: String,
    /// The other account.
    pub other: LinkedAccount,
    pub other_post_count: Option<i64>,
    /// Key for dismissing it.
    pub key: String,
}

/// Names compared as lowercase letters and digits ("Mantis-X" = "mantisx").
pub fn name_key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl Core {
    /// Read the creator's linked accounts from its copies on the sites that
    /// list them, unless read within `RECHECK` (`force`: always). Returns
    /// how many sites were asked.
    pub async fn check_linked_accounts(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        force: bool,
    ) -> usize {
        let mut asked = 0;
        for (s, cid) in self.creator_copies(site, service, creator_id) {
            if s.family() != Family::Kemono {
                continue;
            }
            if !force && self.links_checked_at(s, service, &cid).is_some_and(|t| crate::db::now() - t < RECHECK) {
                continue;
            }
            asked += 1;
            match crate::sites::kemono::linked_accounts(&self.http, s, service, &cid).await {
                Ok(list) => {
                    if let Err(e) = self.store_linked_accounts(s, service, &cid, &list) {
                        log::warn!("storing linked accounts: {e}");
                    }
                }
                Err(Error::NotFound) | Err(Error::Api { status: 404, .. }) => {
                    let _ = self.store_linked_accounts(s, service, &cid, &[]);
                }
                Err(e) => log::info!("{} linked accounts of {service}/{cid}: {e}", s.label()),
            }
        }
        asked
    }

    fn links_checked_at(&self, site: SiteId, service: &str, creator_id: &str) -> Option<i64> {
        self.db
            .conn()
            .ok()?
            .query_row(
                "SELECT checked_at FROM linked_accounts_checked WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![site.as_str(), service, creator_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Store a site's list: every account of the group linked to every
    /// other, both ways (the creator itself included).
    fn store_linked_accounts(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        list: &[(String, String, String)],
    ) -> Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        {
            let own_name: Option<String> = tx
                .query_row(
                    "SELECT name FROM creators WHERE site = ?1 AND service = ?2 AND id = ?3",
                    params![site.as_str(), service, creator_id],
                    |r| r.get(0),
                )
                .optional()?;
            let mut group: Vec<(String, String, String)> =
                vec![(service.to_string(), creator_id.to_string(), own_name.unwrap_or_default())];
            group.extend(list.iter().cloned());
            let mut st = tx.prepare_cached(
                "INSERT INTO linked_accounts (service, creator_id, other_service, other_id, other_name, source)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(service, creator_id, other_service, other_id) DO UPDATE SET
                   other_name = COALESCE(NULLIF(excluded.other_name, ''), other_name)",
            )?;
            for a in &group {
                for b in &group {
                    if (&a.0, &a.1) != (&b.0, &b.1) {
                        st.execute(params![a.0, a.1, b.0, b.1, b.2, site.as_str()])?;
                    }
                }
            }
            tx.execute(
                "INSERT OR REPLACE INTO linked_accounts_checked (site, service, creator_id, checked_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![site.as_str(), service, creator_id, crate::db::now()],
            )?;
            if !list.is_empty() {
                regroup(&tx, service, creator_id)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Group every linked account (once, when the groups were never made).
    pub fn ensure_account_groups(&self) -> Result<()> {
        let mut conn = self.db.conn()?;
        let missing: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM linked_accounts)
                    AND NOT EXISTS(SELECT 1 FROM account_groups)",
            [],
            |r| r.get(0),
        )?;
        if !missing {
            return Ok(());
        }
        let tx = conn.transaction()?;
        let starts: Vec<(String, String)> = {
            let mut st = tx.prepare("SELECT DISTINCT service, creator_id FROM linked_accounts")?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<_, _>>()?;
            rows
        };
        let mut done = HashSet::new();
        for (svc, id) in starts {
            if done.contains(&(svc.clone(), id.clone())) {
                continue;
            }
            for m in regroup(&tx, &svc, &id)? {
                done.insert(m);
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The accounts grouped with this one (itself included), if any.
    pub fn account_group(&self, service: &str, creator_id: &str) -> Result<Vec<(String, String)>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT service, creator_id FROM account_groups WHERE grp =
               (SELECT grp FROM account_groups WHERE service = ?1 AND creator_id = ?2)
             ORDER BY service, creator_id",
        )?;
        let rows = st
            .query_map(params![service, creator_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    }

    /// The other accounts to follow (or unfollow) with this one, each on
    /// the site it opens on, when following linked accounts together is on.
    pub fn accounts_followed_together(&self, service: &str, creator_id: &str) -> Vec<(SiteId, String, String)> {
        if !self.settings().follow_linked_accounts {
            return vec![];
        }
        self.account_group(service, creator_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|(s, i)| (s.as_str(), i.as_str()) != (service, creator_id))
            .filter_map(|(s, i)| {
                let (site, _, _) = self.where_is(&s, &i).ok()?;
                Some((site?, s, i))
            })
            .collect()
    }

    /// The creator's linked accounts as stored (see `check_linked_accounts`).
    pub fn linked_accounts(&self, service: &str, creator_id: &str) -> Result<Vec<LinkedAccount>> {
        let rows: Vec<(String, String, Option<String>, String)> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare_cached(
                "SELECT other_service, other_id, other_name, source FROM linked_accounts
                 WHERE service = ?1 AND creator_id = ?2 ORDER BY other_service, other_id",
            )?;
            let rows = st
                .query_map(params![service, creator_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<std::result::Result<_, _>>()?;
            rows
        };
        let followed = self.followed_keys()?;
        rows.into_iter()
            .map(|(svc, id, name, source)| {
                let (site, known, local_name) = self.where_is(&svc, &id)?;
                Ok(LinkedAccount {
                    followed: followed.contains(&(svc.clone(), id.clone())),
                    name: name.filter(|n| !n.is_empty()).or(local_name).unwrap_or_else(|| id.clone()),
                    service: svc,
                    id,
                    site,
                    known,
                    source,
                })
            })
            .collect()
    }

    /// The site an account opens on: the first in the user's order whose
    /// creator list has it, else the first that has the platform. With
    /// whether a site has it, and its name there.
    pub(crate) fn where_is(&self, service: &str, id: &str) -> Result<(Option<SiteId>, bool, Option<String>)> {
        let settings = self.settings();
        let sites: Vec<SiteId> = settings
            .ordered_sites()
            .into_iter()
            .filter(|s| settings.site_enabled(*s) && s.services().contains(&service))
            .collect();
        let conn = self.db.conn()?;
        for s in &sites {
            let name: Option<String> = conn
                .query_row(
                    "SELECT COALESCE(NULLIF(display_name, ''), name) FROM creators WHERE site = ?1 AND service = ?2 AND id = ?3",
                    params![s.as_str(), service, id],
                    |r| r.get(0),
                )
                .optional()?;
            if name.is_some() {
                return Ok((Some(*s), true, name));
            }
        }
        Ok((sites.first().copied(), false, None))
    }

    /// (service, creator id) of every followed creator.
    fn followed_keys(&self) -> Result<HashSet<(String, String)>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached("SELECT service, creator_id FROM subscriptions")?;
        let keys = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(keys)
    }

    /// Read the linked accounts of up to `limit` followed creators whose
    /// lists weren't read within `RECHECK`, a couple of seconds apart.
    /// Returns how many sites were asked.
    pub async fn check_followed_links(self: &Arc<Self>, limit: usize) -> usize {
        let follows: Vec<(SiteId, String, String)> = match self.db.conn().and_then(|c| {
            let mut st = c.prepare(
                "SELECT s.site, s.service, s.creator_id FROM subscriptions s
                 LEFT JOIN linked_accounts_checked c
                   ON c.site = s.site AND c.service = s.service AND c.creator_id = s.creator_id
                 WHERE c.checked_at IS NULL OR c.checked_at < ?1
                 ORDER BY COALESCE(c.checked_at, 0)",
            )?;
            let rows = st
                .query_map(params![crate::db::now() - RECHECK], |r| {
                    Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?))
                })?
                .filter_map(|r| r.ok())
                .filter_map(|(s, svc, id)| Some((SiteId::parse(&s).ok()?, svc, id)))
                .collect();
            Ok(rows)
        }) {
            Ok(f) => f,
            Err(e) => {
                log::warn!("linked accounts: {e}");
                return 0;
            }
        };
        let mut asked = 0;
        for (site, service, id) in follows {
            if asked >= limit {
                break;
            }
            let n = self.check_linked_accounts(site, &service, &id, false).await;
            if n == 0 {
                // A cum.st-only follow: nothing lists its accounts; don't
                // look at it again for a while.
                if site.family() != Family::Kemono {
                    let _ = self.db.conn().map(|c| {
                        c.execute(
                            "INSERT OR REPLACE INTO linked_accounts_checked (site, service, creator_id, checked_at)
                             VALUES (?1, ?2, ?3, ?4)",
                            params![site.as_str(), service, id, crate::db::now()],
                        )
                    });
                }
                continue;
            }
            asked += n;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        asked
    }

    /// Map more of everyone's linked accounts (after the followed
    /// creators'): up to `limit` creators of the Kemono and Coomer lists
    /// never read, the most favorited first, skipping accounts already
    /// grouped through another's list; 3 seconds apart. Stops at the first
    /// error other than "not found". Returns (read, failed).
    pub async fn map_linked_accounts(&self, limit: usize) -> (usize, bool) {
        if !self.settings().map_linked_accounts {
            return (0, false);
        }
        let sites: Vec<SiteId> = [SiteId::Kemono, SiteId::Coomer]
            .into_iter()
            .filter(|s| self.settings().site_enabled(*s))
            .collect();
        let mut read = 0;
        for site in sites {
            let todo: Vec<(String, String)> = match self.db.conn().and_then(|c| {
                let mut st = c.prepare(
                    "SELECT c.service, c.id FROM creators c
                     WHERE c.site = ?1
                       AND NOT EXISTS (SELECT 1 FROM linked_accounts_checked k
                                       WHERE k.site = c.site AND k.service = c.service AND k.creator_id = c.id)
                       AND NOT EXISTS (SELECT 1 FROM account_groups g
                                       WHERE g.service = c.service AND g.creator_id = c.id)
                     ORDER BY c.favorited DESC LIMIT ?2",
                )?;
                let rows = st
                    .query_map(params![site.as_str(), (limit - read) as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<std::result::Result<_, _>>()?;
                Ok(rows)
            }) {
                Ok(t) => t,
                Err(e) => {
                    log::warn!("mapping linked accounts: {e}");
                    return (read, true);
                }
            };
            for (service, id) in todo {
                match crate::sites::kemono::linked_accounts(&self.http, site, &service, &id).await {
                    Ok(list) => {
                        let _ = self.store_linked_accounts(site, &service, &id, &list);
                    }
                    Err(Error::NotFound) | Err(Error::Api { status: 404, .. }) => {
                        let _ = self.store_linked_accounts(site, &service, &id, &[]);
                    }
                    Err(e) => {
                        log::info!("mapping linked accounts on {}: {e}; pausing", site.label());
                        return (read, true);
                    }
                }
                read += 1;
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            }
            if read >= limit {
                break;
            }
        }
        (read, false)
    }

    /// How far the mapping is: creators of the Kemono and Coomer lists read
    /// or grouped, of all of them, and the accounts in groups.
    pub fn link_map_progress(&self) -> Result<(i64, i64, i64)> {
        Ok(self.db.conn()?.query_row(
            "SELECT
               (SELECT COUNT(*) FROM creators c WHERE c.site IN ('kemono', 'coomer') AND (
                  EXISTS (SELECT 1 FROM linked_accounts_checked k WHERE k.site = c.site AND k.service = c.service AND k.creator_id = c.id)
                  OR EXISTS (SELECT 1 FROM account_groups g WHERE g.service = c.service AND g.creator_id = c.id))),
               (SELECT COUNT(*) FROM creators WHERE site IN ('kemono', 'coomer')),
               (SELECT COUNT(*) FROM account_groups)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    }

    /// Write every linked account found so far (and which creators were
    /// read, so an import doesn't read them again) to a zip file to share.
    /// Returns (links, creators read).
    pub fn export_linked_accounts(&self, path: &std::path::Path) -> Result<(usize, usize)> {
        let conn = self.db.conn()?;
        let links: Vec<serde_json::Value> = {
            let mut st = conn.prepare(
                "SELECT service, creator_id, other_service, other_id, COALESCE(other_name, ''), source
                 FROM linked_accounts ORDER BY service, creator_id",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok(serde_json::json!([
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?
                    ]))
                })?
                .collect::<std::result::Result<_, _>>()?;
            rows
        };
        let checked: Vec<serde_json::Value> = {
            let mut st = conn.prepare(
                "SELECT site, service, creator_id, checked_at FROM linked_accounts_checked ORDER BY site, service, creator_id",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok(serde_json::json!([
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?
                    ]))
                })?
                .collect::<std::result::Result<_, _>>()?;
            rows
        };
        let doc = serde_json::json!({
            "format": LINKS_FORMAT,
            "version": 1,
            "exported": crate::db::now(),
            "links": links,
            "checked": checked,
        });
        let file = std::fs::File::create(path)?;
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(
            "linked_accounts.json",
            zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
        )
        .map_err(|e| Error::Other(e.to_string()))?;
        serde_json::to_writer(&mut zip, &doc)?;
        zip.finish().map_err(|e| Error::Other(e.to_string()))?;
        Ok((links.len(), checked.len()))
    }

    /// Add linked accounts from an export (a zip, or its JSON): nothing is
    /// removed, and a creator read here more recently keeps its date.
    /// Returns (new links, creators read).
    pub fn import_linked_accounts(&self, bytes: &[u8]) -> Result<(usize, usize)> {
        let json: Vec<u8> = if bytes.starts_with(b"PK") {
            let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| Error::Other(e.to_string()))?;
            let mut f = zip.by_name("linked_accounts.json").map_err(|_| {
                Error::Other("not a linked accounts export (no linked_accounts.json in it)".into())
            })?;
            let mut out = Vec::new();
            std::io::Read::read_to_end(&mut f, &mut out)?;
            out
        } else {
            bytes.to_vec()
        };
        let doc: serde_json::Value = serde_json::from_slice(&json)?;
        if doc.get("format").and_then(|f| f.as_str()) != Some(LINKS_FORMAT) {
            return Err(Error::Other("not a linked accounts export".into()));
        }
        let text = |v: &serde_json::Value, i: usize| v.get(i).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let mut added = 0;
        let mut read = 0;
        {
            let mut st = tx.prepare(
                "INSERT INTO linked_accounts (service, creator_id, other_service, other_id, other_name, source)
                 VALUES (?1, ?2, ?3, ?4, NULLIF(?5, ''), ?6)
                 ON CONFLICT(service, creator_id, other_service, other_id) DO UPDATE SET
                   other_name = COALESCE(other_name, excluded.other_name)",
            )?;
            let mut exists = tx.prepare(
                "SELECT 1 FROM linked_accounts WHERE service = ?1 AND creator_id = ?2 AND other_service = ?3 AND other_id = ?4",
            )?;
            for l in doc.get("links").and_then(|x| x.as_array()).into_iter().flatten() {
                let (a, b, c, d) = (text(l, 0), text(l, 1), text(l, 2), text(l, 3));
                if a.is_empty() || b.is_empty() || c.is_empty() || d.is_empty() || (&a, &b) == (&c, &d) {
                    continue;
                }
                if !exists.exists(params![a, b, c, d])? {
                    added += 1;
                }
                st.execute(params![a, b, c, d, text(l, 4), text(l, 5)])?;
            }
            let mut ck = tx.prepare(
                "INSERT INTO linked_accounts_checked (site, service, creator_id, checked_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(site, service, creator_id) DO UPDATE SET checked_at = MAX(checked_at, excluded.checked_at)",
            )?;
            for c in doc.get("checked").and_then(|x| x.as_array()).into_iter().flatten() {
                let at = c.get(3).and_then(|x| x.as_i64()).unwrap_or(0);
                if SiteId::parse(&text(c, 0)).is_err() || text(c, 2).is_empty() {
                    continue;
                }
                ck.execute(params![text(c, 0), text(c, 1), text(c, 2), at])?;
                read += 1;
            }
            // Groups made again from all the links.
            tx.execute("DELETE FROM account_groups", [])?;
        }
        tx.commit()?;
        self.ensure_account_groups()?;
        Ok((added, read))
    }

    /// Import the mapping that ships with the app, once per version of it.
    pub fn import_bundled_links(&self) -> Result<()> {
        use sha2::Digest;
        let bytes: &[u8] = include_bytes!("../data/linked_accounts.zip");
        let hash = hex::encode(sha2::Sha256::digest(bytes));
        if self.db.get_setting("bundled_links")?.as_deref() == Some(hash.as_str()) {
            return Ok(());
        }
        let (added, read) = self.import_linked_accounts(bytes)?;
        if added > 0 || read > 0 {
            log::info!("bundled linked accounts: {added} new links, {read} creators read");
        }
        self.db.set_setting("bundled_links", &hash)
    }

    fn dismissed(&self) -> Result<HashSet<String>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached("SELECT key FROM dismissed_suggestions")?;
        let keys = st.query_map([], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
        Ok(keys)
    }

    pub fn dismiss_suggestion(&self, key: &str) -> Result<()> {
        self.db.conn()?.execute(
            "INSERT OR IGNORE INTO dismissed_suggestions (key) VALUES (?1)",
            params![key],
        )?;
        Ok(())
    }

    /// Possible other accounts of the followed creators, not followed yet:
    /// the ones a site links to them, then creators with the same name on
    /// another platform or under another ID.
    pub fn account_suggestions(&self) -> Result<Vec<AccountSuggestion>> {
        let dismissed = self.dismissed()?;
        let followed = self.followed_keys()?;
        // The followed creators, once per account (the first site in order).
        let order = self.settings().ordered_sites();
        let mut follows: Vec<(SiteId, String, String, String)> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT s.site, s.service, s.creator_id, COALESCE(NULLIF(c.display_name, ''), c.name, s.name), COALESCE(c.name, s.name)
                 FROM subscriptions s LEFT JOIN creators c
                   ON c.site = s.site AND c.service = s.service AND c.id = s.creator_id",
            )?;
            let rows: Vec<(String, String, String, String, String)> = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
                .collect::<std::result::Result<_, _>>()?;
            rows.into_iter()
                .filter_map(|(s, svc, id, shown, _)| Some((SiteId::parse(&s).ok()?, svc, id, shown)))
                .collect()
        };
        follows.sort_by_key(|(s, ..)| order.iter().position(|o| o == s));
        let mut seen = HashSet::new();
        follows.retain(|(_, svc, id, _)| seen.insert((svc.clone(), id.clone())));

        let mut out = Vec::new();
        let mut offered: HashSet<(String, String, String, String)> = HashSet::new();
        for (site, svc, id, name) in &follows {
            for a in self.linked_accounts(svc, id)? {
                if a.followed {
                    continue;
                }
                let key = format!("acct:{svc}:{id}>{}:{}", a.service, a.id);
                if dismissed.contains(&key) {
                    continue;
                }
                offered.insert((svc.clone(), id.clone(), a.service.clone(), a.id.clone()));
                out.push(AccountSuggestion {
                    kind: "linked",
                    site: *site,
                    service: svc.clone(),
                    creator_id: id.clone(),
                    name: name.clone(),
                    other_post_count: None,
                    other: a,
                    key,
                });
            }
        }

        // Same handle (display names are too often alike: "Hannah"): every
        // known creator, once per account.
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        let handles: Vec<(usize, String)> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare_cached(
                "SELECT name FROM creators WHERE site = ?1 AND service = ?2 AND id = ?3",
            )?;
            follows
                .iter()
                .enumerate()
                .filter_map(|(i, (s, svc, id, _))| {
                    st.query_row(params![s.as_str(), svc, id], |r| r.get::<_, String>(0))
                        .ok()
                        .map(|n| (i, name_key(&n)))
                })
                .collect()
        };
        for (i, k) in handles {
            if k.chars().count() >= 4 {
                let v = by_name.entry(k).or_default();
                if !v.contains(&i) {
                    v.push(i);
                }
            }
        }
        if by_name.is_empty() {
            return Ok(out);
        }
        let mut found: Vec<(usize, String, String, String, Option<i64>)> = Vec::new();
        {
            let conn = self.db.conn()?;
            let mut st = conn.prepare("SELECT service, id, name, display_name, post_count FROM creators")?;
            let mut rows = st.query([])?;
            let mut once = HashSet::new();
            while let Some(r) = rows.next()? {
                let name: String = r.get(2)?;
                let shown: Option<String> = r.get(3)?;
                let hits: Vec<usize> = by_name.get(&name_key(&name)).cloned().unwrap_or_default();
                if hits.is_empty() {
                    continue;
                }
                let (svc, id): (String, String) = (r.get(0)?, r.get(1)?);
                if followed.contains(&(svc.clone(), id.clone())) {
                    continue;
                }
                for i in hits {
                    if once.insert((i, svc.clone(), id.clone())) {
                        found.push((i, svc.clone(), id.clone(), shown.clone().filter(|s| !s.is_empty()).unwrap_or(name.clone()), r.get(4)?));
                    }
                }
            }
        }
        for (i, svc, id, other_name, count) in found {
            let (site, fsvc, fid, name) = &follows[i];
            if offered.contains(&(fsvc.clone(), fid.clone(), svc.clone(), id.clone())) {
                continue;
            }
            let key = format!("name:{fsvc}:{fid}>{svc}:{id}");
            if dismissed.contains(&key) {
                continue;
            }
            let (osite, known, _) = self.where_is(&svc, &id)?;
            out.push(AccountSuggestion {
                kind: "name",
                site: *site,
                service: fsvc.clone(),
                creator_id: fid.clone(),
                name: name.clone(),
                other: LinkedAccount {
                    service: svc,
                    id,
                    name: other_name,
                    site: osite,
                    known,
                    followed: false,
                    source: String::new(),
                },
                other_post_count: count,
                key,
            });
        }
        Ok(out)
    }
}

/// Join the accounts linked (directly or not) to this one into one group:
/// its id is the group's first "service:id". Returns the group's accounts.
fn regroup(conn: &r2d2_sqlite::rusqlite::Connection, service: &str, creator_id: &str) -> Result<Vec<(String, String)>> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut todo = vec![(service.to_string(), creator_id.to_string())];
    {
        let mut st = conn.prepare_cached(
            "SELECT other_service, other_id FROM linked_accounts WHERE service = ?1 AND creator_id = ?2",
        )?;
        while let Some(at) = todo.pop() {
            if !seen.insert(at.clone()) || seen.len() > 200 {
                continue;
            }
            let next: Vec<(String, String)> = st
                .query_map(params![at.0, at.1], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            todo.extend(next.into_iter().filter(|n| !seen.contains(n)));
        }
    }
    let mut members: Vec<(String, String)> = seen.into_iter().collect();
    members.sort();
    let grp = members.first().map(|(s, i)| format!("{s}:{i}")).unwrap_or_default();
    let mut st = conn.prepare_cached(
        "INSERT INTO account_groups (service, creator_id, grp) VALUES (?1, ?2, ?3)
         ON CONFLICT(service, creator_id) DO UPDATE SET grp = excluded.grp",
    )?;
    for (s, i) in &members {
        st.execute(params![s, i, grp])?;
    }
    Ok(members)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(tag: &str) -> (Core, std::path::PathBuf) {
        let tmp = std::env::temp_dir().join(format!("stashddl-acct-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(crate::http::Http::new(db.clone()).unwrap());
        let core = Core::new(
            app.handle().clone(),
            db,
            http,
            crate::settings::Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        );
        (core, tmp)
    }

    #[test]
    fn linked_accounts_group_and_survive_export_and_import() {
        let (a, tmp) = core("a");
        let list = |v: &[(&str, &str, &str)]| -> Vec<(String, String, String)> {
            v.iter().map(|(s, i, n)| (s.to_string(), i.to_string(), n.to_string())).collect()
        };
        // Fanbox lists Patreon and Gumroad; Patreon (read elsewhere) lists
        // SubscribeStar: all four are one group.
        a.store_linked_accounts(SiteId::Kemono, "fanbox", "1", &list(&[("patreon", "2", "P"), ("gumroad", "3", "G")]))
            .unwrap();
        a.store_linked_accounts(SiteId::Pawchive, "patreon", "2", &list(&[("subscribestar", "x", "S")])).unwrap();
        a.store_linked_accounts(SiteId::Kemono, "fanbox", "9", &[]).unwrap();
        let g = a.account_group("subscribestar", "x").unwrap();
        assert_eq!(g.len(), 4);
        assert_eq!(a.account_group("gumroad", "3").unwrap(), g);
        let zip = tmp.join("links.zip");
        let (links, read) = a.export_linked_accounts(&zip).unwrap();
        assert!(links >= 8 && read == 3);

        let (b, tmp_b) = core("b");
        let (added, read) = b.import_linked_accounts(&std::fs::read(&zip).unwrap()).unwrap();
        assert_eq!((added, read), (links, 3));
        assert_eq!(b.account_group("fanbox", "1").unwrap(), g);
        // Read before: not read again by the mapping.
        assert!(b.links_checked_at(SiteId::Kemono, "fanbox", "9").is_some());
        // Importing again adds nothing.
        assert_eq!(b.import_linked_accounts(&std::fs::read(&zip).unwrap()).unwrap().0, 0);
        assert!(b.import_linked_accounts(b"{}").is_err());
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::remove_dir_all(&tmp_b);
    }

    #[test]
    fn the_bundled_mapping_reads() {
        let (a, tmp) = core("bundled");
        a.import_bundled_links().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn names_compare_by_letters_and_digits() {
        assert_eq!(name_key("Mantis-X"), name_key("mantisx"));
        assert_eq!(name_key("Mantis_X"), "mantisx");
        assert_ne!(name_key("Mantis"), name_key("MantisX"));
    }
}
