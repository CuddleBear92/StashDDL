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

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;
use tauri::Emitter;

use crate::core::Core;
use crate::error::{Error, Result};
use crate::sites::{Family, SiteId};

/// Marks an export of linked accounts.
const LINKS_FORMAT: &str = "stashddl-linked-accounts";
pub(crate) const SHARED_FORMAT: &str = "argonaut-creator-links";
const SHARED_URL: &str = "https://raw.githubusercontent.com/The-Nautilus-Society/Argonaut-Cache/main/creator-links/linked_accounts.json";
pub(crate) const MAX_LINK_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_LINK_EDGES: usize = 250_000;
type AccountKey = (String, String);
type Edge = (AccountKey, AccountKey);

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SharedLinks {
    pub(crate) format: String,
    pub(crate) version: u32,
    pub(crate) links: Vec<[String; 4]>,
    pub(crate) blacklist: Vec<[String; 4]>,
}

fn edge(a: AccountKey, b: AccountKey) -> Edge {
    if a < b { (a, b) } else { (b, a) }
}

pub(crate) fn valid_key(service: &str, id: &str) -> bool {
    !service.is_empty() && service.len() <= 32
        && service.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && !id.is_empty() && id.len() <= 256
        && id.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '@' | '+' | '~'))
}

fn validate_rows(rows: Vec<[String; 4]>) -> Result<BTreeSet<Edge>> {
    rows.into_iter().map(|[a,b,c,d]| {
        if !valid_key(&a, &b) || !valid_key(&c, &d) || (&a, &b) == (&c, &d) {
            return Err(Error::other("Invalid creator link ID in the shared map"));
        }
        Ok(edge((a,b), (c,d)))
    }).collect()
}

fn edge_row(((a,b),(c,d)): Edge) -> [String; 4] { [a,b,c,d] }

fn blocked(conn: &r2d2_sqlite::rusqlite::Connection, a: &AccountKey, b: &AccountKey) -> Result<bool> {
    Ok(conn.prepare_cached(
        "SELECT 1 FROM removed_links WHERE (service = ?1 AND creator_id = ?2 AND other_service = ?3 AND other_id = ?4)
          OR (service = ?3 AND creator_id = ?4 AND other_service = ?1 AND other_id = ?2)"
    )?.exists(params![a.0, a.1, b.0, b.1])?)
}

fn block_edge(conn: &r2d2_sqlite::rusqlite::Connection, a: &AccountKey, b: &AccountKey) -> Result<()> {
    for (a,b) in [(a,b),(b,a)] {
        conn.execute("INSERT OR IGNORE INTO removed_links VALUES (?1, ?2, ?3, ?4, ?5)",
            params![a.0,a.1,b.0,b.1,crate::db::now()])?;
        conn.execute("DELETE FROM linked_accounts WHERE service=?1 AND creator_id=?2 AND other_service=?3 AND other_id=?4",
            params![a.0,a.1,b.0,b.1])?;
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedLinkSync {
    pub added: usize,
    pub blacklisted: usize,
    pub unchanged: bool,
    pub queries_added: usize,
    pub queries_blacklisted: usize,
    pub social_added: usize,
    pub social_blacklisted: usize,
}


/// How long a site's list of a creator's linked accounts is trusted.
const RECHECK: i64 = 30 * 24 * 3600;

/// Goes up whenever links change (for caches of grouped listings).
pub static LINKS_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn links_changed() {
    LINKS_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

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
    /// Enabled mirrors that index this account and don't report zero posts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub available_sites: Vec<SiteId>,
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
    /// The ID linked accounts are kept under for a creator. Kemono-family
    /// sites use the platform's own ID; cum.st keys Patreon creators by their
    /// vanity name (and OnlyFans ones by number), so a cum.st creator uses
    /// the ID of its copy on a Kemono-family site.
    pub fn account_id(&self, site: Option<SiteId>, service: &str, creator_id: &str) -> String {
        let Some(site) = site.filter(|s| s.family() != Family::Kemono) else {
            return creator_id.to_string();
        };
        self.creator_copies(site, service, creator_id)
            .into_iter()
            .find(|(s, _)| s.family() == Family::Kemono)
            .map(|(_, id)| id)
            .unwrap_or_else(|| creator_id.to_string())
    }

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
                    if let Err(e) = self.store_linked_accounts(s, service, &cid, &list, true) {
                        log::warn!("storing linked accounts: {e}");
                    }
                }
                Err(Error::NotFound) | Err(Error::Api { status: 404, .. }) => {
                    let _ = self.store_linked_accounts(s, service, &cid, &[], false);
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
    /// other, both ways (the creator itself included), except links the
    /// user removed. `fresh`: the list was read just now, so links this
    /// site gave for the creator before and no longer lists are dropped.
    fn store_linked_accounts(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        list: &[(String, String, String)],
        fresh: bool,
    ) -> Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        let mut changed = false;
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
                   other_name = COALESCE(NULLIF(excluded.other_name, ''), other_name)
                 WHERE other_name IS NOT COALESCE(NULLIF(excluded.other_name, ''), other_name)",
            )?;
            let mut removed = tx.prepare_cached(
                "SELECT 1 FROM removed_links WHERE (service = ?1 AND creator_id = ?2 AND other_service = ?3 AND other_id = ?4) OR (service = ?3 AND creator_id = ?4 AND other_service = ?1 AND other_id = ?2)",
            )?;
            let mut touched: Vec<(String, String)> = group.iter().map(|(s,i,_)| (s.clone(),i.clone())).collect();
            if fresh {
                // Links this site gave for the creator that it no longer lists.
                let gone: Vec<(String, String)> = {
                    let mut q = tx.prepare_cached(
                        "SELECT other_service, other_id FROM linked_accounts
                         WHERE service = ?1 AND creator_id = ?2 AND source = ?3",
                    )?;
                    let rows: Vec<(String, String)> = q
                        .query_map(params![service, creator_id, site.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<std::result::Result<_, _>>()?;
                    rows.into_iter()
                        .filter(|(s2, i2)| !list.iter().any(|(s, i, _)| (s, i) == (s2, i2)))
                        .collect()
                };
                for (s2, i2) in gone {
                    changed |= tx.execute(
                        "DELETE FROM linked_accounts WHERE source = ?5 AND
                           ((service = ?1 AND creator_id = ?2 AND other_service = ?3 AND other_id = ?4)
                         OR (service = ?3 AND creator_id = ?4 AND other_service = ?1 AND other_id = ?2))",
                        params![service, creator_id, s2, i2, site.as_str()],
                    )? != 0;
                    touched.push((s2, i2));
                }
            }
            for a in &group {
                for b in &group {
                    if (&a.0, &a.1) != (&b.0, &b.1) && !removed.exists(params![a.0, a.1, b.0, b.1])? {
                        changed |= st.execute(params![a.0, a.1, b.0, b.1, b.2, site.as_str()])? != 0;
                    }
                }
            }
            tx.execute(
                "INSERT OR REPLACE INTO linked_accounts_checked (site, service, creator_id, checked_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![site.as_str(), service, creator_id, crate::db::now()],
            )?;
            // A refreshed list with exactly the same evidence cannot change
            // group membership. Avoid rebuilding the graph and reconciling
            // profile queries while holding SQLite's only writer.
            if changed {
                rebuild_groups(&tx, &touched)?;
            }
        }
        tx.commit()?;
        if changed { links_changed(); }
        Ok(())
    }

    /// Take an account out of this creator's group: every link between it
    /// and the group's other accounts goes, and stays gone when a site lists
    /// it again.
    pub fn remove_linked_account(&self, service: &str, creator_id: &str, other_service: &str, other_id: &str) -> Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        let mut members = self_group(&tx, service, creator_id)?;
        {
            let now = crate::db::now();
            let mut del = tx.prepare_cached(
                "DELETE FROM linked_accounts WHERE service = ?1 AND creator_id = ?2 AND other_service = ?3 AND other_id = ?4",
            )?;
            let mut tomb = tx.prepare_cached(
                "INSERT OR REPLACE INTO removed_links (service, creator_id, other_service, other_id, removed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (s, i) in members.iter().filter(|(s, i)| (s.as_str(), i.as_str()) != (other_service, other_id)) {
                del.execute(params![s, i, other_service, other_id])?;
                del.execute(params![other_service, other_id, s, i])?;
                tomb.execute(params![s, i, other_service, other_id, now])?;
                tomb.execute(params![other_service, other_id, s, i, now])?;
            }
            members.push((other_service.to_string(), other_id.to_string()));
            rebuild_groups(&tx, &members)?;
        }
        tx.commit()?;
        links_changed();
        Ok(())
    }

    /// Link another account by hand, unless either group's blacklist forbids it.
    pub fn add_linked_account(
        &self,
        service: &str,
        creator_id: &str,
        other_service: &str,
        other_id: &str,
        other_name: &str,
    ) -> Result<()> {
        if (service, creator_id) == (other_service, other_id) || other_service.is_empty() || other_id.is_empty() {
            return Err(Error::Other("pick another account".into()));
        }
        let own_name: String = self.where_is(service, creator_id)?.2.unwrap_or_default();
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        {
            let mut a = self_group(&tx, service, creator_id)?;
            let b = self_group(&tx, other_service, other_id)?;
            for m in &a {
                for n in &b {
                    if blocked(&tx, m, n)? {
                        return Err(Error::other("These accounts are blacklisted and cannot be linked."));
                    }
                }
            }
            let mut ins = tx.prepare_cached(
                "INSERT INTO linked_accounts (service, creator_id, other_service, other_id, other_name, source)
                 VALUES (?1, ?2, ?3, ?4, NULLIF(?5, ''), 'manual')
                 ON CONFLICT(service, creator_id, other_service, other_id) DO UPDATE SET source = 'manual'",
            )?;
            ins.execute(params![service, creator_id, other_service, other_id, other_name])?;
            ins.execute(params![other_service, other_id, service, creator_id, own_name])?;
            a.extend(b);
            rebuild_groups(&tx, &a)?;
        }
        tx.commit()?;
        links_changed();
        Ok(())
    }

    /// Accounts blacklisted against this creator's group.
    pub fn removed_linked_accounts(&self, service: &str, creator_id: &str) -> Result<Vec<LinkedAccount>> {
        let mut members = self.account_group(service, creator_id)?;
        if members.is_empty() {
            members.push((service.to_string(), creator_id.to_string()));
        }
        let mut found: Vec<(String, String)> = vec![];
        {
            let conn = self.db.conn()?;
            let mut st = conn.prepare_cached(
                "SELECT other_service, other_id FROM removed_links WHERE service = ?1 AND creator_id = ?2
                 UNION SELECT service, creator_id FROM removed_links WHERE other_service = ?1 AND other_id = ?2",
            )?;
            for (s, i) in &members {
                for r in st.query_map(params![s, i], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                    let r = r?;
                    if !members.contains(&r) && !found.contains(&r) {
                        found.push(r);
                    }
                }
            }
        }
        found.sort();
        found
            .into_iter()
            .map(|key| self.resolve_linked_account(key, None, false, "removed".into()))
            .collect()
    }

    /// A name a site gave the account in a link.
    fn stored_link_name(&self, service: &str, id: &str) -> Option<String> {
        self.db
            .conn()
            .ok()?
            .query_row(
                "SELECT other_name FROM linked_accounts WHERE other_service = ?1 AND other_id = ?2
                   AND COALESCE(other_name, '') <> '' LIMIT 1",
                params![service, id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    fn resolve_linked_account(
        &self,
        (service, id): (String, String),
        link_name: Option<String>,
        followed: bool,
        source: String,
    ) -> Result<LinkedAccount> {
        let (site, known, local_name) = self.where_is(&service, &id)?;
        let name = link_name.filter(|n| !n.is_empty()).or(local_name)
            .or_else(|| self.stored_link_name(&service, &id))
            .unwrap_or_else(|| id.clone());
        Ok(LinkedAccount { service, id, name, site, known, available_sites: Vec::new(), followed, source })
    }

    /// Accounts to link by hand: a creator link of a Kemono-family site
    /// (".../patreon/user/123"), "patreon:123", or creators whose name
    /// has the text (up to 30).
    pub fn find_accounts(&self, query: &str) -> Result<Vec<LinkedAccount>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(vec![]);
        }
        let parsed: Option<(String, String)> = {
            let path = q.split(['?', '#']).next().unwrap_or("");
            let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
            if let Some(u) = parts.iter().position(|p| *p == "user").filter(|u| *u >= 1 && u + 1 < parts.len()) {
                Some((parts[u - 1].to_string(), parts[u + 1].to_string()))
            } else if let Some((svc, id)) = q.split_once(':').filter(|(s, i)| {
                !s.is_empty() && !i.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric()) && !i.contains('/')
            }) {
                Some((svc.to_lowercase(), id.to_string()))
            } else {
                None
            }
        };
        let keys: Vec<(String, String)> = match parsed {
            Some(k) => vec![k],
            None => {
                let conn = self.db.conn()?;
                let mut st = conn.prepare_cached(
                    "SELECT service, id FROM creators
                     WHERE name LIKE ?1 ESCAPE '\\' OR display_name LIKE ?1 ESCAPE '\\'
                     GROUP BY service, id ORDER BY MAX(favorited) DESC LIMIT 30",
                )?;
                let like = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
                let rows = st
                    .query_map(params![like], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<std::result::Result<_, _>>()?;
                rows
            }
        };
        let followed = self.followed_keys()?;
        let mut found: Vec<LinkedAccount> = keys
            .into_iter()
            .map(|key| {
                let is_followed = followed.contains(&key);
                self.resolve_linked_account(key, None, is_followed, String::new())
            })
            .collect::<Result<_>>()?;
        // The same name first, then names that start with it.
        let want = name_key(q);
        found.sort_by_key(|a| {
            let k = name_key(&a.name);
            if k == want {
                0
            } else if k.starts_with(&want) {
                1
            } else {
                2
            }
        });
        Ok(found)
    }

    /// Group every linked account (once, when the groups were never made).
    pub fn ensure_account_groups(&self) -> Result<()> {
        let repaired = self.db.get_setting("blacklist_group_version")?.as_deref() == Some("1");
        let mut conn = self.db.conn()?;
        let missing: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM linked_accounts) AND NOT EXISTS(SELECT 1 FROM account_groups)",
            [], |r| r.get(0))?;
        if repaired && !missing { return Ok(()); }
        let tx = conn.write_transaction()?;
        rebuild_all_groups(&tx)?;
        tx.commit()?;
        drop(conn);
        self.db.set_setting("blacklist_group_version", "1")?;
        links_changed();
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

    /// The creator's linked accounts as stored (see `check_linked_accounts`):
    /// every other account of its group, with the site that linked it
    /// directly ("" when linked through another account).
    pub fn linked_accounts(&self, service: &str, creator_id: &str) -> Result<Vec<LinkedAccount>> {
        let rows: Vec<(String, String, Option<String>, String)> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare_cached(
                "SELECT l.other_service, l.other_id, l.other_name, l.source FROM linked_accounts l
                 JOIN account_groups g ON g.service = l.service AND g.creator_id = l.creator_id
                 JOIN account_groups h ON h.service = l.other_service AND h.creator_id = l.other_id AND h.grp = g.grp
                 WHERE l.service = ?1 AND l.creator_id = ?2 ORDER BY l.other_service, l.other_id",
            )?;
            let mut rows: Vec<(String, String, Option<String>, String)> = st
                .query_map(params![service, creator_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<std::result::Result<_, _>>()?;
            for (s, i) in self_group(&conn, service, creator_id)? {
                if (s.as_str(), i.as_str()) != (service, creator_id) && !rows.iter().any(|r| (&r.0, &r.1) == (&s, &i)) {
                    rows.push((s, i, None, String::new()));
                }
            }
            rows.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
            rows
        };
        let followed = self.followed_keys()?;
        let mut accounts: Vec<LinkedAccount> = rows.into_iter()
            .map(|(svc, id, name, source)| {
                let key = (svc, id);
                let is_followed = followed.contains(&key);
                self.resolve_linked_account(key, name, is_followed, source)
            })
            .collect::<Result<_>>()?;
        if !accounts.is_empty() {
            let settings = self.settings();
            let conn = self.db.conn()?;
            let mut indexed = conn.prepare_cached(
                "SELECT 1 FROM creators WHERE site = ?1 AND service = ?2 AND id = ?3
                 AND (post_count IS NULL OR post_count > 0)",
            )?;
            for account in &mut accounts {
                for site in settings.ordered_sites() {
                    if settings.site_enabled(site) && site.services().contains(&account.service.as_str())
                        && indexed.exists(params![site.as_str(), account.service, account.id])?
                    {
                        account.available_sites.push(site);
                    }
                }
            }
        }
        Ok(accounts)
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
                        let _ = self.store_linked_accounts(site, &service, &id, &list, true);
                    }
                    Err(Error::NotFound) | Err(Error::Api { status: 404, .. }) => {
                        let _ = self.store_linked_accounts(site, &service, &id, &[], false);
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
        let removed: Vec<serde_json::Value> = {
            let mut st = conn.prepare(
                "SELECT service, creator_id, other_service, other_id FROM removed_links ORDER BY service, creator_id",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok(serde_json::json!([
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?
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
            "removed": removed,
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

    /// Add linked accounts from a local backup (zip or JSON), preserving
    /// newer check dates; blacklist entries override all positive links.
    /// Returns (new links, creators read).
    pub fn import_linked_accounts(&self, bytes: &[u8]) -> Result<(usize, usize)> {
        if bytes.len() > MAX_LINK_BYTES {
            return Err(Error::other("Linked accounts export exceeds the allowed size"));
        }
        let json: Vec<u8> = if bytes.starts_with(b"PK") {
            let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| Error::Other(e.to_string()))?;
            let mut f = zip.by_name("linked_accounts.json").map_err(|_| {
                Error::Other("not a linked accounts export (no linked_accounts.json in it)".into())
            })?;
            let mut out = Vec::new();
            std::io::Read::read_to_end(&mut std::io::Read::take(&mut f, (MAX_LINK_BYTES+1) as u64), &mut out)?;
            if out.len() > MAX_LINK_BYTES {
                return Err(Error::other("Linked accounts export exceeds the allowed size"));
            }
            out
        } else {
            bytes.to_vec()
        };
        let doc: serde_json::Value = serde_json::from_slice(&json)?;
        if doc.get("format").and_then(|f| f.as_str()) == Some(crate::creator_profiles::PROFILE_FORMAT) {
            let result = self.import_creator_profiles(&json)?;
            return Ok((result.added, 0));
        }
        if doc.get("format").and_then(|f| f.as_str()) == Some(SHARED_FORMAT) {
            let result = self.import_shared_links(&json)?;
            return Ok((result.added, 0));
        }
        if doc.get("format").and_then(|f| f.as_str()) != Some(LINKS_FORMAT)
            || doc.get("version").and_then(|v| v.as_u64()) != Some(1)
        {
            return Err(Error::Other("not a linked accounts export".into()));
        }
        let text = |v: &serde_json::Value, i: usize| v.get(i).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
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
            // Blacklists override positive links even if manually added here.
            for r in doc.get("removed").and_then(|x| x.as_array()).into_iter().flatten() {
                let a = (text(r, 0), text(r, 1));
                let b = (text(r, 2), text(r, 3));
                if a == b || a.0.is_empty() || a.1.is_empty() || b.0.is_empty() || b.1.is_empty() {
                    continue;
                }
                block_edge(&tx, &a, &b)?;
            }
            let mut removed = tx.prepare(
                "SELECT 1 FROM removed_links WHERE (service = ?1 AND creator_id = ?2 AND other_service = ?3 AND other_id = ?4) OR (service = ?3 AND creator_id = ?4 AND other_service = ?1 AND other_id = ?2)",
            )?;
            for l in doc.get("links").and_then(|x| x.as_array()).into_iter().flatten() {
                let (a, b, c, d) = (text(l, 0), text(l, 1), text(l, 2), text(l, 3));
                if a.is_empty() || b.is_empty() || c.is_empty() || d.is_empty() || (&a, &b) == (&c, &d) {
                    continue;
                }
                if removed.exists(params![a, b, c, d])? {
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
            rebuild_all_groups(&tx)?;
        }
        tx.commit()?;
        links_changed();
        Ok((added, read))
    }

    /// Export only platform identities, never names, follows, check history or tokens.
    pub fn export_shared_links(&self, path: &std::path::Path) -> Result<(usize, usize)> {
        let conn = self.db.conn()?;
        let tx = conn.unchecked_transaction()?;
        let doc = read_shared_links(&tx)?;
        tx.commit()?;
        drop(conn);
        if doc.links.len() + doc.blacklist.len() > MAX_LINK_EDGES {
            return Err(Error::other("Shared linked accounts map has too many entries"));
        }
        let bytes = serde_json::to_vec(&doc)?;
        if bytes.len() > MAX_LINK_BYTES { return Err(Error::other("Shared linked accounts map exceeds the allowed size")); }
        // Never truncate an existing export if the write fails.
        use std::io::Write;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| std::path::Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|e| e.error)?;
        Ok((doc.links.len(), doc.blacklist.len()))
    }

    pub fn import_shared_links(&self, bytes: &[u8]) -> Result<SharedLinkSync> {
        if bytes.len() > MAX_LINK_BYTES { return Err(Error::other("Shared linked accounts map exceeds the allowed size")); }
        let doc: SharedLinks = serde_json::from_slice(bytes)?;
        if doc.format != SHARED_FORMAT || doc.version != 1 || doc.links.len()+doc.blacklist.len() > MAX_LINK_EDGES {
            return Err(Error::other("Unsupported or oversized shared linked accounts map"));
        }
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        let result = apply_shared_links(&tx, doc)?;
        tx.commit()?;
        links_changed();
        let _ = self.app.emit("creator-links-changed", ());
        Ok(result)
    }

    /// Download the reviewed public snapshot anonymously, bounded; don't
    /// rewrite the database when its contents are unchanged.
    pub async fn sync_shared_links(self: &Arc<Self>) -> Result<SharedLinkSync> {
        self.sync_profile_feed(true).await
    }

    /// Contribution previews must verify the current profile JSON; an old
    /// link-only feed is not enough to confirm a contribution.
    pub async fn sync_creator_profiles(self: &Arc<Self>) -> Result<SharedLinkSync> {
        self.sync_profile_feed(false).await
    }

    async fn sync_profile_feed(self: &Arc<Self>, allow_legacy: bool) -> Result<SharedLinkSync> {
        use sha2::Digest;
        static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        use std::sync::atomic::Ordering;
        if RUNNING.swap(true, Ordering::AcqRel) {
            return Err(Error::other("Creator link cache sync is already running"));
        }
        struct Done;
        impl Drop for Done { fn drop(&mut self) { RUNNING.store(false, Ordering::Release); } }
        let _done = Done;
        let publication = self.profile_publication()?;
        // A newly supported board may have been skipped by the older client,
        // so an unchanged remote hash must be reimported once after support changes.
        let mut supported: Vec<_> = crate::boorus::Booru::all().iter().filter(|b| b.def().group.is_none()).map(|b| b.key().to_owned()).collect();
        supported.extend(crate::creator_profiles::SOCIAL_TARGETS.iter().map(|s|s.to_string()));
        supported.sort();
        let supported = supported.join(",");
        let same_support = self.db.get_setting("shared_profile_boorus")?.as_deref() == Some(supported.as_str());
        let mut profile = true;
        let mut version = 3;
        let mut etag_key = "shared_profiles_v3_etag";
        let mut hash_key = "shared_profiles_v3_hash";
        let mut req = self.http.client().get(crate::creator_profiles::PROFILE_V3_URL);
        // An ETag without matching published-count metadata cannot establish
        // the repository stats. Read the full JSON once after upgrade.
        if same_support && publication.as_ref().is_some_and(|p|p.version == version) {
            if let Some(etag) = self.db.get_setting(etag_key)?.filter(|t| !t.is_empty()) {
                req = req.header(reqwest::header::IF_NONE_MATCH, etag);
            }
        }
        let mut response = self.http.send(req).await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            version = 2;
            etag_key = "shared_profiles_v2_etag";
            hash_key = "shared_profiles_v2_hash";
            let mut req = self.http.client().get(crate::creator_profiles::PROFILE_V2_URL);
            if same_support && publication.as_ref().is_some_and(|p|p.version == version) {
                if let Some(etag) = self.db.get_setting(etag_key)?.filter(|t| !t.is_empty()) {
                    req = req.header(reqwest::header::IF_NONE_MATCH, etag);
                }
            }
            response = self.http.send(req).await?;
        }
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            version = 1;
            etag_key = "shared_profiles_etag";
            hash_key = "shared_profiles_hash";
            let mut req = self.http.client().get(crate::creator_profiles::PROFILE_URL);
            if same_support && publication.as_ref().is_some_and(|p|p.version == version) {
                if let Some(etag) = self.db.get_setting(etag_key)?.filter(|t| !t.is_empty()) {
                    req = req.header(reqwest::header::IF_NONE_MATCH, etag);
                }
            }
            response = self.http.send(req).await?;
        }
        // Older cache deployments remain usable, but malformed data must
        // never silently fall back and be considered successfully synced.
        if allow_legacy && response.status() == reqwest::StatusCode::NOT_FOUND {
            profile = false;
            etag_key = "shared_links_etag";
            hash_key = "shared_links_hash";
            let mut req = self.http.client().get(SHARED_URL);
            if let Some(etag) = self.db.get_setting(etag_key)?.filter(|t| !t.is_empty()) {
                req = req.header(reqwest::header::IF_NONE_MATCH, etag);
            }
            response = self.http.send(req).await?;
        }
        // The small append-only registry may be edited without rewriting the
        // compact snapshot. Check both, even when the profile ETag is unchanged.
        let registry = if profile && version >= 2 && (response.status().is_success() || response.status() == reqwest::StatusCode::NOT_MODIFIED) {
            let registry = self.http.send(self.http.client().get(crate::creator_profiles::SITE_REGISTRY_URL)).await?
                .error_for_status()?.bounded_bytes(512 * 1024).await?;
            Some(crate::creator_profiles::decode_site_registry(&registry)?)
        } else { None };
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            if profile { self.touch_profile_publication(registry)?; }
            return Ok(SharedLinkSync { unchanged: true, ..Default::default() });
        }
        let response = response.error_for_status()?;
        let etag = response.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let bytes = response.bounded_bytes(MAX_LINK_BYTES).await?;
        let hash = hex::encode(sha2::Sha256::digest(&bytes));
        let already_imported = (!profile || same_support) && self.db.get_setting(hash_key)?.as_deref() == Some(hash.as_str());
        let core = self.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let result = if profile { core.sync_profile_document(&bytes, already_imported, version, registry)? }
                else if already_imported { SharedLinkSync { unchanged: true, ..Default::default() } }
                else { core.import_shared_links(&bytes)? };
            core.db.set_setting(hash_key, &hash)?;
            core.db.set_setting(etag_key, etag.as_deref().unwrap_or(""))?;
            if profile { core.db.set_setting("shared_profile_boorus", &supported)?; }
            Ok(result)
        }).await.map_err(|e| Error::other(e.to_string()))?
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
            let is_blocked = {
                let conn = self.db.conn()?;
                blocked(&conn, &(fsvc.clone(), fid.clone()), &(svc.clone(), id.clone()))?
            };
            if is_blocked || dismissed.contains(&key) {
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
                    available_sites: Vec::new(),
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

pub(crate) fn read_shared_links(conn: &r2d2_sqlite::rusqlite::Connection) -> Result<SharedLinks> {
        let read = |table| -> Result<BTreeSet<Edge>> {
            let sql = format!("SELECT service, creator_id, other_service, other_id FROM {table}");
            let mut st = conn.prepare(&sql)?;
            let rows = st.query_map([], |r| Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                                               (r.get::<_, String>(2)?, r.get::<_, String>(3)?))))?;
            let mut out = BTreeSet::new();
            for row in rows {
                let (a,b) = row?;
                if a != b && valid_key(&a.0, &a.1) && valid_key(&b.0, &b.1) {
                    out.insert(edge(a,b));
                }
            }
            Ok(out)
        };
        let black = read("removed_links")?;
        let links: Vec<_> = read("linked_accounts")?.difference(&black).cloned().map(edge_row).collect();
        let blacklist: Vec<_> = black.into_iter().map(edge_row).collect();
        Ok(SharedLinks { format: SHARED_FORMAT.into(), version: 1, links, blacklist })
}

pub(crate) fn apply_shared_links(conn: &r2d2_sqlite::rusqlite::Connection, doc: SharedLinks) -> Result<SharedLinkSync> {
        let blacklist = validate_rows(doc.blacklist)?;
        let links = validate_rows(doc.links)?;
        for (a,b) in &blacklist { block_edge(conn,a,b)?; }
        let mut added = 0;
        {
            let mut insert = conn.prepare_cached("INSERT OR IGNORE INTO linked_accounts
                (service,creator_id,other_service,other_id,source) VALUES (?1,?2,?3,?4,'shared')")?;
            for (a,b) in links.difference(&blacklist) {
                if !blocked(conn,a,b)? {
                    let n = insert.execute(params![a.0,a.1,b.0,b.1])?;
                    let m = insert.execute(params![b.0,b.1,a.0,a.1])?;
                    if n+m > 0 { added += 1; }
                }
            }
        }
        rebuild_all_groups(conn)?;
    Ok(SharedLinkSync { added, blacklisted: blacklist.len(), ..Default::default() })
}

/// The accounts in this one's group (itself at least).
pub(crate) fn self_group(conn: &r2d2_sqlite::rusqlite::Connection, service: &str, creator_id: &str) -> Result<Vec<(String, String)>> {
    let mut st = conn.prepare_cached(
        "SELECT service, creator_id FROM account_groups WHERE grp =
           (SELECT grp FROM account_groups WHERE service = ?1 AND creator_id = ?2)",
    )?;
    let mut rows: Vec<(String, String)> = st
        .query_map(params![service, creator_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    if rows.is_empty() {
        rows.push((service.to_string(), creator_id.to_string()));
    }
    Ok(rows)
}

/// Make the groups of these accounts (and of every account in their old
/// groups) again, after links went.
fn rebuild_groups(conn: &r2d2_sqlite::rusqlite::Connection, accounts: &[(String, String)]) -> Result<()> {
    let mut all: Vec<(String, String)> = vec![];
    for (s, i) in accounts {
        for m in self_group(conn, s, i)? {
            if !all.contains(&m) {
                all.push(m);
            }
        }
    }
    let mut del = conn.prepare_cached("DELETE FROM account_groups WHERE service = ?1 AND creator_id = ?2")?;
    for (s, i) in &all {
        del.execute(params![s, i])?;
    }
    let mut done: HashSet<(String, String)> = HashSet::new();
    for (s, i) in &all {
        if done.contains(&(s.clone(), i.clone())) {
            continue;
        }
        for m in regroup(conn, s, i)? {
            done.insert(m);
        }
    }
    crate::creator_profiles::reconcile_accounts(conn, &all)?;
    Ok(())
}

/// Rebuild all components in one transaction; no observer sees a half-rebuilt map.
fn rebuild_all_groups(conn: &r2d2_sqlite::rusqlite::Connection) -> Result<()> {
    conn.execute("DELETE FROM linked_accounts AS l WHERE EXISTS (
        SELECT 1 FROM removed_links b WHERE
        (b.service=l.service AND b.creator_id=l.creator_id AND b.other_service=l.other_service AND b.other_id=l.other_id)
        OR (b.service=l.other_service AND b.creator_id=l.other_id AND b.other_service=l.service AND b.other_id=l.creator_id))", [])?;
    conn.execute("DELETE FROM account_groups", [])?;
    let mut st = conn.prepare("SELECT service, creator_id FROM linked_accounts UNION SELECT other_service, other_id FROM linked_accounts ORDER BY 1,2")?;
    let starts: Vec<AccountKey> = st.query_map([], |r| Ok((r.get(0)?,r.get(1)?)))?.collect::<std::result::Result<_,_>>()?;
    let mut done = HashSet::new();
    for (s,i) in starts {
        if done.contains(&(s.clone(),i.clone())) { continue; }
        done.extend(regroup(conn,&s,&i)?);
    }
    crate::creator_profiles::reconcile_all(conn)?;
    Ok(())
}

/// Build a deterministic partition of one positive component. A forbidden
/// pair can never be joined even through a third account. Keep unrelated
/// positive evidence for review rather than deleting it permanently.
fn regroup(conn: &r2d2_sqlite::rusqlite::Connection, service: &str, creator_id: &str) -> Result<Vec<AccountKey>> {
    let mut seen = HashSet::new();
    let mut todo = vec![(service.to_string(), creator_id.to_string())];
    let mut edges = BTreeSet::new();
    let mut forbidden = HashSet::new();
    let mut neighbors = conn.prepare_cached(
        "SELECT other_service, other_id, source FROM linked_accounts WHERE service=?1 AND creator_id=?2
         UNION SELECT service, creator_id, source FROM linked_accounts WHERE other_service=?1 AND other_id=?2"
    )?;
    let mut blacklist = conn.prepare_cached(
        "SELECT other_service, other_id FROM removed_links WHERE service=?1 AND creator_id=?2
         UNION SELECT service, creator_id FROM removed_links WHERE other_service=?1 AND other_id=?2"
    )?;
    while let Some(at) = todo.pop() {
        if !seen.insert(at.clone()) { continue; }
        for row in neighbors.query_map(params![at.0,at.1], |r| Ok(((r.get::<_,String>(0)?,r.get::<_,String>(1)?),r.get::<_,String>(2)?)))? {
            let (next,source) = row?;
            // Prefer manual evidence among acceptable links, but blacklist wins.
            edges.insert((source != "manual", edge(at.clone(),next.clone())));
            if !seen.contains(&next) { todo.push(next); }
        }
        for row in blacklist.query_map(params![at.0,at.1], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))? {
            forbidden.insert(edge(at.clone(),row?));
        }
    }
    let mut members: Vec<_> = seen.into_iter().collect();
    members.sort();
    let mut index: HashMap<AccountKey,usize> = members.iter().cloned().enumerate().map(|(i,m)|(m,i)).collect();
    let mut groups: Vec<Vec<AccountKey>> = members.iter().cloned().map(|m| vec![m]).collect();
    for (_, (a,b)) in edges {
        let (mut x,mut y) = (index[&a],index[&b]);
        if x==y || groups[x].len()+groups[y].len()>200 { continue; }
        if !forbidden.is_empty() && groups[x].iter().any(|a| groups[y].iter().any(|b| forbidden.contains(&edge(a.clone(),b.clone())))) { continue; }
        if groups[x].len() < groups[y].len() { std::mem::swap(&mut x,&mut y); }
        for m in std::mem::take(&mut groups[y]) {
            index.insert(m.clone(),x);
            groups[x].push(m);
        }
    }
    let mut del = conn.prepare_cached("DELETE FROM account_groups WHERE service=?1 AND creator_id=?2")?;
    let mut ins = conn.prepare_cached("INSERT INTO account_groups (service,creator_id,grp) VALUES (?1,?2,?3)")?;
    for m in &members { del.execute(params![m.0,m.1])?; }
    for group in groups.iter_mut().filter(|g|g.len()>1) {
        group.sort();
        let grp = format!("{}:{}",group[0].0,group[0].1);
        for m in group { ins.execute(params![m.0,m.1,grp])?; }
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
        a.store_linked_accounts(SiteId::Kemono, "fanbox", "1", &list(&[("patreon", "2", "P"), ("gumroad", "3", "G")]), true)
            .unwrap();
        a.store_linked_accounts(SiteId::Pawchive, "patreon", "2", &list(&[("subscribestar", "x", "S")]), true).unwrap();
        a.store_linked_accounts(SiteId::Kemono, "fanbox", "9", &[], true).unwrap();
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
    fn unchanged_link_refresh_does_not_rewrite_account_groups() {
        let (a, tmp) = core("unchanged-links");
        let list = vec![("patreon".to_string(), "2".to_string(), "P".to_string())];
        a.store_linked_accounts(SiteId::Kemono, "fanbox", "1", &list, true).unwrap();
        a.db.conn().unwrap().execute_batch("CREATE TRIGGER no_rebuild BEFORE DELETE ON account_groups
           BEGIN SELECT RAISE(ABORT, 'unchanged group must not rebuild'); END;").unwrap();
        a.store_linked_accounts(SiteId::Kemono, "fanbox", "1", &list, true).unwrap();
        assert_eq!(a.account_group("fanbox", "1").unwrap().len(), 2);
        a.db.conn().unwrap().execute_batch("DROP TRIGGER no_rebuild").unwrap();
        // A real change still rebuilds membership and removes stale evidence.
        a.store_linked_accounts(SiteId::Kemono, "fanbox", "1", &[], true).unwrap();
        assert!(a.account_group("fanbox", "1").unwrap().is_empty());
        drop(a);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn removed_links_stay_out_even_when_added_manually() {
        let (a, tmp) = core("rm");
        let list = |v: &[(&str, &str)]| -> Vec<(String, String, String)> {
            v.iter().map(|(s, i)| (s.to_string(), i.to_string(), String::new())).collect()
        };
        a.store_linked_accounts(SiteId::Kemono, "fanbox", "1", &list(&[("patreon", "2"), ("gumroad", "3")]), true)
            .unwrap();
        assert_eq!(a.account_group("fanbox", "1").unwrap().len(), 3);
        // Gumroad leaves the group, and stays out when Kemono lists it again.
        a.remove_linked_account("fanbox", "1", "gumroad", "3").unwrap();
        assert_eq!(a.account_group("fanbox", "1").unwrap().len(), 2);
        assert!(a.account_group("gumroad", "3").unwrap().is_empty());
        a.store_linked_accounts(SiteId::Kemono, "fanbox", "1", &list(&[("patreon", "2"), ("gumroad", "3")]), true)
            .unwrap();
        assert_eq!(a.account_group("fanbox", "1").unwrap().len(), 2);
        assert_eq!(a.removed_linked_accounts("patreon", "2").unwrap().len(), 1);
        // The removal travels with an export.
        let zip = tmp.join("rm.zip");
        a.export_linked_accounts(&zip).unwrap();
        let (b, tmp_b) = core("rm-b");
        b.store_linked_accounts(SiteId::Kemono, "patreon", "2", &list(&[("gumroad", "3")]), true).unwrap();
        b.import_linked_accounts(&std::fs::read(&zip).unwrap()).unwrap();
        assert!(b.account_group("gumroad", "3").unwrap().is_empty());
        // Manual links cannot override the blacklist.
        assert!(a.add_linked_account("patreon", "2", "gumroad", "3", "G").is_err());
        assert!(a.account_group("gumroad", "3").unwrap().is_empty());
        assert_eq!(a.removed_linked_accounts("fanbox", "1").unwrap().len(), 1);
        // Finding accounts by link or key.
        let f = a.find_accounts("https://kemono.cr/patreon/user/77?o=50").unwrap();
        assert_eq!((f[0].service.as_str(), f[0].id.as_str()), ("patreon", "77"));
        assert_eq!(a.find_accounts("Fanbox:42").unwrap()[0].service, "fanbox");
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::remove_dir_all(&tmp_b);
    }

    #[test]
    fn shared_blacklist_wins_over_manual_and_transitive_links() {
        let (core, tmp) = core("shared");
        core.add_linked_account("patreon","1","fanbox","2","private name").unwrap();
        core.add_linked_account("fanbox","2","gumroad","3","another name").unwrap();
        assert_eq!(core.account_group("patreon","1").unwrap().len(),3);
        let map = serde_json::json!({
            "format":SHARED_FORMAT,"version":1,
            "links":[["fanbox","2","patreon","1"],["patreon","1","gumroad","3"],["gumroad","3","fanbox","2"]],
            "blacklist":[["gumroad","3","patreon","1"],["patreon","1","fanbox","2"]]
        });
        let bytes = serde_json::to_vec(&map).unwrap();
        let sync = core.import_shared_links(&bytes).unwrap();
        assert_eq!(sync.blacklisted,2);
        assert!(core.linked_accounts("patreon","1").unwrap().is_empty());
        assert!(core.add_linked_account("patreon","1","fanbox","2","").is_err());
        assert!(core.add_linked_account("patreon","1","gumroad","3","").is_err());
        assert_eq!(core.linked_accounts("fanbox","2").unwrap().len(),1);
        assert_eq!(core.import_shared_links(&bytes).unwrap().added,0);
        let output = tmp.join("shared.json");
        let counts = core.export_shared_links(&output).unwrap();
        assert_eq!(counts,(1,2));
        let out: SharedLinks = serde_json::from_slice(&std::fs::read(&output).unwrap()).unwrap();
        assert_eq!(out.links, vec![["fanbox","2","gumroad","3"].map(str::to_string)]);
        assert!(!String::from_utf8(std::fs::read(&output).unwrap()).unwrap().contains("private name"));
        let bad = serde_json::json!({"format":SHARED_FORMAT,"version":1,"links":[["fanbox","https://secret.invalid","patreon","99"]],"blacklist":[]});
        assert!(core.import_shared_links(&serde_json::to_vec(&bad).unwrap()).is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn shared_blacklist_cannot_be_joined_through_a_third_account() {
        let (core,tmp) = core("shared-cycle");
        let doc = serde_json::json!({
            "format":SHARED_FORMAT,"version":1,
            "links":[["patreon","1","fanbox","2"],["fanbox","2","gumroad","3"]],
            "blacklist":[["patreon","1","gumroad","3"]]
        });
        core.import_shared_links(&serde_json::to_vec(&doc).unwrap()).unwrap();
        assert!(!core.account_group("patreon","1").unwrap().contains(&("gumroad".into(),"3".into())));
        assert!(!core.linked_accounts("patreon","1").unwrap().iter().any(|a| a.id=="3"));
        assert!(!core.linked_accounts("gumroad","3").unwrap().iter().any(|a| a.id=="1"));
        assert!(core.add_linked_account("patreon","1","gumroad","3","").is_err());
        core.store_linked_accounts(SiteId::Kemono, "fanbox", "2", &[("patreon".into(),"1".into(),String::new()),("gumroad".into(),"3".into(),String::new())], true).unwrap();
        assert!(!core.account_group("patreon","1").unwrap().contains(&("gumroad".into(),"3".into())));
        assert!(core.removed_linked_accounts("patreon","1").unwrap().iter().any(|a| a.id=="3"));
        let _ = std::fs::remove_dir_all(&tmp);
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
